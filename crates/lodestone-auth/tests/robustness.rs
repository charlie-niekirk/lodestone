//! Ownership evidence, polling robustness, locking and timeouts (wiremock only).
#![allow(clippy::unwrap_used)] // unwrap is fine in tests (CLAUDE.md)

mod common;

use common::*;
use lodestone_auth::{AccountManager, MemoryStore, Ownership, SecretStore, launch_policy};
use lodestone_types::{Error, Result, Secret};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, ResponseTemplate};

fn refresh_key() -> String {
    format!("msa-refresh-token/{PROFILE_ID}")
}

fn ownership_key() -> String {
    format!("msa-ownership/{PROFILE_ID}")
}

async fn mount_refresh(env: &Env, expect: u64, delay: Duration) {
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(json(200, "token_refreshed.json").set_delay(delay))
        .expect(expect)
        .mount(&env.server)
        .await;
}

/// Sign in (owned or not), then reset the mock server so later mocks start clean.
async fn signed_in(entitlements: &str) -> (Env, lodestone_auth::Account) {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, entitlements, true).await;
    let account = env.sign_in().await;
    env.server.reset().await;
    (env, account)
}

/// Debug builds launch accounts without ownership; release builds refuse them,
/// whatever accounts.toml says.
fn expect_unowned_launch(r: Result<lodestone_types::LaunchIdentity>) {
    if cfg!(debug_assertions) {
        r.unwrap();
    } else {
        assert!(matches!(r, Err(Error::Auth(m)) if m.contains("does not own")));
    }
}

fn tamper_owns_game(env: &Env) {
    let path = env.dirs.root.join("accounts.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("owns_game = false"));
    std::fs::write(&path, text.replace("owns_game = false", "owns_game = true")).unwrap();
}

#[tokio::test]
async fn tampered_accounts_toml_does_not_grant_ownership() {
    let (env, account) = signed_in("entitlements_empty.json").await;
    assert!(!account.owns_game);
    assert!(env.secrets.get(&ownership_key()).unwrap().is_none());
    tamper_owns_game(&env);
    let tampered = env.manager.list().await.unwrap().remove(0);
    assert!(tampered.owns_game, "the file now claims ownership");

    // Same process: the fresh "not owned" result decides.
    let fresh = env.manager.ownership(&account.id).await.unwrap();
    assert_eq!(fresh, Ownership::Fresh(false));
    assert!(matches!(
        launch_policy(&tampered, fresh, true),
        Err(Error::Auth(_))
    ));

    // New process (no cache, no attestation): still not verified.
    let restarted = env.restarted();
    let unknown = restarted.ownership(&account.id).await.unwrap();
    assert_eq!(unknown, Ownership::Unknown);
    assert!(matches!(
        launch_policy(&tampered, unknown, true),
        Err(Error::Auth(_))
    ));

    // And a refresh in the new process that again says "not owned" denies, even
    // though the file says otherwise.
    mount_refresh(&env, 1, Duration::ZERO).await;
    env.mount_chain(
        "MS-ACCESS-TOKEN-fixture-0002",
        "entitlements_empty.json",
        true,
    )
    .await;
    expect_unowned_launch(restarted.launch_identity(&account.id).await);
    let after = restarted.ownership(&account.id).await.unwrap();
    assert_eq!(after, Ownership::Fresh(false));
    assert!(launch_policy(&tampered, after, true).is_err());
    // The refresh rewrote the display flag from the fresh result.
    assert!(!restarted.list().await.unwrap()[0].owns_game);
}

#[tokio::test]
async fn attestation_follows_fresh_entitlement_checks() {
    let (env, account) = signed_in("entitlements.json").await;
    assert!(
        env.secrets
            .get(&ownership_key())
            .unwrap()
            .unwrap()
            .expose()
            .starts_with("verified:")
    );
    assert_eq!(
        env.restarted().ownership(&account.id).await.unwrap(),
        Ownership::Attested
    );

    // Ownership lapses: a fresh refresh says not owned and clears the attestation.
    mount_refresh(&env, 1, Duration::ZERO).await;
    env.mount_chain(
        "MS-ACCESS-TOKEN-fixture-0002",
        "entitlements_empty.json",
        true,
    )
    .await;
    let restarted = env.restarted();
    expect_unowned_launch(restarted.launch_identity(&account.id).await);
    assert_eq!(
        restarted.ownership(&account.id).await.unwrap(),
        Ownership::Fresh(false)
    );
    assert!(env.secrets.get(&ownership_key()).unwrap().is_none());
    assert_eq!(
        env.restarted().ownership(&account.id).await.unwrap(),
        Ownership::Unknown
    );
}

#[tokio::test]
async fn offline_launch_uses_attestation_when_microsoft_is_down() {
    let (env, account) = signed_in("entitlements.json").await;
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&env.server)
        .await;
    let restarted = env.restarted();
    let id = restarted.launch_identity(&account.id).await.unwrap();
    assert_eq!(id.access_token.expose(), "0");
    assert_eq!(id.user_type, "msa");
    assert_eq!(id.xuid, None);
    assert_eq!(id.profile, account.profile);
    let ownership = restarted.ownership(&account.id).await.unwrap();
    assert_eq!(ownership, Ownership::Attested);
    assert!(launch_policy(&account, ownership, true).is_ok());
    // Secrets untouched by the failed refresh.
    assert_eq!(
        env.secrets.get(&refresh_key()).unwrap().unwrap().expose(),
        MS_REFRESH
    );
}

#[tokio::test]
async fn concurrent_launches_refresh_once() {
    let (env, account) = signed_in("entitlements.json").await;
    mount_refresh(&env, 1, Duration::from_millis(100)).await;
    env.mount_chain("MS-ACCESS-TOKEN-fixture-0002", "entitlements.json", true)
        .await;
    let restarted = env.restarted();
    let (a, b, c) = tokio::join!(
        restarted.launch_identity(&account.id),
        restarted.launch_identity(&account.id),
        restarted.launch_identity(&account.id),
    );
    for r in [a, b, c] {
        assert_eq!(r.unwrap().access_token.expose(), mc_token());
    }
    // `expect(1)` on the refresh mock is verified when the server drops.
}

#[tokio::test]
async fn remove_waits_for_in_flight_refresh_and_wins() {
    let (env, account) = signed_in("entitlements.json").await;
    mount_refresh(&env, 1, Duration::from_millis(300)).await;
    env.mount_chain("MS-ACCESS-TOKEN-fixture-0002", "entitlements.json", true)
        .await;
    let restarted = env.restarted();
    let launcher = restarted.clone();
    let id = account.id.clone();
    let launch = tokio::spawn(async move { launcher.launch_identity(&id).await });
    // Let the launch take the refresh lock and start its slow refresh.
    tokio::time::sleep(Duration::from_millis(100)).await;
    restarted.remove(&account.id).await.unwrap();
    launch.await.unwrap().unwrap();

    // The refresh finished first; remove then deleted everything it wrote.
    assert!(restarted.list().await.unwrap().is_empty());
    assert_eq!(restarted.active().await.unwrap(), None);
    assert!(env.secrets.get(&refresh_key()).unwrap().is_none());
    assert!(env.secrets.get(&ownership_key()).unwrap().is_none());
    assert!(matches!(
        restarted.launch_identity(&account.id).await,
        Err(Error::NotFound(_))
    ));
}

/// A store whose deletes can be made to fail, like a locked keychain.
struct FlakyStore {
    inner: MemoryStore,
    fail_delete: AtomicBool,
}

impl SecretStore for FlakyStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        self.inner.get(key)
    }
    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        self.inner.set(key, value)
    }
    fn delete(&self, key: &str) -> Result<()> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(Error::other("credential store: locked"));
        }
        self.inner.delete(key)
    }
    fn is_fallback(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn remove_deletes_secrets_before_the_account() {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    let store = Arc::new(FlakyStore {
        inner: MemoryStore::new(),
        fail_delete: AtomicBool::new(false),
    });
    let manager: AccountManager =
        Env::manager_for(&env.server, &env.dirs, store.clone(), Some(CLIENT_ID));
    let mut prompt = manager.begin_device_code().await.unwrap();
    prompt.interval = Duration::from_millis(5);
    let account = manager.finish_device_code(prompt).await.unwrap();

    // Keychain failure: the account stays listed so removal can be retried.
    store.fail_delete.store(true, Ordering::SeqCst);
    assert!(manager.remove(&account.id).await.is_err());
    assert_eq!(manager.list().await.unwrap().len(), 1);
    assert!(store.get(&refresh_key()).unwrap().is_some());

    // Retry succeeds; a secret that is already gone is fine.
    store.fail_delete.store(false, Ordering::SeqCst);
    store.delete(&ownership_key()).unwrap();
    manager.remove(&account.id).await.unwrap();
    assert!(manager.list().await.unwrap().is_empty());
    assert!(store.get(&refresh_key()).unwrap().is_none());
}

#[tokio::test]
async fn slow_down_then_success() {
    let env = Env::new().await;
    env.mount_device_code().await;
    let mut slow = fixture("token_pending.json");
    slow["error"] = "slow_down".into();
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(slow))
        .up_to_n_times(1)
        .expect(1)
        .mount(&env.server)
        .await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    let started = std::time::Instant::now();
    let account = env.sign_in().await;
    assert_eq!(account.profile.name, "FixturePlayer");
    // The second poll waited at least the (test) slow_down step.
    assert!(started.elapsed() >= Duration::from_millis(20));
}

#[tokio::test]
async fn transient_poll_errors_are_retried() {
    let env = Env::new().await;
    env.mount_device_code().await;
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .expect(2)
        .mount(&env.server)
        .await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    env.sign_in().await;
}

#[tokio::test]
async fn poll_interval_has_a_floor() {
    let env = Env::new().await;
    let mut body = fixture("devicecode.json");
    body["interval"] = 0.into();
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/devicecode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&env.server)
        .await;
    let prompt = env.manager.begin_device_code().await.unwrap();
    assert_eq!(prompt.interval, Duration::from_secs(1));
}

#[tokio::test]
async fn browser_sign_in_times_out_and_releases_the_port() {
    let env = Env::new().await;
    let manager = Env::manager_for(&env.server, &env.dirs, env.secrets.clone(), Some(CLIENT_ID))
        .with_timing(lodestone_auth::Timing {
            browser_timeout: Duration::from_millis(100),
            ..fast_timing()
        });
    let sign_in = manager.begin_browser().await.unwrap();
    let url = url::Url::parse(&sign_in.url).unwrap();
    let redirect = url
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .unwrap()
        .1
        .into_owned();
    let port = url::Url::parse(&redirect).unwrap().port().unwrap();
    let err = manager.finish_browser(sign_in).await.unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("timed out")),
        "{err}"
    );
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "listener still open after timeout"
    );
}

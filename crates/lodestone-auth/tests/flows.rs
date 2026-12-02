//! End-to-end sign-in flows against `wiremock` with recorded-shape fixtures.
//! Nothing here talks to real Microsoft, Xbox or Minecraft endpoints.
#![allow(clippy::unwrap_used)] // unwrap is fine in tests (CLAUDE.md)

mod common;

use base64::Engine as _;
use common::*;
use lodestone_auth::{Ownership, SecretStore, launch_policy};
use lodestone_types::{AccountId, AccountKind, Error};
use sha2::Digest as _;
use std::time::Duration;
use time::OffsetDateTime;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, ResponseTemplate};

#[tokio::test]
async fn device_code_full_chain_with_pending() {
    let env = Env::new().await;
    env.mount_device_code().await;
    // Two `authorization_pending` polls, then tokens.
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .respond_with(json(400, "token_pending.json"))
        .up_to_n_times(2)
        .expect(2)
        .mount(&env.server)
        .await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;

    let prompt = env.manager.begin_device_code().await.unwrap();
    assert_eq!(prompt.user_code, "ABCD1234");
    assert_eq!(prompt.verification_uri, "https://www.microsoft.com/link");
    assert_eq!(prompt.interval, Duration::from_secs(5));
    assert!(prompt.expires_at > OffsetDateTime::now_utc() + time::Duration::minutes(14));

    let mut prompt = prompt;
    prompt.interval = Duration::from_millis(5);
    let account = env.manager.finish_device_code(prompt).await.unwrap();

    assert_eq!(account.id, AccountId::new(PROFILE_ID));
    assert_eq!(account.kind, AccountKind::Microsoft);
    assert_eq!(account.profile.name, "FixturePlayer");
    assert_eq!(account.profile.uuid, "069a79f4-44e9-4726-a5be-fca90e38aaf5");
    assert_eq!(
        account.profile.skin_url.as_deref(),
        Some("http://textures.minecraft.net/texture/fixture")
    );
    assert!(account.owns_game);
    assert!(account.last_verified.is_some());
    assert!(launch_policy(&account, Ownership::Fresh(true), true).is_ok());
    assert_eq!(
        env.manager.ownership(&account.id).await.unwrap(),
        Ownership::Fresh(true)
    );

    // Persisted: account listed and active, refresh token in the secret store only.
    assert_eq!(env.manager.list().await.unwrap(), vec![account.clone()]);
    assert_eq!(env.manager.active().await.unwrap(), Some(account.clone()));
    let key = format!("msa-refresh-token/{PROFILE_ID}");
    assert_eq!(env.secrets.get(&key).unwrap().unwrap().expose(), MS_REFRESH);
    let toml = env.accounts_toml();
    for t in all_tokens() {
        assert!(!toml.contains(&t), "accounts.toml leaks a token");
    }

    // Launch uses the cached Minecraft token: no further token requests.
    let id = env.manager.launch_identity(&account.id).await.unwrap();
    assert_eq!(id.kind, AccountKind::Microsoft);
    assert_eq!(id.access_token.expose(), mc_token());
    assert_eq!(id.user_type, "msa");
    assert_eq!(id.xuid.as_deref(), Some("2535400000000001"));
    assert_eq!(id.client_id.as_deref(), Some(CLIENT_ID));
    assert_eq!(id.profile, account.profile);
}

#[tokio::test]
async fn expired_device_code() {
    let env = Env::new().await;
    env.mount_device_code().await;
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .respond_with(json(400, "token_expired.json"))
        .expect(1)
        .mount(&env.server)
        .await;
    let mut prompt = env.manager.begin_device_code().await.unwrap();
    prompt.interval = Duration::from_millis(5);
    let err = env
        .manager
        .finish_device_code(prompt.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("expired")),
        "{err}"
    );

    // A prompt already past its expiry fails without polling again (expect(1) above).
    prompt.expires_at = OffsetDateTime::now_utc() - time::Duration::seconds(1);
    let err = env.manager.finish_device_code(prompt).await.unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("expired")),
        "{err}"
    );
    assert!(env.manager.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn xsts_errors_are_mapped() {
    let cases = [
        (2148916233u64, "no Xbox profile"),
        (2148916235, "country or region"),
        (2148916236, "adult verification"),
        (2148916237, "adult verification"),
        (2148916238, "child account"),
    ];
    for (xerr, expected) in cases {
        let env = Env::new().await;
        env.mount_device_code().await;
        env.mount_device_token_success().await;
        Mock::given(method("POST"))
            .and(path("/user/authenticate"))
            .respond_with(json(200, "xbox_user.json"))
            .mount(&env.server)
            .await;
        let mut body = fixture("xsts_error.json");
        body["XErr"] = xerr.into();
        Mock::given(method("POST"))
            .and(path("/xsts/authorize"))
            .respond_with(ResponseTemplate::new(401).set_body_json(body))
            .mount(&env.server)
            .await;
        let mut prompt = env.manager.begin_device_code().await.unwrap();
        prompt.interval = Duration::from_millis(5);
        let err = env.manager.finish_device_code(prompt).await.unwrap_err();
        assert!(
            matches!(&err, Error::Auth(m) if m.contains(expected)),
            "XErr {xerr}: {err}"
        );
        // A failed chain stores nothing.
        assert!(env.manager.list().await.unwrap().is_empty());
        assert!(
            env.secrets
                .get(&format!("msa-refresh-token/{PROFILE_ID}"))
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn refresh_path_after_restart() {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    let account = env.sign_in().await;
    let first_verified = account.last_verified.unwrap();

    // New process: empty cache, so launching refreshes with the stored token.
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(format!("refresh_token={MS_REFRESH}")))
        .and(body_string_contains(format!("client_id={CLIENT_ID}")))
        .respond_with(json(200, "token_refreshed.json"))
        .expect(1)
        .mount(&env.server)
        .await;
    env.mount_chain("MS-ACCESS-TOKEN-fixture-0002", "entitlements.json", true)
        .await;

    let restarted = env.restarted();
    let id = restarted.launch_identity(&account.id).await.unwrap();
    assert_eq!(id.access_token.expose(), mc_token());
    // Second launch hits the cache (refresh mock expects exactly one call).
    restarted.launch_identity(&account.id).await.unwrap();

    // Rotated refresh token saved; account re-verified.
    let key = format!("msa-refresh-token/{PROFILE_ID}");
    assert_eq!(
        env.secrets.get(&key).unwrap().unwrap().expose(),
        MS_REFRESH_2
    );
    let updated = restarted.active().await.unwrap().unwrap();
    assert!(updated.last_verified.unwrap() >= first_verified);
}

#[tokio::test]
async fn revoked_refresh_token_asks_to_sign_in_again() {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    let account = env.sign_in().await;

    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(json(400, "token_invalid_grant.json"))
        .mount(&env.server)
        .await;
    let err = env
        .restarted()
        .launch_identity(&account.id)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("Sign in again")),
        "{err}"
    );

    // Missing secret entirely.
    env.secrets
        .delete(&format!("msa-refresh-token/{PROFILE_ID}"))
        .unwrap();
    let err = env
        .restarted()
        .launch_identity(&account.id)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("No saved sign-in")),
        "{err}"
    );
}

#[tokio::test]
async fn missing_entitlement_means_not_owned() {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements_empty.json", true)
        .await;
    let account = env.sign_in().await;
    assert!(!account.owns_game);
    // Release builds refuse to launch it; debug builds allow it.
    let ownership = env.manager.ownership(&account.id).await.unwrap();
    assert_eq!(ownership, Ownership::Fresh(false));
    assert!(matches!(
        launch_policy(&account, ownership, true),
        Err(Error::Auth(_))
    ));
    assert!(launch_policy(&account, ownership, false).is_ok());
    if cfg!(debug_assertions) {
        env.manager.launch_identity(&account.id).await.unwrap();
    }
}

#[tokio::test]
async fn no_entitlement_and_no_profile_is_an_error() {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements_empty.json", false)
        .await;
    let mut prompt = env.manager.begin_device_code().await.unwrap();
    prompt.interval = Duration::from_millis(5);
    let err = env.manager.finish_device_code(prompt).await.unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("does not own")),
        "{err}"
    );
}

#[tokio::test]
async fn owned_without_profile_asks_for_a_name() {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", false).await;
    let mut prompt = env.manager.begin_device_code().await.unwrap();
    prompt.interval = Duration::from_millis(5);
    let err = env.manager.finish_device_code(prompt).await.unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("player name")),
        "{err}"
    );
}

#[tokio::test]
async fn unconfigured_client_id_degrades_gracefully() {
    let env = Env::with_client_id(None).await;
    assert!(!env.manager.sign_in_configured());
    for err in [
        env.manager.begin_device_code().await.unwrap_err(),
        env.manager.begin_browser().await.unwrap_err(),
    ] {
        assert!(
            matches!(&err, Error::Auth(m) if m == "Microsoft sign-in is not configured"),
            "{err}"
        );
    }
    assert!(env.manager.list().await.unwrap().is_empty());
    assert!(env.server.received_requests().await.unwrap().is_empty());
    #[cfg(debug_assertions)]
    {
        let acc = env.manager.add_dev_offline("DevPlayer").await.unwrap();
        env.manager.launch_identity(&acc.id).await.unwrap();
    }
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn dev_offline_accounts() {
    let env = Env::with_client_id(None).await;
    let a = env.manager.add_dev_offline("Notch").await.unwrap();
    assert_eq!(a.kind, AccountKind::DevOffline);
    assert_eq!(a.profile.uuid, "b50ad385-829d-3141-a216-7e7d7539ba7f");
    assert_eq!(
        a.profile.uuid,
        lodestone_auth::offline_uuid("Notch")
            .hyphenated()
            .to_string()
    );
    assert_eq!(a.id.as_str(), "b50ad385829d3141a2167e7d7539ba7f");
    // Idempotent; first account becomes active.
    assert_eq!(env.manager.add_dev_offline("Notch").await.unwrap(), a);
    assert_eq!(env.manager.active().await.unwrap(), Some(a.clone()));
    assert!(env.manager.add_dev_offline("no spaces").await.is_err());

    let b = env.manager.add_dev_offline("Alex_2").await.unwrap();
    assert_eq!(
        env.manager.list().await.unwrap(),
        vec![a.clone(), b.clone()]
    );
    env.manager.set_active(&b.id).await.unwrap();
    assert_eq!(env.manager.active().await.unwrap(), Some(b.clone()));

    let id = env.manager.launch_identity(&a.id).await.unwrap();
    assert_eq!(id.kind, AccountKind::DevOffline);
    assert_eq!(id.user_type, "legacy");
    assert_eq!(id.xuid, None);
    assert!(matches!(
        launch_policy(&a, Ownership::Unknown, true),
        Err(Error::Auth(_))
    ));

    // Removing the active account promotes the next one.
    env.manager.remove(&b.id).await.unwrap();
    assert_eq!(env.manager.active().await.unwrap(), Some(a.clone()));
    assert!(matches!(
        env.manager.remove(&b.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        env.manager.set_active(&b.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        env.manager.launch_identity(&b.id).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn remove_deletes_secret_and_cache() {
    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    let account = env.sign_in().await;
    let key = format!("msa-refresh-token/{PROFILE_ID}");
    assert!(env.secrets.get(&key).unwrap().is_some());
    env.manager.remove(&account.id).await.unwrap();
    assert!(env.secrets.get(&key).unwrap().is_none());
    assert!(env.manager.list().await.unwrap().is_empty());
    assert_eq!(env.manager.active().await.unwrap(), None);
    assert!(matches!(
        env.manager.launch_identity(&account.id).await,
        Err(Error::NotFound(_))
    ));
}

/// Send a raw GET to the loopback listener, returning the status line.
async fn hit_loopback(port: u16, target: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    s.write_all(format!("GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out.lines().next().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn browser_pkce_flow() {
    let env = Env::new().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    Mock::given(method("POST"))
        .and(path("/consumers/oauth2/v2.0/token"))
        .and(body_string_contains("grant_type=authorization_code"))
        .and(body_string_contains("code=M.C123_fixture.code"))
        .and(body_string_contains("code_verifier="))
        .respond_with(json(200, "token.json"))
        .expect(1)
        .mount(&env.server)
        .await;

    let sign_in = env.manager.begin_browser().await.unwrap();
    let url = url::Url::parse(&sign_in.url).unwrap();
    assert_eq!(url.path(), "/consumers/oauth2/v2.0/authorize");
    let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], CLIENT_ID);
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["scope"], "XboxLive.signin offline_access");
    assert_eq!(q["code_challenge_method"], "S256");
    let redirect = url::Url::parse(&q["redirect_uri"]).unwrap();
    assert_eq!(redirect.scheme(), "http");
    assert_eq!(redirect.host_str(), Some("localhost"));
    assert_eq!(redirect.path(), "/");
    let port = redirect.port().unwrap();
    let state = q["state"].clone();
    let challenge = q["code_challenge"].clone();

    let manager = env.manager.clone();
    let task = tokio::spawn(async move { manager.finish_browser(sign_in).await });

    // Stray requests and a forged state are ignored.
    assert!(hit_loopback(port, "/favicon.ico").await.contains("404"));
    assert!(
        hit_loopback(port, "/?code=evil&state=wrong")
            .await
            .contains("400")
    );
    let ok = hit_loopback(port, &format!("/?code=M.C123_fixture.code&state={state}")).await;
    assert!(ok.contains("200"), "{ok}");

    let account = task.await.unwrap().unwrap();
    assert_eq!(account.id, AccountId::new(PROFILE_ID));

    // The verifier sent to the token endpoint matches the challenge in the URL.
    let reqs = env.server.received_requests().await.unwrap();
    let token_req = reqs
        .iter()
        .find(|r| r.url.path() == "/consumers/oauth2/v2.0/token")
        .unwrap();
    let form: std::collections::HashMap<_, _> = url::form_urlencoded::parse(&token_req.body)
        .into_owned()
        .collect();
    assert_eq!(form["redirect_uri"], q["redirect_uri"]);
    let verifier = &form["code_verifier"];
    let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()).as_slice());
    assert_eq!(expected, challenge);
}

#[tokio::test]
async fn browser_error_redirect() {
    let env = Env::new().await;
    let sign_in = env.manager.begin_browser().await.unwrap();
    let url = url::Url::parse(&sign_in.url).unwrap();
    let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    let port = url::Url::parse(&q["redirect_uri"]).unwrap().port().unwrap();
    let state = q["state"].clone();
    let manager = env.manager.clone();
    let task = tokio::spawn(async move { manager.finish_browser(sign_in).await });
    hit_loopback(port, &format!("/?error=access_denied&state={state}")).await;
    let err = task.await.unwrap().unwrap_err();
    assert!(
        matches!(&err, Error::Auth(m) if m.contains("access_denied")),
        "{err}"
    );
}

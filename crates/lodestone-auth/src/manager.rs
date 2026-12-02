//! [`AccountManager`]: sign-in flows, the account list and launch identities.
//!
//! ## Locking
//!
//! Lock order is always `refresh_lock` → process lock (`<data>/auth.lock`) →
//! `file_lock`. `refresh_lock` serialises sign-in completion, token refresh and
//! removal within this process; the process lock (an OS advisory file lock) does the
//! same across processes, so the GUI and the CLI never refresh the same account at
//! once. Plain `accounts.toml` edits that are not part of a refresh/sign-in/remove
//! (`set_active`, `add_dev_offline`) are serialised per process only; across
//! processes the last writer wins.

use crate::account::{Account, AccountsFile, Ownership, RELEASE_BUILD, launch_policy, visible};
use crate::config::{MSA_SCOPE, NOT_CONFIGURED, msa_client_id};
use crate::endpoints::Endpoints;
use crate::loopback::{Loopback, Pkce, Redirect, random_state};
use crate::msa::{self, MsaTokens, TokenReply};
use crate::secret::{AutoStore, SecretStore};
use crate::{minecraft, xbox};
use lodestone_net::HttpClient;
use lodestone_store::DataDirs;
use lodestone_types::{
    AccountId, AccountKind, Error, LaunchIdentity, PlayerProfile, Result, Secret,
};
use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;

/// Refresh the Minecraft token when it has less than this left.
const EXPIRY_MARGIN: time::Duration = time::Duration::minutes(5);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Floor for the device-code poll interval, so `interval: 0` cannot spin.
const MIN_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// RFC 8628 §3.5: add 5 s on `slow_down`.
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);
/// How long the loopback listener waits for the browser redirect.
const BROWSER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Access token passed to the game when launching offline (Microsoft unreachable).
const OFFLINE_ACCESS_TOKEN: &str = "0";

/// Timing knobs. Production uses [`Timing::default`]; tests shorten them.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub min_poll_interval: Duration,
    pub slow_down_step: Duration,
    pub browser_timeout: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            min_poll_interval: MIN_POLL_INTERVAL,
            slow_down_step: SLOW_DOWN_STEP,
            browser_timeout: BROWSER_TIMEOUT,
        }
    }
}

/// What to show the user during device-code sign-in.
#[derive(Debug, Clone)]
pub struct DeviceCodePrompt {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at: OffsetDateTime,
    /// Delay between polls. Microsoft sends 5 s; it grows on `slow_down`. Never
    /// below 1 s in production.
    pub interval: Duration,
    device_code: Secret,
}

/// A browser sign-in in progress: open [`url`](Self::url), then await
/// [`AccountManager::finish_browser`]. Dropping it (or the 10-minute timeout)
/// closes the local listener.
pub struct BrowserSignIn {
    /// The Microsoft authorize URL to open in the user's browser.
    pub url: String,
    redirect_uri: String,
    state: String,
    pkce: Pkce,
    loopback: Loopback,
    deadline: tokio::time::Instant,
}

impl fmt::Debug for BrowserSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserSignIn")
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

struct CachedToken {
    access_token: Secret,
    expires_at: OffsetDateTime,
    xuid: Option<String>,
    /// The entitlement result of the chain this process ran.
    owns_game: bool,
}

/// Result of the Xbox → XSTS → Minecraft chain.
struct Chain {
    token: CachedToken,
    profile: Option<PlayerProfile>,
}

struct Inner {
    dirs: DataDirs,
    http: HttpClient,
    secrets: Arc<dyn SecretStore>,
    endpoints: Endpoints,
    client_id: Option<String>,
    timing: Timing,
    /// Serialises read-modify-write of `accounts.toml` (this process).
    file_lock: tokio::sync::Mutex<()>,
    /// Serialises sign-in completion, refresh and removal (this process). See the
    /// module docs for the cross-process lock.
    refresh_lock: tokio::sync::Mutex<()>,
    cache: Mutex<HashMap<AccountId, CachedToken>>,
}

/// Accounts, sign-in and launch identities. Cheap to clone.
#[derive(Clone)]
pub struct AccountManager {
    inner: Arc<Inner>,
}

impl fmt::Debug for AccountManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountManager")
            .field("root", &self.inner.dirs.root)
            .field("endpoints", &self.inner.endpoints)
            .field("sign_in_configured", &self.inner.client_id.is_some())
            .finish_non_exhaustive()
    }
}

fn refresh_key(id: &AccountId) -> String {
    format!("msa-refresh-token/{id}")
}

/// Ownership attestation, stored next to the refresh token (never in accounts.toml).
fn ownership_key(id: &AccountId) -> String {
    format!("msa-ownership/{id}")
}

fn join_error(e: tokio::task::JoinError) -> Error {
    Error::other(format!("background task failed: {e}"))
}

/// Holds the cross-process lock until dropped.
struct ProcessLock(#[allow(dead_code)] std::fs::File);

/// Whether a refresh/sign-in may re-create an account that is not in the file.
#[derive(PartialEq, Eq)]
enum Record {
    SignIn,
    Refresh,
}

impl AccountManager {
    /// Production endpoints, [`msa_client_id`], and the OS keychain (falling back to
    /// `<data>/secrets.toml`). Does not touch the keychain until first use.
    pub fn new(dirs: DataDirs, http: HttpClient) -> Self {
        let secrets = Arc::new(AutoStore::new(dirs.root.join("secrets.toml")));
        Self::with_parts(
            dirs,
            http,
            secrets,
            Endpoints::production(),
            msa_client_id(),
        )
    }

    /// Every dependency explicit (tests use a mock server and an in-memory store).
    pub fn with_parts(
        dirs: DataDirs,
        http: HttpClient,
        secrets: Arc<dyn SecretStore>,
        endpoints: Endpoints,
        client_id: Option<String>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                dirs,
                http,
                secrets,
                endpoints,
                client_id,
                timing: Timing::default(),
                file_lock: tokio::sync::Mutex::new(()),
                refresh_lock: tokio::sync::Mutex::new(()),
                cache: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Override timing (tests). Only effective before the manager is cloned.
    #[doc(hidden)]
    pub fn with_timing(mut self, timing: Timing) -> Self {
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => inner.timing = timing,
            None => tracing::warn!("with_timing called on a shared AccountManager; ignored"),
        }
        self
    }

    /// Whether Microsoft sign-in is available (a client ID is configured).
    pub fn sign_in_configured(&self) -> bool {
        self.inner.client_id.is_some()
    }

    /// True when secrets are kept in a plain 0600 file (no OS credential store); the
    /// UI should warn. May initialise the platform store; call off the UI thread.
    pub fn secret_store_is_fallback(&self) -> bool {
        self.inner.secrets.is_fallback()
    }

    fn accounts_path(&self) -> PathBuf {
        self.inner.dirs.root.join("accounts.toml")
    }

    fn client_id(&self) -> Result<&str> {
        self.inner
            .client_id
            .as_deref()
            .ok_or_else(|| Error::Auth(NOT_CONFIGURED.into()))
    }

    async fn load(&self) -> Result<AccountsFile> {
        let path = self.accounts_path();
        tokio::task::spawn_blocking(move || AccountsFile::load(&path))
            .await
            .map_err(join_error)?
    }

    async fn save(&self, file: AccountsFile) -> Result<()> {
        let path = self.accounts_path();
        tokio::task::spawn_blocking(move || file.save(&path))
            .await
            .map_err(join_error)?
    }

    async fn load_account(&self, id: &AccountId) -> Result<Account> {
        self.load()
            .await?
            .get(id)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("account {id}")))
    }

    async fn secret_get(&self, key: String) -> Result<Option<Secret>> {
        let store = self.inner.secrets.clone();
        tokio::task::spawn_blocking(move || store.get(&key))
            .await
            .map_err(join_error)?
    }

    async fn secret_set(&self, key: String, value: Secret) -> Result<()> {
        let store = self.inner.secrets.clone();
        tokio::task::spawn_blocking(move || store.set(&key, &value))
            .await
            .map_err(join_error)?
    }

    async fn secret_delete(&self, key: String) -> Result<()> {
        let store = self.inner.secrets.clone();
        tokio::task::spawn_blocking(move || store.delete(&key))
            .await
            .map_err(join_error)?
    }

    /// Take the cross-process advisory lock `<data>/auth.lock` (blocking pool).
    async fn process_lock(&self) -> Result<ProcessLock> {
        let root = self.inner.dirs.root.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&root).map_err(|e| Error::io(&root, e))?;
            let path = root.join("auth.lock");
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .map_err(|e| Error::io(&path, e))?;
            file.lock().map_err(|e| Error::io(&path, e))?;
            Ok(ProcessLock(file))
        })
        .await
        .map_err(join_error)?
    }

    fn cache_lock(&self) -> std::sync::MutexGuard<'_, HashMap<AccountId, CachedToken>> {
        // The cache holds no invariants worth poisoning over.
        self.inner
            .cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Accounts from `<data>/accounts.toml`, in insertion order. Dev-offline accounts
    /// are hidden in release builds.
    pub async fn list(&self) -> Result<Vec<Account>> {
        let file = self.load().await?;
        Ok(file
            .accounts
            .into_iter()
            .filter(|a| visible(a, RELEASE_BUILD))
            .collect())
    }

    pub async fn active(&self) -> Result<Option<Account>> {
        let file = self.load().await?;
        Ok(file
            .active
            .as_ref()
            .and_then(|id| file.get(id))
            .filter(|a| visible(a, RELEASE_BUILD))
            .cloned())
    }

    pub async fn set_active(&self, id: &AccountId) -> Result<()> {
        let _g = self.inner.file_lock.lock().await;
        let mut file = self.load().await?;
        match file.get(id) {
            Some(a) if visible(a, RELEASE_BUILD) => {}
            _ => return Err(Error::NotFound(format!("account {id}"))),
        }
        file.active = Some(id.clone());
        self.save(file).await
    }

    /// Remove an account, its saved refresh token, ownership attestation and cached
    /// token. Secrets go first, so a failing keychain leaves the account listed (and
    /// removable again) rather than orphaning a token. If it was active, the first
    /// remaining account becomes active. Waits for any in-flight refresh.
    pub async fn remove(&self, id: &AccountId) -> Result<()> {
        let _r = self.inner.refresh_lock.lock().await;
        let _p = self.process_lock().await?;
        let _g = self.inner.file_lock.lock().await;
        let mut file = self.load().await?;
        if file.get(id).is_none() {
            return Err(Error::NotFound(format!("account {id}")));
        }
        self.secret_delete(refresh_key(id)).await?;
        self.secret_delete(ownership_key(id)).await?;
        self.cache_lock().remove(id);
        file.accounts.retain(|a| &a.id != id);
        if file.active.as_ref() == Some(id) {
            file.active = file
                .accounts
                .iter()
                .find(|a| visible(a, RELEASE_BUILD))
                .map(|a| a.id.clone());
        }
        self.save(file).await?;
        tracing::info!(account = %id, "removed account");
        Ok(())
    }

    /// Start device-code sign-in: show `user_code` and `verification_uri` to the user,
    /// then call [`finish_device_code`](Self::finish_device_code).
    pub async fn begin_device_code(&self) -> Result<DeviceCodePrompt> {
        let client_id = self.client_id()?;
        let resp = msa::device_code(&self.inner.http, &self.inner.endpoints, client_id).await?;
        let expires_in = i64::try_from(resp.expires_in).unwrap_or(i64::MAX / 2);
        Ok(DeviceCodePrompt {
            user_code: resp.user_code,
            verification_uri: resp.verification_uri,
            expires_at: OffsetDateTime::now_utc() + time::Duration::seconds(expires_in),
            interval: resp
                .interval
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_POLL_INTERVAL)
                .max(MIN_POLL_INTERVAL),
            device_code: resp.device_code,
        })
    }

    /// Poll until the user completes sign-in, then run the full chain and save the
    /// account (it becomes active). Transient network errors are retried until the
    /// code expires. Cancel by dropping the future.
    pub async fn finish_device_code(&self, prompt: DeviceCodePrompt) -> Result<Account> {
        let client_id = self.client_id()?;
        let timing = self.inner.timing;
        let mut interval = prompt.interval.max(timing.min_poll_interval);
        loop {
            if OffsetDateTime::now_utc() >= prompt.expires_at {
                return Err(Error::Auth(
                    "The sign-in code expired before it was used. Start sign-in again.".into(),
                ));
            }
            tokio::time::sleep(interval).await;
            let reply = match msa::poll_device_code(
                &self.inner.http,
                &self.inner.endpoints,
                client_id,
                &prompt.device_code,
            )
            .await
            {
                Ok(reply) => reply,
                Err(e) if e.is_transient() => {
                    tracing::debug!(error = %e, "device-code poll failed; retrying");
                    continue;
                }
                Err(e) => return Err(e),
            };
            match reply {
                TokenReply::Tokens(tokens) => return self.complete_sign_in(tokens).await,
                TokenReply::Error(e) if e.error == "authorization_pending" => {}
                TokenReply::Error(e) if e.error == "slow_down" => {
                    interval += timing.slow_down_step;
                }
                TokenReply::Error(e) => return Err(e.into_error()),
            }
        }
    }

    /// Start browser sign-in (authorization code + PKCE, loopback redirect on
    /// `http://localhost:<random port>`). Open the returned URL, then await
    /// [`finish_browser`](Self::finish_browser) within 10 minutes.
    pub async fn begin_browser(&self) -> Result<BrowserSignIn> {
        let client_id = self.client_id()?;
        let loopback = Loopback::bind().await?;
        let redirect_uri = loopback.redirect_uri();
        let pkce = Pkce::generate()?;
        let state = random_state()?;
        let url = url::Url::parse_with_params(
            &self.inner.endpoints.authorize(),
            &[
                ("client_id", client_id),
                ("response_type", "code"),
                ("redirect_uri", redirect_uri.as_str()),
                ("response_mode", "query"),
                ("scope", MSA_SCOPE),
                ("state", state.as_str()),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("prompt", "select_account"),
            ],
        )
        .map_err(|e| Error::other(format!("invalid authorize URL: {e}")))?;
        Ok(BrowserSignIn {
            url: url.into(),
            redirect_uri,
            state,
            pkce,
            loopback,
            deadline: tokio::time::Instant::now() + self.inner.timing.browser_timeout,
        })
    }

    /// Wait for the browser redirect, exchange the code and save the account
    /// (it becomes active). Fails when the sign-in's deadline passes; the local port
    /// is released when this returns. Cancel by dropping the future.
    pub async fn finish_browser(&self, sign_in: BrowserSignIn) -> Result<Account> {
        let client_id = self.client_id()?;
        let BrowserSignIn {
            redirect_uri,
            state,
            pkce,
            loopback,
            deadline,
            ..
        } = sign_in;
        let redirect = tokio::time::timeout_at(deadline, loopback.wait(&state))
            .await
            .map_err(|_| Error::Auth("Browser sign-in timed out. Start sign-in again.".into()))??;
        drop(loopback);
        let code = match redirect {
            Redirect::Code(code) => code,
            Redirect::Error(msg) => {
                return Err(Error::Auth(format!("Microsoft sign-in failed ({msg})")));
            }
        };
        let tokens = msa::exchange_code(
            &self.inner.http,
            &self.inner.endpoints,
            client_id,
            &code,
            &redirect_uri,
            &pkce.verifier,
        )
        .await?;
        self.complete_sign_in(tokens).await
    }

    /// Xbox user token → XSTS → Minecraft token → entitlements → profile.
    async fn chain(&self, msa_access: &Secret) -> Result<Chain> {
        let (http, ep) = (&self.inner.http, &self.inner.endpoints);
        let user = xbox::user_token(http, ep, msa_access).await?;
        let xsts = xbox::xsts_token(http, ep, &user).await?;
        let mc = minecraft::login_with_xbox(http, ep, xsts.uhs()?, &xsts.token).await?;
        let expires_in = i64::try_from(mc.expires_in).unwrap_or(i64::MAX / 2);
        let expires_at = OffsetDateTime::now_utc() + time::Duration::seconds(expires_in);
        let xuid = xsts
            .xid()
            .map(str::to_owned)
            .or_else(|| minecraft::xuid_from_jwt(&mc.access_token));
        let owns_game = minecraft::owns_game(http, ep, &mc.access_token).await?;
        let profile = minecraft::profile(http, ep, &mc.access_token).await?;
        tracing::debug!(
            owns_game,
            has_profile = profile.is_some(),
            "minecraft sign-in chain complete"
        );
        Ok(Chain {
            token: CachedToken {
                access_token: mc.access_token,
                expires_at,
                xuid,
                owns_game,
            },
            profile,
        })
    }

    fn require_profile(chain: &Chain) -> Result<PlayerProfile> {
        match (&chain.profile, chain.token.owns_game) {
            (Some(p), _) => Ok(p.clone()),
            (None, true) => Err(Error::Auth(
                "This account owns Minecraft but has no player profile yet. Choose a player \
                 name at minecraft.net, then sign in again."
                    .into(),
            )),
            (None, false) => Err(Error::Auth(
                "This Microsoft account does not own Minecraft: Java Edition.".into(),
            )),
        }
    }

    /// Store or clear the ownership attestation from a fresh entitlement check.
    async fn attest(&self, id: &AccountId, owns_game: bool) -> Result<()> {
        if owns_game {
            let stamp = OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            self.secret_set(ownership_key(id), Secret::new(format!("verified:{stamp}")))
                .await
        } else {
            self.secret_delete(ownership_key(id)).await
        }
    }

    /// Record a successful chain for `profile` in `accounts.toml`. `owns_game` there
    /// is display-only. A refresh never re-creates a removed account.
    async fn record_verified(
        &self,
        profile: PlayerProfile,
        owns_game: bool,
        mode: Record,
    ) -> Result<Account> {
        let _g = self.inner.file_lock.lock().await;
        let mut file = self.load().await?;
        if mode == Record::Refresh && file.get(&profile.id).is_none() {
            return Err(Error::NotFound(format!("account {}", profile.id)));
        }
        let account = Account {
            id: profile.id.clone(),
            kind: AccountKind::Microsoft,
            profile,
            owns_game,
            last_verified: Some(OffsetDateTime::now_utc()),
        };
        file.upsert(account.clone());
        if mode == Record::SignIn || file.active.is_none() {
            file.active = Some(account.id.clone());
        }
        self.save(file).await?;
        Ok(account)
    }

    async fn complete_sign_in(&self, tokens: MsaTokens) -> Result<Account> {
        let refresh = tokens.refresh_token.ok_or_else(|| {
            Error::Auth("Microsoft did not return a refresh token (offline_access).".into())
        })?;
        let chain = self.chain(&tokens.access_token).await?;
        let profile = Self::require_profile(&chain)?;
        let id = profile.id.clone();
        let owns_game = chain.token.owns_game;

        let _r = self.inner.refresh_lock.lock().await;
        let _p = self.process_lock().await?;
        self.secret_set(refresh_key(&id), refresh).await?;
        self.attest(&id, owns_game).await?;
        let account = self
            .record_verified(profile, owns_game, Record::SignIn)
            .await?;
        self.cache_lock().insert(id.clone(), chain.token);
        tracing::info!(account = %id, owns_game, "signed in");
        Ok(account)
    }

    /// Ownership evidence for `id` as [`launch_policy`] sees it: the entitlement
    /// result of a chain this process ran, else a stored attestation, else unknown.
    /// Never reads `accounts.toml`.
    pub async fn ownership(&self, id: &AccountId) -> Result<Ownership> {
        if let Some(owns) = self.cache_lock().get(id).map(|c| c.owns_game) {
            return Ok(Ownership::Fresh(owns));
        }
        Ok(match self.secret_get(ownership_key(id)).await? {
            Some(_) => Ownership::Attested,
            None => Ownership::Unknown,
        })
    }

    /// The identity to launch with. Refreshes the Minecraft token when it is missing
    /// or close to expiry. Applies [`launch_policy`] for this build.
    ///
    /// When Microsoft is unreachable (a transient network error during refresh), a
    /// Microsoft account may still launch **offline** (access token `"0"`, so online
    /// play is unavailable) if ownership was attested by an earlier sign-in; in
    /// release builds otherwise the network error is returned.
    pub async fn launch_identity(&self, id: &AccountId) -> Result<LaunchIdentity> {
        let account = self.load_account(id).await?;
        match account.kind {
            AccountKind::DevOffline => {
                launch_policy(&account, Ownership::Unknown, RELEASE_BUILD)?;
                Ok(LaunchIdentity {
                    kind: AccountKind::DevOffline,
                    profile: account.profile,
                    access_token: Secret::new(OFFLINE_ACCESS_TOKEN),
                    user_type: "legacy".into(),
                    xuid: None,
                    client_id: None,
                })
            }
            AccountKind::Microsoft => self.microsoft_identity(id).await,
            _ => Err(Error::Unsupported("unknown account kind".into())),
        }
    }

    async fn microsoft_identity(&self, id: &AccountId) -> Result<LaunchIdentity> {
        let _r = self.inner.refresh_lock.lock().await;
        // Re-read under the lock: a concurrent `remove` may have won.
        let mut account = self.load_account(id).await?;
        let cached = {
            let cache = self.cache_lock();
            cache
                .get(id)
                .filter(|c| c.expires_at - EXPIRY_MARGIN > OffsetDateTime::now_utc())
                .map(|c| (c.access_token.clone(), c.xuid.clone(), c.owns_game))
        };
        let (access_token, xuid, owns_game) = match cached {
            Some(hit) => hit,
            None => {
                let _p = self.process_lock().await?;
                match self.refresh(&account).await {
                    Ok((updated, token)) => {
                        account = updated;
                        let hit = (
                            token.access_token.clone(),
                            token.xuid.clone(),
                            token.owns_game,
                        );
                        self.cache_lock().insert(id.clone(), token);
                        hit
                    }
                    Err(e) if e.is_transient() => {
                        return self.offline_identity(account, e).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        launch_policy(&account, Ownership::Fresh(owns_game), RELEASE_BUILD)?;
        Ok(LaunchIdentity {
            kind: AccountKind::Microsoft,
            profile: account.profile,
            access_token,
            user_type: "msa".into(),
            xuid,
            client_id: self.inner.client_id.clone(),
        })
    }

    /// Microsoft unreachable: launch offline if the policy allows it on the stored
    /// attestation; otherwise report the network error.
    async fn offline_identity(&self, account: Account, cause: Error) -> Result<LaunchIdentity> {
        let ownership = self.ownership(&account.id).await?;
        if launch_policy(&account, ownership, RELEASE_BUILD).is_err() {
            return Err(cause);
        }
        tracing::warn!(account = %account.id, error = %cause, "Microsoft unreachable; launching offline");
        Ok(LaunchIdentity {
            kind: AccountKind::Microsoft,
            profile: account.profile,
            access_token: Secret::new(OFFLINE_ACCESS_TOKEN),
            user_type: "msa".into(),
            xuid: None,
            client_id: self.inner.client_id.clone(),
        })
    }

    /// Refresh the Microsoft token, rerun the chain and update the stored account and
    /// attestation. Caller holds `refresh_lock` and the process lock.
    async fn refresh(&self, account: &Account) -> Result<(Account, CachedToken)> {
        let client_id = self.client_id()?;
        let key = refresh_key(&account.id);
        let refresh_token = self.secret_get(key.clone()).await?.ok_or_else(|| {
            Error::Auth(format!(
                "No saved sign-in for {}. Sign in again.",
                account.profile.name
            ))
        })?;
        tracing::debug!(account = %account.id, "refreshing Microsoft token");
        let tokens = msa::refresh(
            &self.inner.http,
            &self.inner.endpoints,
            client_id,
            &refresh_token,
        )
        .await?;
        if let Some(rotated) = tokens.refresh_token {
            self.secret_set(key, rotated).await?;
        }
        let chain = self.chain(&tokens.access_token).await?;
        let profile = Self::require_profile(&chain)?;
        if profile.id != account.id {
            return Err(Error::Auth(format!(
                "The saved sign-in for {} now belongs to a different profile. Sign in again.",
                account.profile.name
            )));
        }
        let owns_game = chain.token.owns_game;
        self.attest(&account.id, owns_game).await?;
        let updated = self
            .record_verified(profile, owns_game, Record::Refresh)
            .await?;
        Ok((updated, chain.token))
    }

    /// Add (or return the existing) offline development account for `name`.
    /// Its UUID is the vanilla offline UUID of `OfflinePlayer:<name>`. Debug builds only.
    #[cfg(debug_assertions)]
    pub async fn add_dev_offline(&self, name: &str) -> Result<Account> {
        crate::account::validate_player_name(name)?;
        let uuid = crate::account::offline_uuid(name);
        let id = AccountId::new(uuid.simple().to_string());
        let _g = self.inner.file_lock.lock().await;
        let mut file = self.load().await?;
        if let Some(existing) = file.get(&id) {
            return Ok(existing.clone());
        }
        let account = Account {
            id: id.clone(),
            kind: AccountKind::DevOffline,
            profile: PlayerProfile {
                id: id.clone(),
                uuid: uuid.hyphenated().to_string(),
                name: name.to_owned(),
                skin_url: None,
            },
            owns_game: false,
            last_verified: None,
        };
        file.upsert(account.clone());
        if file.active.is_none() {
            file.active = Some(id);
        }
        self.save(file).await?;
        tracing::info!(name, "added dev-offline account");
        Ok(account)
    }
}

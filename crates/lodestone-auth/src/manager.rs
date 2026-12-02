//! [`AccountManager`]: sign-in flows, the account list and launch identities.

use crate::account::{Account, AccountsFile, RELEASE_BUILD, launch_policy, visible};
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
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);

/// What to show the user during device-code sign-in.
#[derive(Debug, Clone)]
pub struct DeviceCodePrompt {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at: OffsetDateTime,
    /// Delay between polls. Microsoft sends 5 s; it grows on `slow_down`.
    pub interval: Duration,
    device_code: Secret,
}

/// A browser sign-in in progress: open [`url`](Self::url), then await
/// [`AccountManager::finish_browser`]. Dropping it closes the local listener.
pub struct BrowserSignIn {
    /// The Microsoft authorize URL to open in the user's browser.
    pub url: String,
    redirect_uri: String,
    state: String,
    pkce: Pkce,
    loopback: Loopback,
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
}

/// Result of the Xbox → XSTS → Minecraft chain.
struct Chain {
    token: CachedToken,
    owns_game: bool,
    profile: Option<PlayerProfile>,
}

struct Inner {
    dirs: DataDirs,
    http: HttpClient,
    secrets: Arc<dyn SecretStore>,
    endpoints: Endpoints,
    client_id: Option<String>,
    /// Serialises read-modify-write of `accounts.toml`.
    file_lock: tokio::sync::Mutex<()>,
    /// Serialises token refreshes so concurrent launches refresh once.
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

fn secret_key(id: &AccountId) -> String {
    format!("msa-refresh-token/{id}")
}

fn join_error(e: tokio::task::JoinError) -> Error {
    Error::other(format!("background task failed: {e}"))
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
                file_lock: tokio::sync::Mutex::new(()),
                refresh_lock: tokio::sync::Mutex::new(()),
                cache: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Whether Microsoft sign-in is available (a client ID is configured).
    pub fn sign_in_configured(&self) -> bool {
        self.inner.client_id.is_some()
    }

    /// True when secrets are kept in a plain file (no OS credential store); the UI
    /// should warn. May initialise the platform store; call off the UI thread.
    pub fn secrets_are_fallback(&self) -> bool {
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

    /// Remove an account, its saved refresh token and any cached token. If it was
    /// active, the first remaining account becomes active.
    pub async fn remove(&self, id: &AccountId) -> Result<()> {
        {
            let _g = self.inner.file_lock.lock().await;
            let mut file = self.load().await?;
            let before = file.accounts.len();
            file.accounts.retain(|a| &a.id != id);
            if file.accounts.len() == before {
                return Err(Error::NotFound(format!("account {id}")));
            }
            if file.active.as_ref() == Some(id) {
                file.active = file
                    .accounts
                    .iter()
                    .find(|a| visible(a, RELEASE_BUILD))
                    .map(|a| a.id.clone());
            }
            self.save(file).await?;
        }
        self.cache_lock().remove(id);
        self.secret_delete(secret_key(id)).await?;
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
                .unwrap_or(DEFAULT_POLL_INTERVAL),
            device_code: resp.device_code,
        })
    }

    /// Poll until the user completes sign-in, then run the full chain and save the
    /// account (it becomes active). Cancel by dropping the future.
    pub async fn finish_device_code(&self, prompt: DeviceCodePrompt) -> Result<Account> {
        let client_id = self.client_id()?;
        let mut interval = prompt.interval;
        loop {
            if OffsetDateTime::now_utc() >= prompt.expires_at {
                return Err(Error::Auth(
                    "The sign-in code expired before it was used. Start sign-in again.".into(),
                ));
            }
            tokio::time::sleep(interval).await;
            let reply = msa::poll_device_code(
                &self.inner.http,
                &self.inner.endpoints,
                client_id,
                &prompt.device_code,
            )
            .await?;
            match reply {
                TokenReply::Tokens(tokens) => return self.complete_sign_in(tokens).await,
                TokenReply::Error(e) if e.error == "authorization_pending" => {}
                TokenReply::Error(e) if e.error == "slow_down" => interval += SLOW_DOWN_STEP,
                TokenReply::Error(e) => return Err(e.into_error()),
            }
        }
    }

    /// Start browser sign-in (authorization code + PKCE, loopback redirect on
    /// `http://localhost:<random port>`). Open the returned URL, then await
    /// [`finish_browser`](Self::finish_browser).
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
        })
    }

    /// Wait for the browser redirect, exchange the code and save the account
    /// (it becomes active). Cancel by dropping the future.
    pub async fn finish_browser(&self, sign_in: BrowserSignIn) -> Result<Account> {
        let client_id = self.client_id()?;
        let code = match sign_in.loopback.wait(&sign_in.state).await? {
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
            &sign_in.redirect_uri,
            &sign_in.pkce.verifier,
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
            },
            owns_game,
            profile,
        })
    }

    fn require_profile(chain: &Chain) -> Result<PlayerProfile> {
        match (&chain.profile, chain.owns_game) {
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

    /// Record a successful chain for `profile` in `accounts.toml`. Ownership is sticky.
    async fn record_verified(
        &self,
        profile: PlayerProfile,
        owns_game: bool,
        make_active: bool,
    ) -> Result<Account> {
        let _g = self.inner.file_lock.lock().await;
        let mut file = self.load().await?;
        let previously_owned = file.get(&profile.id).is_some_and(|a| a.owns_game);
        let account = Account {
            id: profile.id.clone(),
            kind: AccountKind::Microsoft,
            profile,
            owns_game: owns_game || previously_owned,
            last_verified: Some(OffsetDateTime::now_utc()),
        };
        file.upsert(account.clone());
        if make_active || file.active.is_none() {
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
        self.secret_set(secret_key(&id), refresh).await?;
        let account = self.record_verified(profile, chain.owns_game, true).await?;
        self.cache_lock().insert(id.clone(), chain.token);
        tracing::info!(account = %id, owns_game = account.owns_game, "signed in");
        Ok(account)
    }

    /// The identity to launch with. Refreshes the Minecraft token when it is missing
    /// or close to expiry. Applies [`launch_policy`] for this build.
    pub async fn launch_identity(&self, id: &AccountId) -> Result<LaunchIdentity> {
        let account = self
            .load()
            .await?
            .get(id)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("account {id}")))?;
        match account.kind {
            AccountKind::DevOffline => {
                launch_policy(&account, RELEASE_BUILD)?;
                Ok(LaunchIdentity {
                    kind: AccountKind::DevOffline,
                    profile: account.profile,
                    access_token: Secret::new("0"),
                    user_type: "legacy".into(),
                    xuid: None,
                    client_id: None,
                })
            }
            AccountKind::Microsoft => self.microsoft_identity(account).await,
            _ => Err(Error::Unsupported("unknown account kind".into())),
        }
    }

    async fn microsoft_identity(&self, mut account: Account) -> Result<LaunchIdentity> {
        let _g = self.inner.refresh_lock.lock().await;
        let cached = {
            let cache = self.cache_lock();
            cache
                .get(&account.id)
                .filter(|c| c.expires_at - EXPIRY_MARGIN > OffsetDateTime::now_utc())
                .map(|c| (c.access_token.clone(), c.xuid.clone()))
        };
        let (access_token, xuid) = match cached {
            Some(hit) => hit,
            None => {
                let (updated, token) = self.refresh(&account).await?;
                account = updated;
                let hit = (token.access_token.clone(), token.xuid.clone());
                self.cache_lock().insert(account.id.clone(), token);
                hit
            }
        };
        launch_policy(&account, RELEASE_BUILD)?;
        Ok(LaunchIdentity {
            kind: AccountKind::Microsoft,
            profile: account.profile,
            access_token,
            user_type: "msa".into(),
            xuid,
            client_id: self.inner.client_id.clone(),
        })
    }

    /// Refresh the Microsoft token, rerun the chain and update the stored account.
    async fn refresh(&self, account: &Account) -> Result<(Account, CachedToken)> {
        let client_id = self.client_id()?;
        let key = secret_key(&account.id);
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
        let updated = self
            .record_verified(profile, chain.owns_game, false)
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

//! `core.accounts()`: the [`AccountManager`] behind the facade. Changes emit
//! [`CoreEvent::AccountsChanged`]. PR-109 builds the accounts UI and onboarding on this.

use crate::Core;
use crate::events::CoreEvent;
use crate::services::CoreServices;
use crate::task::CoreTask;
use lodestone_auth::{Account, AccountManager, BrowserSignIn, DeviceCodePrompt};
use lodestone_types::{
    AccountId, AccountKind, Error, LaunchIdentity, PlayerProfile, Result, Secret,
};
use std::future::Future;
use std::sync::Arc;

/// The name of the unsaved offline profile a debug build plays with when no account exists.
pub const DEV_OFFLINE_NAME: &str = "Player";

#[derive(Clone)]
pub struct AccountsApi {
    services: Arc<CoreServices>,
}

impl Core {
    pub fn accounts(&self) -> AccountsApi {
        AccountsApi {
            services: self.services().clone(),
        }
    }
}

impl AccountsApi {
    fn manager(&self) -> AccountManager {
        self.services.accounts.clone()
    }

    /// A change to the saved accounts: runs to completion even if the task is dropped.
    fn change<T, F>(&self, f: impl FnOnce(AccountManager) -> F) -> CoreTask<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let services = self.services.clone();
        let work = f(self.manager());
        self.services.mutation(async move {
            let out = work.await?;
            services.emit(CoreEvent::AccountsChanged);
            Ok(out)
        })
    }

    /// Finishing a sign-in waits for the user, so dropping the task cancels it (closing the
    /// sign-in dialog). The account is saved in one step at the end.
    fn sign_in<F>(&self, work: F) -> CoreTask<Account>
    where
        F: Future<Output = Result<Account>> + Send + 'static,
    {
        let services = self.services.clone();
        self.services.task(async move {
            let out = work.await?;
            services.emit(CoreEvent::AccountsChanged);
            Ok(out)
        })
    }

    pub fn list(&self) -> CoreTask<Vec<Account>> {
        let m = self.manager();
        self.services.task(async move { m.list().await })
    }

    pub fn active(&self) -> CoreTask<Option<Account>> {
        let m = self.manager();
        self.services.task(async move { m.active().await })
    }

    pub fn set_active(&self, id: &AccountId) -> CoreTask<()> {
        let id = id.clone();
        self.change(|m| async move { m.set_active(&id).await })
    }

    pub fn remove(&self, id: &AccountId) -> CoreTask<()> {
        let id = id.clone();
        self.change(|m| async move { m.remove(&id).await })
    }

    /// Whether Microsoft sign-in is configured (a client ID is set).
    pub fn sign_in_configured(&self) -> bool {
        self.services.accounts.sign_in_configured()
    }

    /// True when secrets fall back to a plain file (warn the user).
    pub fn secret_store_is_fallback(&self) -> CoreTask<bool> {
        let m = self.manager();
        self.services
            .task(async move { Ok(m.secret_store_is_fallback()) })
    }

    pub fn begin_device_code(&self) -> CoreTask<DeviceCodePrompt> {
        let m = self.manager();
        self.services
            .task(async move { m.begin_device_code().await })
    }

    pub fn finish_device_code(&self, prompt: DeviceCodePrompt) -> CoreTask<Account> {
        let m = self.manager();
        self.sign_in(async move { m.finish_device_code(prompt).await })
    }

    pub fn begin_browser(&self) -> CoreTask<BrowserSignIn> {
        let m = self.manager();
        self.services.task(async move { m.begin_browser().await })
    }

    pub fn finish_browser(&self, sign_in: BrowserSignIn) -> CoreTask<Account> {
        let m = self.manager();
        self.sign_in(async move { m.finish_browser(sign_in).await })
    }

    /// Add (or return) the offline development account `name`. Debug builds only.
    #[cfg(debug_assertions)]
    pub fn add_dev_offline(&self, name: String) -> CoreTask<Account> {
        self.change(|m| async move { m.add_dev_offline(&name).await })
    }
}

/// The identity Play uses: `dev_offline` (debug builds), else the active account, else (debug
/// builds only) an unsaved offline profile named [`DEV_OFFLINE_NAME`].
pub(crate) async fn identity_for_play(
    services: &CoreServices,
    dev_offline: Option<&str>,
) -> Result<LaunchIdentity> {
    let accounts = &services.accounts;
    if let Some(name) = dev_offline {
        #[cfg(debug_assertions)]
        {
            let account = accounts.add_dev_offline(name).await?;
            services.emit(CoreEvent::AccountsChanged);
            return accounts.launch_identity(&account.id).await;
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = name;
            return Err(Error::Unsupported(
                "offline development profiles exist only in debug builds".into(),
            ));
        }
    }
    match accounts.active().await? {
        Some(account) => accounts.launch_identity(&account.id).await,
        None if cfg!(debug_assertions) => Ok(offline_identity(DEV_OFFLINE_NAME, "0")),
        None => Err(Error::Auth(
            "no account selected: sign in with a Microsoft account to play".into(),
        )),
    }
}

/// An offline identity that is never written to `accounts.toml`.
pub(crate) fn offline_identity(name: &str, token: &str) -> LaunchIdentity {
    let uuid = lodestone_auth::offline_uuid(name);
    let id = AccountId::new(uuid.simple().to_string());
    LaunchIdentity {
        kind: AccountKind::DevOffline,
        profile: PlayerProfile {
            id,
            uuid: uuid.hyphenated().to_string(),
            name: name.to_owned(),
            skin_url: None,
        },
        access_token: Secret::new(token),
        user_type: "legacy".to_owned(),
        xuid: None,
        client_id: None,
    }
}

/// A stand-in for dry runs: no account is read, created or refreshed.
pub(crate) fn placeholder_identity(dev_offline: Option<&str>) -> LaunchIdentity {
    match dev_offline {
        Some(name) => offline_identity(name, "0"),
        None => {
            let mut identity = offline_identity("Player", "<access token>");
            identity.kind = AccountKind::Microsoft;
            identity.user_type = "msa".to_owned();
            identity
        }
    }
}

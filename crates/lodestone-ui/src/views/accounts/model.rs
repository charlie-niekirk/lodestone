//! What the accounts views share: the saved accounts, which one is active, and the secret-store
//! warning, mirrored from `core.accounts()`. One [`AccountsModel`] per [`AppModel`]; views reach it
//! with [`accounts_for`]. All core work is awaited inside `cx.spawn`.

use crate::model::{AppModel, Notice};
use gpui_kit::{App, AppContext as _, Context, Entity, EntityId, Global, Task, WeakEntity};
use lodestone_core::types::{AccountId, AccountKind, Error};
use lodestone_core::{Account, Core, CoreEvent};
use std::collections::HashMap;

pub struct AccountsModel {
    app: WeakEntity<AppModel>,
    core: Option<Core>,
    accounts: Vec<Account>,
    active: Option<AccountId>,
    loaded: bool,
    /// `None` until asked (it may touch the OS keychain, so it is not asked at startup).
    secret_fallback: Option<bool>,
    /// The account whose removal waits for a second click.
    confirm_remove: Option<AccountId>,
    _pump: Option<Task<()>>,
    _load: Option<Task<()>>,
    _secrets: Option<Task<()>>,
    _change: Option<Task<()>>,
}

#[derive(Default)]
struct Hub(HashMap<EntityId, Entity<AccountsModel>>);

impl Global for Hub {}

/// The accounts model of `app`, created on first use. It is dropped with the app model.
pub fn accounts_for(app: &Entity<AppModel>, cx: &mut App) -> Entity<AccountsModel> {
    let id = app.entity_id();
    if let Some(existing) = cx.default_global::<Hub>().0.get(&id) {
        return existing.clone();
    }
    let model = cx.new(|cx| AccountsModel::new(app, cx));
    cx.default_global::<Hub>().0.insert(id, model.clone());
    cx.observe_release(app, move |_, cx| {
        cx.default_global::<Hub>().0.remove(&id);
    })
    .detach();
    model
}

/// One or two letters for the avatar: "Steve" → "S", "Alex Smith" → "AS".
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => return "?".into(),
        [one] => one.chars().take(1).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

/// "Microsoft" or "Dev profile".
pub fn kind_label(kind: AccountKind) -> &'static str {
    match kind {
        AccountKind::Microsoft => "Microsoft",
        AccountKind::DevOffline => "Dev profile",
        _ => "Account",
    }
}

/// An error message for a person: sign-in errors already are (XSTS refusals, expired codes).
pub fn describe(error: &Error) -> String {
    match error {
        Error::Auth(message) => message.clone(),
        other => other.to_string(),
    }
}

impl AccountsModel {
    fn new(app: &Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let core = app.read(cx).core().cloned();
        let mut model = Self {
            app: app.downgrade(),
            core: core.clone(),
            accounts: Vec::new(),
            active: None,
            loaded: false,
            secret_fallback: None,
            confirm_remove: None,
            _pump: None,
            _load: None,
            _secrets: None,
            _change: None,
        };
        if let Some(core) = core {
            // Subscribe first so no change between the first load and now is missed.
            let mut events = core.subscribe();
            model._pump = Some(cx.spawn(async move |this, cx| {
                while let Some(event) = events.recv().await {
                    if matches!(event, CoreEvent::AccountsChanged | CoreEvent::Lagged { .. })
                        && this.update(cx, |this, cx| this.reload(cx)).is_err()
                    {
                        break;
                    }
                }
            }));
            model.reload(cx);
        }
        model
    }

    /// The backend, `None` on mock data.
    pub fn core(&self) -> Option<&Core> {
        self.core.as_ref()
    }

    /// The saved accounts, in the order they were added.
    pub fn accounts(&self) -> &[Account] {
        &self.accounts
    }

    pub fn active(&self) -> Option<&Account> {
        let id = self.active.as_ref()?;
        self.accounts.iter().find(|a| &a.id == id)
    }

    pub fn is_active(&self, id: &AccountId) -> bool {
        self.active.as_ref() == Some(id)
    }

    /// The accounts were read at least once.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Whether secrets are kept in a plain file; `None` until [`check_secret_store`] answered.
    ///
    /// [`check_secret_store`]: Self::check_secret_store
    pub fn secret_fallback(&self) -> Option<bool> {
        self.secret_fallback
    }

    /// Microsoft sign-in has a client ID in this build.
    pub fn sign_in_configured(&self) -> bool {
        self.core
            .as_ref()
            .is_some_and(|core| core.accounts().sign_in_configured())
    }

    /// Debug builds can add offline development profiles.
    pub fn dev_profiles_available(&self) -> bool {
        self.core
            .as_ref()
            .is_some_and(|core| core.accounts().dev_profiles_available())
    }

    fn notify_error(&self, title: &str, error: &Error, cx: &mut Context<Self>) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| app.notify_error(title, error, cx));
        }
    }

    /// Tell the user something through the shell's notifications.
    pub fn notify_info(&self, title: String, message: String, cx: &mut Context<Self>) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |_, cx| cx.emit(Notice::Info { title, message }));
        }
    }

    /// Re-read the accounts (a newer read replaces an older one).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            return;
        };
        let (list, active) = (core.accounts().list(), core.accounts().active());
        self._load = Some(cx.spawn(async move |this, cx| {
            let list = list.await;
            let active = active.await;
            let _ = this.update(cx, |this, cx| {
                match (list, active) {
                    (Ok(list), Ok(active)) => {
                        this.accounts = list;
                        this.active = active.map(|a| a.id);
                        this.loaded = true;
                        if this
                            .confirm_remove
                            .as_ref()
                            .is_some_and(|id| !this.accounts.iter().any(|a| &a.id == id))
                        {
                            this.confirm_remove = None;
                        }
                    }
                    (Err(error), _) | (_, Err(error)) => {
                        this.loaded = true;
                        this.notify_error("Couldn't load your accounts", &error, cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Ask whether secrets fall back to a plain file (once).
    pub fn check_secret_store(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            return;
        };
        if self.secret_fallback.is_some() || self._secrets.is_some() {
            return;
        }
        let task = core.accounts().secret_store_is_fallback();
        self._secrets = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.secret_fallback = Some(result.unwrap_or(false));
                cx.notify();
            });
        }));
    }

    /// Make `id` the account Play uses.
    pub fn switch(&mut self, id: &AccountId, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            return;
        };
        if self.is_active(id) {
            return;
        }
        let task = core.accounts().set_active(id);
        // Show the switch at once; the core's change event confirms (or reverts) it.
        self.active = Some(id.clone());
        cx.notify();
        self._change = Some(cx.spawn(async move |this, cx| {
            if let Err(error) = task.await {
                let _ = this.update(cx, |this, cx| {
                    this.notify_error("Couldn't switch accounts", &error, cx);
                    this.reload(cx);
                });
            }
        }));
    }

    /// First call asks for confirmation, the second removes the account.
    pub fn remove(&mut self, id: &AccountId, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            return;
        };
        if self.confirm_remove.as_ref() != Some(id) {
            self.confirm_remove = Some(id.clone());
            cx.notify();
            return;
        }
        self.confirm_remove = None;
        let task = core.accounts().remove(id);
        self._change = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.notify_error("Couldn't remove the account", &error, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether `id` waits for a second click on Remove.
    pub fn is_confirming_remove(&self, id: &AccountId) -> bool {
        self.confirm_remove.as_ref() == Some(id)
    }

    pub fn cancel_remove(&mut self, cx: &mut Context<Self>) {
        if self.confirm_remove.take().is_some() {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_are_one_or_two_letters() {
        assert_eq!(initials("Steve"), "S");
        assert_eq!(initials("alex_smith"), "AS");
        assert_eq!(initials("Player One Two"), "PT");
        assert_eq!(initials("__"), "?");
        assert_eq!(initials(""), "?");
    }
}

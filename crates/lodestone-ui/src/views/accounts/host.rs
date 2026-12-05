//! Lives as long as the window: re-renders the sidebar when accounts change, opens first-run
//! onboarding, and prompts sign-in when Play fails because there is no account.

use super::model::AccountsModel;
use super::sign_in;
use crate::model::{AppModel, Notice};
use crate::views::onboarding;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{Context, Entity, Subscription, Task, Window};
use lodestone_core::types::ErrorKind;

pub struct AccountsHost {
    _subscriptions: Vec<Subscription>,
    _startup: Option<Task<()>>,
}

impl AccountsHost {
    pub fn new(
        app: Entity<AppModel>,
        accounts: Entity<AccountsModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            // The sidebar avatar follows the active account.
            cx.observe(&accounts, |_, _, cx| cx.notify()),
            // Play without an account: ask the user to sign in.
            cx.subscribe_in(&app, window, {
                let (app, accounts) = (app.clone(), accounts.clone());
                move |_, _, notice: &Notice, window, cx| {
                    let Notice::Error {
                        kind: ErrorKind::Auth,
                        ..
                    } = notice
                    else {
                        return;
                    };
                    let known_none = {
                        let m = accounts.read(cx);
                        m.is_loaded() && m.active().is_none()
                    };
                    if known_none && !window.has_active_dialog(cx) {
                        sign_in::open(&app, window, cx);
                    }
                }
            }),
        ];
        // First run: onboarding, once the core has said whether it is needed.
        let startup = app.read(cx).core().cloned().map(|core| {
            let status = core.onboarding().status();
            let app = app.clone();
            cx.spawn_in(window, async move |_, cx| {
                if let Ok(status) = status.await
                    && status.needed
                {
                    let _ = cx.update(|window, cx| onboarding::open(&app, status, window, cx));
                }
            })
        });
        Self {
            _subscriptions: subscriptions,
            _startup: startup,
        }
    }
}

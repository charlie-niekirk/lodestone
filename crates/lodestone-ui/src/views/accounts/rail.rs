//! The accounts button at the foot of the icon rail: the active account's initials, and a
//! popover to switch, add and remove accounts.

use super::host::AccountsHost;
use super::model::{accounts_for, initials};
use super::panel::AccountsPanel;
use crate::model::AppModel;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::*;
use gpui_kit::{Anchor, App, Entity, IntoElement, Window};

/// Element id of the rail button; tests click it.
pub const BUTTON_ID: &str = "nav-accounts";

/// The sidebar account button. Creates (once per window) the views behind it: the popover panel
/// and the host that opens onboarding and the sign-in prompt.
pub fn account_button(
    model: &Entity<AppModel>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let accounts = accounts_for(model, cx);
    let panel = window.use_keyed_state("accounts-panel-state", cx, |_, cx| {
        AccountsPanel::new(model.clone(), accounts.clone(), cx)
    });
    // Kept alive with the window; it re-renders the rail when the accounts change.
    let _host = window.use_keyed_state("accounts-host-state", cx, |window, cx| {
        AccountsHost::new(model.clone(), accounts.clone(), window, cx)
    });

    let (label, tooltip) = match accounts.read(cx).active() {
        Some(account) => (
            Some(initials(&account.profile.name)),
            format!("{} — accounts", account.profile.name),
        ),
        None => (None, "Accounts".to_owned()),
    };
    let button = Button::new(BUTTON_ID)
        .ghost()
        .tooltip(tooltip)
        .when_some(label, |b, label| b.label(label))
        .when(accounts.read(cx).active().is_none(), |b| {
            b.icon(Icon::new(IconName::CircleUser))
        });
    Popover::new("accounts-popover")
        .anchor(Anchor::BottomLeft)
        .trigger(button)
        .content(move |_, _, _| panel.clone())
}

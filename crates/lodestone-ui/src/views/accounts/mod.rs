//! Accounts: the sidebar avatar and its popover, the sign-in dialog, the Settings ▸ Accounts page
//! and the "sign in to play" prompt.
//!
//! * [`model`] mirrors `core.accounts()`; reach it with [`accounts_for`].
//! * [`sign_in`] is the sign-in flow (also the first step of onboarding).
//! * [`rail`] is the sidebar button; [`settings`] registers the Settings page.

mod host;
pub mod model;
mod panel;
pub mod rail;
mod settings;
pub mod sign_in;

pub use model::{AccountsModel, accounts_for, initials};
pub use rail::account_button;
pub use settings::SECTION;
pub use sign_in::{SignInEvent, SignInView};

use gpui_kit::component::StyledExt;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Pixels, SharedString, TestSupportExt as _, div, hsla};

/// FNV-1a, so an account always gets the same colour.
fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// The account's avatar: its initials on a colour derived from its id. (Heads from the skin
/// arrive with the skins PR.)
pub fn avatar(id: &str, name: &str, size: Pixels, dark: bool) -> AnyElement {
    let hue = (hash(id) % 360) as f32 / 360.0;
    div()
        .id(SharedString::from(format!("avatar-{id}")))
        .test_support()
        .size(size)
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(hsla(hue, 0.45, if dark { 0.32 } else { 0.5 }, 1.0))
        .text_color(hsla(0., 0., 1., 0.95))
        .font_semibold()
        .text_size(size * 0.4)
        .child(initials(name))
        .into_any_element()
}

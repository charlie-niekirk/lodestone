//! Settings ▸ Accounts: the account list, adding accounts, and a warning when secrets are
//! kept in a plain file instead of the OS credential store.

use super::model::{AccountsModel, accounts_for, kind_label};
use super::{avatar, sign_in};
use crate::model::AppModel;
use crate::views::settings::SettingsSection;
use gpui_kit::assets::IconName;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, Render, SharedString, Subscription, TestSupportExt as _, Window,
    div, px,
};

pub const SECTION: SettingsSection = SettingsSection {
    id: "accounts",
    build: |model| {
        let model = model.clone();
        SettingPage::new("Accounts")
            .icon(Icon::new(IconName::CircleUser))
            .group(
                SettingGroup::new()
                    .title("Minecraft accounts")
                    .item(SettingItem::render(move |_, window, cx| {
                        let (app, accounts) = (model.clone(), accounts_for(&model, cx));
                        // One view per window, so it re-renders on its own when accounts change.
                        window.use_keyed_state("accounts-settings-state", cx, |_, cx| {
                            AccountsSettings::new(app, accounts, cx)
                        })
                    })),
            )
    },
};

struct AccountsSettings {
    app: Entity<AppModel>,
    accounts: Entity<AccountsModel>,
    _subscription: Subscription,
}

impl AccountsSettings {
    fn new(app: Entity<AppModel>, accounts: Entity<AccountsModel>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&accounts, |_, _, cx| cx.notify());
        accounts.update(cx, |m, cx| m.check_secret_store(cx));
        Self {
            app,
            accounts,
            _subscription: subscription,
        }
    }
}

impl Render for AccountsSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, border, dark) = {
            let t = cx.theme();
            (t.muted_foreground, t.border, t.is_dark())
        };
        let (accounts, fallback, configured) = {
            let m = self.accounts.read(cx);
            (
                m.accounts().to_vec(),
                m.secret_fallback() == Some(true),
                m.sign_in_configured(),
            )
        };
        let rows: Vec<AnyElement> = accounts
            .iter()
            .map(|account| {
                let id = account.id.clone();
                let (is_active, confirming) = {
                    let m = self.accounts.read(cx);
                    (m.is_active(&id), m.is_confirming_remove(&id))
                };
                let (switch_to, remove) = (id.clone(), id.clone());
                let (accounts_a, accounts_b) = (self.accounts.clone(), self.accounts.clone());
                h_flex()
                    .id(SharedString::from(format!("settings-account-{id}")))
                    .test_support()
                    .gap_3()
                    .py_2()
                    .items_center()
                    .child(avatar(id.as_str(), &account.profile.name, px(32.), dark))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .truncate()
                                    .child(account.profile.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(kind_label(account.kind)),
                            ),
                    )
                    .child(if is_active {
                        div()
                            .id(SharedString::from(format!("settings-active-{id}")))
                            .test_support()
                            .text_xs()
                            .text_color(muted)
                            .child("Active")
                            .into_any_element()
                    } else {
                        Button::new(SharedString::from(format!("settings-switch-{id}")))
                            .small()
                            .outline()
                            .label("Use this account")
                            .on_click(move |_, _, cx| {
                                accounts_a.update(cx, |m, cx| m.switch(&switch_to, cx));
                            })
                            .into_any_element()
                    })
                    .child(
                        Button::new(SharedString::from(format!("settings-remove-{id}")))
                            .small()
                            .ghost()
                            .label(if confirming {
                                "Click again to remove"
                            } else {
                                "Remove"
                            })
                            .on_click(move |_, _, cx| {
                                accounts_b.update(cx, |m, cx| m.remove(&remove, cx));
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let app = self.app.clone();
        v_flex()
            .id("settings-accounts")
            .test_support()
            .w_full()
            .gap_2()
            .when(fallback, |col| {
                col.child(
                    div().id("secret-fallback-warning").test_support().child(
                        Alert::warning(
                            "secret-fallback-alert",
                            "Your system's credential store isn't available, so Lodestone keeps \
                             sign-in tokens in a file in its data folder (readable only by you). \
                             Anyone who can read your files could use them.",
                        )
                        .title("Sign-in tokens are stored in a plain file"),
                    ),
                )
            })
            .child(if rows.is_empty() {
                div()
                    .id("settings-accounts-empty")
                    .test_support()
                    .py_2()
                    .text_sm()
                    .text_color(muted)
                    .child("No accounts yet.")
                    .into_any_element()
            } else {
                v_flex().children(rows).into_any_element()
            })
            .when(!configured, |col| {
                col.child(
                    div()
                        .id("settings-sign-in-unavailable")
                        .test_support()
                        .text_xs()
                        .text_color(muted)
                        .child("Microsoft sign-in isn't available in this build."),
                )
            })
            .child(div().h(px(1.)).w_full().bg(border))
            .child(
                h_flex().child(
                    Button::new("settings-add-account")
                        .small()
                        .primary()
                        .icon(Icon::new(IconName::Plus))
                        .label("Add account")
                        .on_click(move |_, window, cx| sign_in::open(&app, window, cx)),
                ),
            )
    }
}

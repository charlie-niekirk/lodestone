//! The popover behind the sidebar avatar: accounts, switch, add, remove, manage.

use super::model::{AccountsModel, kind_label};
use super::{avatar, sign_in};
use crate::model::AppModel;
use crate::routes::Route;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, StyledExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, Render, SharedString, Subscription, TestSupportExt as _, Window,
    div, px,
};

pub struct AccountsPanel {
    app: Entity<AppModel>,
    accounts: Entity<AccountsModel>,
    _subscription: Subscription,
}

impl AccountsPanel {
    pub fn new(
        app: Entity<AppModel>,
        accounts: Entity<AccountsModel>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&accounts, |_, _, cx| cx.notify());
        Self {
            app,
            accounts,
            _subscription: subscription,
        }
    }
}

impl Render for AccountsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (muted, accent, border, dark) = {
            let t = cx.theme();
            (t.muted_foreground, t.accent, t.border, t.is_dark())
        };
        let (accounts, active, loaded) = {
            let m = self.accounts.read(cx);
            (
                m.accounts().to_vec(),
                m.active().map(|a| a.id.clone()),
                m.is_loaded(),
            )
        };
        let rows: Vec<AnyElement> = accounts
            .iter()
            .map(|account| {
                let id = account.id.clone();
                let is_active = active.as_ref() == Some(&id);
                let confirming = self.accounts.read(cx).is_confirming_remove(&id);
                let (switch_to, remove) = (id.clone(), id.clone());
                let (accounts_a, accounts_b) = (self.accounts.clone(), self.accounts.clone());
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("account-row-{id}")))
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .px_2()
                            .py_1p5()
                            .items_center()
                            .rounded_md()
                            .cursor_pointer()
                            .when(is_active, |row| row.bg(accent))
                            .hover(|row| row.bg(accent))
                            .on_click(move |_, _, cx| {
                                accounts_a.update(cx, |m, cx| m.switch(&switch_to, cx));
                            })
                            .child(avatar(id.as_str(), &account.profile.name, px(28.), dark))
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
                            .when(is_active, |row| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!("account-active-{id}")))
                                        .test_support()
                                        .child(Icon::new(IconName::Check).small()),
                                )
                            }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("remove-account-{id}")))
                            .ghost()
                            .xsmall()
                            .when(confirming, |b| b.label("Remove?"))
                            .when(!confirming, |b| b.icon(Icon::new(IconName::Delete)))
                            .tooltip(if confirming {
                                "Click again to remove this account from Lodestone"
                            } else {
                                "Remove account"
                            })
                            .on_click(move |_, _, cx| {
                                accounts_b.update(cx, |m, cx| m.remove(&remove, cx));
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let body: AnyElement = if rows.is_empty() {
            div()
                .id("accounts-empty")
                .test_support()
                .py_3()
                .text_sm()
                .text_color(muted)
                .child(if loaded {
                    "No accounts yet. Add one to play."
                } else {
                    "Loading…"
                })
                .into_any_element()
        } else {
            v_flex().gap_0p5().children(rows).into_any_element()
        };

        let (app_add, app_manage) = (self.app.clone(), self.app.clone());
        v_flex()
            .id("accounts-panel")
            .test_support()
            .w(px(300.))
            .gap_2()
            .child(div().text_sm().font_semibold().child("Accounts"))
            .child(body)
            .child(div().h(px(1.)).w_full().bg(border))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("add-account")
                            .small()
                            .primary()
                            .icon(Icon::new(IconName::Plus))
                            .label("Add account")
                            .on_click(move |_, window, cx| sign_in::open(&app_add, window, cx)),
                    )
                    .child(
                        Button::new("manage-accounts")
                            .small()
                            .ghost()
                            .label("Manage")
                            .on_click(move |_, _, cx| {
                                app_manage.update(cx, |m, cx| m.go(Route::Settings, cx));
                            }),
                    ),
            )
    }
}

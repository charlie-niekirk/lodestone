//! Instance detail: header + tab bar + the active tab's content.
//!
//! # Adding an instance tab (one line)
//!
//! 1. Create `views/instance/<tab>.rs` (or a `views/<feature>/` module) with a view and
//!    a `pub const TAB: InstanceTabEntry`.
//! 2. Append `<tab>::TAB` to [`INSTANCE_TABS`] below, in tab order.

use crate::model::{AppModel, InstanceKey, InstanceState};
use crate::views::widgets::{empty_state, instance_tile};
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme, Disableable, Icon, StyledExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyView, App, Context, Entity, Render, SharedString, Subscription, Window, div, px,
};
use std::collections::HashMap;

mod content;
mod logs;
mod overview;
mod settings;

/// Identifies an instance tab. A string id (not an enum) so later PRs add tabs
/// without touching a shared type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstanceTab(pub &'static str);

impl InstanceTab {
    pub const OVERVIEW: InstanceTab = InstanceTab("overview");
    pub const CONTENT: InstanceTab = InstanceTab("content");
    pub const LOGS: InstanceTab = InstanceTab("logs");
    pub const SETTINGS: InstanceTab = InstanceTab("settings");
}

/// One tab on the instance detail page.
pub struct InstanceTabEntry {
    pub tab: InstanceTab,
    pub label: &'static str,
    pub icon: IconName,
    /// Builds the tab's view for one instance; cached per (instance, tab).
    pub build: fn(&InstanceKey, &Entity<AppModel>, &mut Window, &mut App) -> AnyView,
}

/// **Instance tab registry.** One line per tab, in display order. The first
/// entry is where an instance opens.
// One entry per line with a trailing comma, so parallel PRs append lines without
// conflicting; `rustfmt::skip` stops rustfmt from collapsing the list.
#[rustfmt::skip]
pub static INSTANCE_TABS: &[InstanceTabEntry] = &[
    overview::TAB,
    content::TAB,
    logs::TAB,
    settings::TAB,
];

pub fn tab_entry(tab: InstanceTab) -> Option<&'static InstanceTabEntry> {
    INSTANCE_TABS.iter().find(|entry| entry.tab == tab)
}

/// The detail page for one instance. Owned by the shell; re-created when you open a different instance.
pub struct InstanceView {
    key: InstanceKey,
    model: Entity<AppModel>,
    tabs: HashMap<InstanceTab, AnyView>,
    _model_subscription: Subscription,
}

impl InstanceView {
    pub fn new(key: InstanceKey, model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&model, |_, _, cx| cx.notify());
        Self {
            key,
            model,
            tabs: HashMap::new(),
            _model_subscription: subscription,
        }
    }

    pub fn key(&self) -> &InstanceKey {
        &self.key
    }

    fn active_tab(&self, cx: &App) -> InstanceTab {
        match self.model.read(cx).route() {
            // An id no registry entry owns (a tab removed or never registered) falls
            // back to the first tab, for the highlight *and* the body.
            crate::routes::Route::Instance(key, tab)
                if key == &self.key && tab_entry(*tab).is_some() =>
            {
                *tab
            }
            _ => INSTANCE_TABS[0].tab,
        }
    }

    fn tab_content(
        &mut self,
        tab: InstanceTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(entry) = tab_entry(tab) else {
            return div().into_any_element();
        };
        let view = match self.tabs.get(&tab) {
            Some(view) => view.clone(),
            None => {
                let view = (entry.build)(&self.key, &self.model, window, cx);
                self.tabs.insert(tab, view.clone());
                view
            }
        };
        div().size_full().child(view).into_any_element()
    }
}

impl Render for InstanceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let item = self.model.read(cx).instance(&self.key).cloned();
        let Some(item) = item else {
            return div()
                .id("instance-missing")
                .test_support()
                .size_full()
                .child(empty_state(
                    IconName::Library,
                    "Instance not found",
                    "It may have been deleted. Press Esc to go back.",
                    window,
                    cx,
                ))
                .into_any_element();
        };

        let active = self.active_tab(cx);
        let active_ix = INSTANCE_TABS
            .iter()
            .position(|entry| entry.tab == active)
            .unwrap_or(0);
        let running = item.state.is_running();
        let launching = matches!(item.state, InstanceState::Launching { .. });
        let installing = matches!(item.state, InstanceState::Installing { .. });
        // Stopping: the button becomes "Force stop" (a second stop request kills the game).
        let stopping = item.state == InstanceState::Stopping;
        let muted = cx.theme().muted_foreground;
        let model = self.model.clone();
        let key = self.key.clone();
        let tile = instance_tile(&item, px(56.), cx);

        let tab_bar = TabBar::new("instance-tabs")
            .underline()
            .selected_index(active_ix)
            .on_click({
                let model = self.model.clone();
                move |ix, _, cx| {
                    if let Some(entry) = INSTANCE_TABS.get(*ix) {
                        let tab = entry.tab;
                        model.update(cx, |m, cx| m.set_instance_tab(tab, cx));
                    }
                }
            })
            .children(INSTANCE_TABS.iter().map(|entry| {
                Tab::new()
                    .label(entry.label)
                    .aria_label(SharedString::from(format!("{} tab", entry.label)))
                    .prefix(Icon::new(entry.icon))
            }));

        v_flex()
            .id("instance-detail")
            .test_support()
            .size_full()
            .child(
                h_flex()
                    .px_6()
                    .pt_4()
                    .pb_3()
                    .gap_4()
                    .items_center()
                    .child(
                        Button::new("back")
                            .ghost()
                            .icon(Icon::new(IconName::ArrowLeft))
                            .tooltip("Back to library (Esc)")
                            .on_click({
                                let model = self.model.clone();
                                move |_, _, cx| {
                                    model.update(cx, |m, cx| {
                                        m.back(cx);
                                    })
                                }
                            }),
                    )
                    .child(tile)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id("instance-title")
                                    .text_xl()
                                    .font_semibold()
                                    .truncate()
                                    .child(item.name.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(format!("Minecraft {} · {}", item.version, item.loader)),
                            ),
                    )
                    .child(
                        Button::new("instance-play")
                            .icon(Icon::new(if running || launching || stopping {
                                IconName::Square
                            } else {
                                IconName::Play
                            }))
                            .label(match &item.state {
                                InstanceState::Running => "Stop",
                                InstanceState::Launching { .. } => "Cancel",
                                InstanceState::Stopping => "Force stop",
                                _ => "Play",
                            })
                            .map(|b| {
                                if running || launching || stopping {
                                    b.danger()
                                } else {
                                    b.primary()
                                }
                            })
                            .disabled(installing)
                            .on_click(move |_, _, cx| {
                                model.update(cx, |m, cx| m.play_or_stop(&key, cx));
                            }),
                    ),
            )
            .child(div().px_6().child(tab_bar))
            .child(
                div()
                    .id("instance-tab-content")
                    .flex_1()
                    .min_h_0()
                    .child(self.tab_content(active, window, cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn tab_ids_are_unique() {
        let mut seen = HashSet::new();
        for entry in INSTANCE_TABS {
            assert!(seen.insert(entry.tab), "duplicate tab {:?}", entry.tab);
        }
        assert_eq!(INSTANCE_TABS[0].tab, InstanceTab::OVERVIEW);
    }
}

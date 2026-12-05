//! Settings: a `gpui-component` settings page per registered section.
//!
//! # Adding a settings section (one line)
//!
//! 1. Create `views/settings/<section>.rs` (or a `views/<feature>/` module) with a
//!    `pub const SECTION: SettingsSection`.
//! 2. Append `<section>::SECTION` to [`SETTINGS_SECTIONS`] below, in sidebar order.

use crate::model::AppModel;
use crate::routes::{Placement, Route, RouteEntry};
use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::setting::{SettingPage, Settings};
use gpui_kit::prelude::*;
use gpui_kit::{Context, Entity, Render, Subscription, Window, div};

mod appearance;
mod general;
mod java;

/// Sidebar registration (see `routes.rs`).
pub const ROUTE: RouteEntry = RouteEntry {
    section: "settings",
    label: "Settings",
    icon: IconName::Settings,
    placement: Placement::Footer,
    route: || Route::Settings,
    build: |model, _, cx| cx.new(|cx| SettingsView::new(model.clone(), cx)).into(),
};

/// One page in the settings sidebar.
pub struct SettingsSection {
    /// Stable id, unique across sections.
    pub id: &'static str,
    /// Builds the page. Fields read and write `AppModel` through the entity.
    pub build: fn(&Entity<AppModel>) -> SettingPage,
}

/// **Settings section registry.** One line per section, in display order.
// One entry per line with a trailing comma, so parallel PRs append lines without
// conflicting; `rustfmt::skip` stops rustfmt from collapsing the list.
#[rustfmt::skip]
pub static SETTINGS_SECTIONS: &[SettingsSection] = &[
    general::SECTION,
    java::SECTION,
    crate::views::accounts::SECTION,
    appearance::SECTION,
];

pub struct SettingsView {
    model: Entity<AppModel>,
    _model_subscription: Subscription,
}

impl SettingsView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&model, |_, _, cx| cx.notify());
        Self {
            model,
            _model_subscription: subscription,
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = SETTINGS_SECTIONS
            .iter()
            .map(|section| (section.build)(&self.model));
        div().id("settings").test_support().size_full().child(
            Settings::new("settings-pages")
                .pages(pages)
                .render(window, cx),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn section_ids_are_unique() {
        let mut seen = HashSet::new();
        for section in SETTINGS_SECTIONS {
            assert!(seen.insert(section.id), "duplicate section {}", section.id);
        }
    }
}

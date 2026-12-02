//! Browse: content discovery. Placeholder until the content PRs land.

use crate::routes::{Placement, Route, RouteEntry};
use crate::views::widgets::empty_state;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Render, Window};

/// Sidebar registration (see `routes.rs`).
pub const ROUTE: RouteEntry = RouteEntry {
    section: "browse",
    label: "Browse",
    icon: IconName::Compass,
    placement: Placement::Main,
    route: || Route::Browse,
    build: |_, _, cx| cx.new(|_| BrowseView).into(),
};

pub struct BrowseView;

impl Render for BrowseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        empty_state(
            IconName::Compass,
            "Browse content",
            "Search Modrinth and CurseForge for mods, modpacks and more.",
            window,
            cx,
        )
    }
}

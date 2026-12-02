//! Content tab placeholder (mods, resource packs, shaders — arrives with the content PRs).

use super::{InstanceTab, InstanceTabEntry};
use crate::views::widgets::empty_state;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Render, Window};

pub const TAB: InstanceTabEntry = InstanceTabEntry {
    tab: InstanceTab::CONTENT,
    label: "Content",
    icon: IconName::Boxes,
    build: |_, _, _, cx| cx.new(|_| Content).into(),
};

struct Content;

impl Render for Content {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        empty_state(
            IconName::Boxes,
            "Content",
            "Mods, resource packs and shaders will be managed here.",
            window,
            cx,
        )
    }
}

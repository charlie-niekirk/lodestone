//! Per-instance settings tab placeholder.

use super::{InstanceTab, InstanceTabEntry};
use crate::views::widgets::empty_state;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Render, Window};

pub const TAB: InstanceTabEntry = InstanceTabEntry {
    tab: InstanceTab::SETTINGS,
    label: "Settings",
    icon: IconName::Settings2,
    build: |_, _, _, cx| cx.new(|_| InstanceSettings).into(),
};

struct InstanceSettings;

impl Render for InstanceSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        empty_state(
            IconName::Settings2,
            "Instance settings",
            "Java, memory and launch overrides for this instance will live here.",
            window,
            cx,
        )
    }
}

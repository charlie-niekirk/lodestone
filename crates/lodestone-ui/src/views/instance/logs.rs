//! Logs tab placeholder.

use super::{InstanceTab, InstanceTabEntry};
use crate::views::widgets::empty_state;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::*;
use gpui_kit::{Context, Render, Window};

pub const TAB: InstanceTabEntry = InstanceTabEntry {
    tab: InstanceTab::LOGS,
    label: "Logs",
    icon: IconName::SquareTerminal,
    build: |_, _, _, cx| cx.new(|_| Logs).into(),
};

struct Logs;

impl Render for Logs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        empty_state(
            IconName::SquareTerminal,
            "Logs",
            "Game output and crash reports will stream here.",
            window,
            cx,
        )
    }
}

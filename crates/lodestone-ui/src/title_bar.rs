//! Custom title bar: leaves room for the macOS traffic lights (the
//! `gpui-component` bar pads its left edge), a search placeholder in the middle
//! and the downloads button (with its popover) on the right.

use crate::model::AppModel;
use crate::views::downloads::{DownloadsPanel, running_jobs};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, TitleBar, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::{Anchor, App, Entity, IntoElement, div, px};

/// Id of the downloads button.
pub const DOWNLOADS_ID: &str = "downloads";

pub fn title_bar(
    model: &Entity<AppModel>,
    downloads: &Entity<DownloadsPanel>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let (muted, border, surface) = (theme.muted_foreground, theme.border, theme.background);
    let running = running_jobs(model.read(cx));
    let panel = downloads.clone();
    let button = Button::new(DOWNLOADS_ID)
        .ghost()
        .small()
        .icon(Icon::new(IconName::Download))
        .tooltip("Downloads")
        .when(running > 0, |b| b.label(running.to_string()));
    TitleBar::new().child(
        h_flex()
            .w_full()
            .items_center()
            .pr_3()
            .gap_3()
            .child(div().flex_1())
            .child(
                // Placeholder for the command palette (PR-501); intentionally inert.
                h_flex()
                    .id("title-search")
                    .w(px(320.))
                    .h(px(24.))
                    .px_2p5()
                    .gap_2()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(surface)
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(IconName::Search).small())
                    .child("Search instances and content…"),
            )
            .child(
                h_flex().flex_1().justify_end().child(
                    Popover::new("downloads-popover")
                        .anchor(Anchor::TopRight)
                        .trigger(button)
                        .content(move |_, _, _| panel.clone()),
                ),
            ),
    )
}

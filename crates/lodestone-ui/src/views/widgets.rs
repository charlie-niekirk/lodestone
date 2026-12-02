//! Small shared building blocks.

use crate::model::LibraryItem;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, StyledExt, empty::*, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Pixels, Window, div, hsla, img};

/// FNV-1a, so a given key always gets the same tile colour.
fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// The instance thumbnail: the on-disk image the core produced, or a generated
/// letter tile. Never loads URLs.
pub fn instance_tile(item: &LibraryItem, size: Pixels, cx: &App) -> AnyElement {
    let base = div()
        .size(size)
        .flex_shrink_0()
        .rounded_lg()
        .overflow_hidden();
    if let Some(path) = &item.icon {
        return base.child(img(path.clone()).size_full()).into_any_element();
    }
    let hue = (hash(item.key.as_str()) % 360) as f32 / 360.0;
    let dark = cx.theme().is_dark();
    let bg = hsla(hue, 0.45, if dark { 0.32 } else { 0.52 }, 1.0);
    let letter = item
        .name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".into());
    base.flex()
        .items_center()
        .justify_center()
        .bg(bg)
        .text_color(hsla(0., 0., 1., 0.95))
        .font_semibold()
        .text_size(size * 0.45)
        .child(letter)
        .into_any_element()
}

/// Centered "nothing here" panel used for placeholders and empty states.
pub fn empty_state(
    icon: IconName,
    title: &'static str,
    description: &'static str,
    _window: &mut Window,
    _cx: &mut App,
) -> impl IntoElement {
    v_flex().size_full().items_center().justify_center().child(
        Empty::new().header(
            EmptyHeader::new()
                .media(
                    EmptyMedia::new()
                        .with_variant(EmptyMediaVariant::Icon)
                        .child(Icon::new(icon)),
                )
                .title(EmptyTitle::new().child(title))
                .description(EmptyDescription::new().child(description)),
        ),
    )
}

/// A muted caption above a value, for the Overview facts grid.
pub fn fact(label: &'static str, value: impl IntoElement, cx: &App) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(h_flex().text_sm().child(value))
}

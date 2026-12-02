//! Small shared building blocks.

use crate::model::LibraryItem;
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, StyledExt, empty::*, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Pixels, SharedString, TestSupportExt as _, Window, div, hsla, img,
};

/// FNV-1a, so a given key always gets the same tile colour.
fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

/// The generated letter tile: first letter of the name on a colour derived from the key.
fn letter_tile(key: &str, name: &str, size: Pixels, dark: bool) -> AnyElement {
    let hue = (hash(key) % 360) as f32 / 360.0;
    let bg = hsla(hue, 0.45, if dark { 0.32 } else { 0.52 }, 1.0);
    let letter = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".into());
    div()
        .id(SharedString::from(format!("tile-{key}")))
        .test_support()
        .size(size)
        .flex_shrink_0()
        .rounded_lg()
        .flex()
        .items_center()
        .justify_center()
        .bg(bg)
        .text_color(hsla(0., 0., 1., 0.95))
        .font_semibold()
        .text_size(size * 0.45)
        .child(letter)
        .into_any_element()
}

/// The instance thumbnail: the on-disk image the core produced, or a generated
/// letter tile. Never loads URLs. A missing or corrupt image (and the moment while
/// it loads) shows the letter tile instead of an empty box.
pub fn instance_tile(item: &LibraryItem, size: Pixels, cx: &App) -> AnyElement {
    let dark = cx.theme().is_dark();
    let Some(path) = &item.icon else {
        return letter_tile(item.key.as_str(), &item.name, size, dark);
    };
    let fallback = {
        let (key, name) = (item.key.to_string(), item.name.clone());
        move || letter_tile(&key, &name, size, dark)
    };
    div()
        .size(size)
        .flex_shrink_0()
        .rounded_lg()
        .overflow_hidden()
        .child(
            img(path.clone())
                .size_full()
                .with_loading(fallback.clone())
                .with_fallback(fallback),
        )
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

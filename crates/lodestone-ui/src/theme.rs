//! The Lodestone theme, layered on top of `gpui-component`'s theme system.
//!
//! Two registered configs (`Lodestone Light` / `Lodestone Dark`) override the
//! stock palette with a teal accent, a cool neutral surface ramp and slightly
//! tinted chrome. Anything not listed falls back to the stock theme.

use crate::model::ThemePreference;
use gpui_kit::component::{Theme, ThemeConfig, ThemeMode};
use gpui_kit::{App, WindowAppearance};
use std::rc::Rc;

const LIGHT: &str = r##"{
  "name": "Lodestone Light",
  "mode": "light",
  "radius": 8,
  "radius.lg": 12,
  "colors": {
    "background": "#F6F7F9",
    "foreground": "#14171C",
    "border": "#E1E4E9",
    "input.border": "#D3D8DF",
    "muted.background": "#ECEEF2",
    "muted.foreground": "#667085",
    "primary.background": "#0F8B8D",
    "primary.hover.background": "#0C7779",
    "primary.active.background": "#0A6567",
    "primary.foreground": "#FFFFFF",
    "ring": "#0F8B8D",
    "accent.background": "#E4E8ED",
    "accent.foreground": "#14171C",
    "secondary.background": "#E8EBF0",
    "secondary.hover.background": "#DEE2E8",
    "secondary.active.background": "#D3D8DF",
    "secondary.foreground": "#14171C",
    "popover.background": "#FFFFFF",
    "popover.foreground": "#14171C",
    "group_box.background": "#FFFFFF",
    "group_box.foreground": "#14171C",
    "sidebar.background": "#EDEFF3",
    "sidebar.border": "#DFE2E8",
    "sidebar.foreground": "#14171C",
    "sidebar.accent.background": "#DCE1E8",
    "sidebar.accent.foreground": "#14171C",
    "sidebar.primary.background": "#0F8B8D",
    "sidebar.primary.foreground": "#FFFFFF",
    "title_bar.background": "#EDEFF3",
    "title_bar.border": "#DFE2E8",
    "tab_bar.background": "#00000000",
    "tab.active.background": "#00000000",
    "link": "#0C7779",
    "link.hover": "#0A6567",
    "link.active": "#0A6567",
    "progress_bar.background": "#0F8B8D",
    "selection.background": "#0F8B8D40",
    "list.active.background": "#0F8B8D1A",
    "list.active.border": "#0F8B8D",
    "list.hover.background": "#E4E8ED",
    "scrollbar.thumb.background": "#98A2B3E6",
    "scrollbar.thumb.hover.background": "#98A2B3"
  }
}"##;

const DARK: &str = r##"{
  "name": "Lodestone Dark",
  "mode": "dark",
  "radius": 8,
  "radius.lg": 12,
  "colors": {
    "background": "#0E1116",
    "foreground": "#E8ECF1",
    "border": "#222831",
    "input.border": "#2C3440",
    "muted.background": "#1A1F27",
    "muted.foreground": "#8B95A5",
    "primary.background": "#34C9BB",
    "primary.hover.background": "#4FD8CB",
    "primary.active.background": "#22B3A6",
    "primary.foreground": "#04211F",
    "ring": "#34C9BB",
    "accent.background": "#1E242D",
    "accent.foreground": "#E8ECF1",
    "secondary.background": "#1E242D",
    "secondary.hover.background": "#262D38",
    "secondary.active.background": "#2E3643",
    "secondary.foreground": "#E8ECF1",
    "popover.background": "#151A21",
    "popover.foreground": "#E8ECF1",
    "group_box.background": "#151A21",
    "group_box.foreground": "#E8ECF1",
    "sidebar.background": "#0A0D11",
    "sidebar.border": "#1B2028",
    "sidebar.foreground": "#E8ECF1",
    "sidebar.accent.background": "#1B2028",
    "sidebar.accent.foreground": "#E8ECF1",
    "sidebar.primary.background": "#34C9BB",
    "sidebar.primary.foreground": "#04211F",
    "title_bar.background": "#0A0D11",
    "title_bar.border": "#1B2028",
    "tab_bar.background": "#00000000",
    "tab.active.background": "#00000000",
    "link": "#5BE0D3",
    "link.hover": "#7FE8DD",
    "link.active": "#7FE8DD",
    "progress_bar.background": "#34C9BB",
    "selection.background": "#34C9BB40",
    "list.active.background": "#34C9BB1F",
    "list.active.border": "#34C9BB",
    "list.hover.background": "#1E242D",
    "scrollbar.thumb.background": "#4B5565E6",
    "scrollbar.thumb.hover.background": "#4B5565"
  }
}"##;

fn parse(json: &str) -> Rc<ThemeConfig> {
    // The strings above are compile-time constants covered by `configs_parse` below.
    let config = serde_json::from_str::<ThemeConfig>(json).unwrap_or_default();
    Rc::new(config)
}

/// The Lodestone light and dark configs.
pub fn configs() -> (Rc<ThemeConfig>, Rc<ThemeConfig>) {
    (parse(LIGHT), parse(DARK))
}

/// Register the Lodestone configs as the active light and dark themes.
/// Call once after `gpui_kit::init`.
pub fn install(cx: &mut App) {
    let (light, dark) = configs();
    Theme::update(cx, |theme| {
        theme.apply_config(&dark);
        theme.apply_config(&light);
    });
}

/// Resolve a preference against the OS appearance.
pub fn resolve(preference: ThemePreference, system: WindowAppearance) -> ThemeMode {
    match preference {
        ThemePreference::Light => ThemeMode::Light,
        ThemePreference::Dark => ThemeMode::Dark,
        ThemePreference::System => system.into(),
    }
}

/// Make `preference` the active theme. `system` is the window's current appearance
/// (`window.appearance()`), used only for [`ThemePreference::System`].
pub fn apply(preference: ThemePreference, system: WindowAppearance, cx: &mut App) {
    let mode = resolve(preference, system);
    Theme::change(mode, None, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs_parse() {
        let (light, dark) = configs();
        assert_eq!(&*light.name, "Lodestone Light");
        assert_eq!(&*dark.name, "Lodestone Dark");
        assert!(!light.mode.is_dark());
        assert!(dark.mode.is_dark());
        assert!(light.colors.primary.is_some());
        assert!(dark.colors.primary.is_some());
    }

    #[test]
    fn preference_resolution() {
        assert_eq!(
            resolve(ThemePreference::Light, WindowAppearance::Dark),
            ThemeMode::Light
        );
        assert_eq!(
            resolve(ThemePreference::System, WindowAppearance::Dark),
            ThemeMode::Dark
        );
    }
}

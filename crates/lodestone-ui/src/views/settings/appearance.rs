//! Appearance: the theme switch.

use super::SettingsSection;
use crate::model::ThemePreference;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem, SettingPage};
use gpui_kit::component::{Icon, Selectable, Sizable, h_flex};
use gpui_kit::prelude::*;

pub const SECTION: SettingsSection = SettingsSection {
    id: "appearance",
    build: |model| {
        let model = model.clone();
        SettingPage::new("Appearance")
            .icon(Icon::new(IconName::Palette))
            .group(
                SettingGroup::new().title("Theme").item(
                    SettingItem::new(
                        "Color theme",
                        SettingField::render(move |_, _, cx| {
                            let current = model.read(cx).settings.theme;
                            h_flex().gap_1().children(ThemePreference::ALL.map(|pref| {
                                let model = model.clone();
                                Button::new(format!("theme-{}", pref.label().to_lowercase()))
                                    .small()
                                    .outline()
                                    .label(pref.label())
                                    .selected(current == pref)
                                    .on_click(move |_, _, cx| {
                                        model.update(cx, |m, cx| m.set_theme(pref, cx))
                                    })
                            }))
                        }),
                    )
                    .description("System follows your OS appearance."),
                ),
            )
    },
};

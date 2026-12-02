//! General launcher behaviour.

use super::SettingsSection;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::setting::{SettingField, SettingGroup, SettingItem, SettingPage};

pub const SECTION: SettingsSection = SettingsSection {
    id: "general",
    build: |model| {
        let (read_close, write_close) = (model.clone(), model.clone());
        let (read_updates, write_updates) = (model.clone(), model.clone());
        SettingPage::new("General")
            .icon(Icon::new(IconName::Settings))
            .default_open(true)
            .group(
                SettingGroup::new()
                    .title("Launcher")
                    .item(
                        SettingItem::new(
                            "Close launcher when the game starts",
                            SettingField::switch(
                                move |cx| read_close.read(cx).settings.close_on_launch,
                                move |value, cx| {
                                    write_close.update(cx, |m, cx| {
                                        m.settings.close_on_launch = value;
                                        cx.notify();
                                    })
                                },
                            )
                            .default_value(false),
                        )
                        .description("Reopen it from the dock or tray after you quit Minecraft."),
                    )
                    .item(SettingItem::new(
                        "Check for updates on startup",
                        SettingField::switch(
                            move |cx| read_updates.read(cx).settings.check_updates,
                            move |value, cx| {
                                write_updates.update(cx, |m, cx| {
                                    m.settings.check_updates = value;
                                    cx.notify();
                                })
                            },
                        )
                        .default_value(true),
                    )),
            )
    },
};

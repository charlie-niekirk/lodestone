//! Java runtime defaults.

use super::SettingsSection;
use gpui_kit::SharedString;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::setting::{
    NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage,
};

pub const SECTION: SettingsSection = SettingsSection {
    id: "java",
    build: |model| {
        let (read_auto, write_auto) = (model.clone(), model.clone());
        let (read_mem, write_mem) = (model.clone(), model.clone());
        let (read_args, write_args) = (model.clone(), model.clone());
        SettingPage::new("Java")
            .icon(Icon::new(IconName::Cpu))
            .group(
                SettingGroup::new()
                    .title("Runtime")
                    .item(
                        SettingItem::new(
                            "Choose Java automatically",
                            SettingField::switch(
                                move |cx| read_auto.read(cx).settings.auto_java,
                                move |value, cx| {
                                    write_auto.update(cx, |m, cx| {
                                        m.settings.auto_java = value;
                                        cx.notify();
                                    })
                                },
                            )
                            .default_value(true),
                        )
                        .description(
                            "Lodestone downloads the Java version each Minecraft version needs.",
                        ),
                    )
                    .item(SettingItem::new(
                        "Maximum memory (MB)",
                        SettingField::number_input(
                            NumberFieldOptions {
                                min: 512.0,
                                max: 65_536.0,
                                step: 512.0,
                            },
                            move |cx| f64::from(read_mem.read(cx).settings.max_memory_mb),
                            move |value, cx| {
                                write_mem.update(cx, |m, cx| {
                                    m.settings.max_memory_mb = value as u32;
                                    cx.notify();
                                })
                            },
                        )
                        .default_value(4096.0),
                    ))
                    .item(SettingItem::new(
                        "JVM arguments",
                        SettingField::input(
                            move |cx| {
                                SharedString::from(read_args.read(cx).settings.jvm_args.clone())
                            },
                            move |value, cx| {
                                write_args.update(cx, |m, cx| {
                                    m.settings.jvm_args = value.to_string();
                                    cx.notify();
                                })
                            },
                        ),
                    )),
            )
    },
};

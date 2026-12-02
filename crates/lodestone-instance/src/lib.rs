//! Instances as portable folders.
//!
//! ```text
//! <data>/instances/<id>/instance.toml   # InstanceConfig (source of truth)
//! <data>/instances/<id>/.minecraft/     # the game directory
//! <data>/instances/<id>/icon.png        # optional, ≤ 256 px
//! <data>/settings.toml                  # GlobalSettings
//! <data>/trash/<id>-<timestamp>/        # deleted instances
//! ```
//!
//! Later phases add `lodestone.lock`, snapshots and import/export as sibling modules.

mod config;
mod icon;
mod manager;
mod settings;
mod slug;

pub use config::{
    CURRENT_FORMAT, ICON_FILE, INSTANCE_FILE, Instance, InstanceConfig, InstanceSettings,
    MINECRAFT_DIR, NewInstance, Resolution,
};
pub use manager::InstanceManager;
pub use settings::{EffectiveSettings, GlobalSettings, SETTINGS_FILE, effective_settings};
pub use slug::slugify;

pub use lodestone_types as types;

//! Deterministic mock library for development, tests and screenshots.

use super::{InstanceState, LibraryItem, UnixSeconds};
use lodestone_types::Loader;

/// Fixed "now" (2026-12-02 12:00 UTC) so relative times never drift.
pub const NOW: UnixSeconds = 1_796_212_800;

const DAY: i64 = 86_400;

/// (name, version, loader, group, days since last played — `None` = never)
/// The mock instance whose `icon` points at [`MISSING_ICON`].
pub const MISSING_ICON_NAME: &str = "Skin Showcase";
/// A path that does not exist, so the image fails to load.
pub const MISSING_ICON: &str = "/nonexistent/lodestone-mock-icon.png";

type MockRow = (
    &'static str,
    &'static str,
    Loader,
    Option<&'static str>,
    Option<i64>,
);

const TABLE: &[MockRow] = &[
    (
        "Vanilla Survival",
        "26.1",
        Loader::Vanilla,
        Some("Survival"),
        Some(0),
    ),
    (
        "Create: Above and Beyond",
        "1.20.1",
        Loader::Forge,
        Some("Modpacks"),
        Some(1),
    ),
    (
        "Fabulously Optimized",
        "1.21.1",
        Loader::Fabric,
        Some("Modpacks"),
        Some(2),
    ),
    (
        "Redstone Lab",
        "1.21.4",
        Loader::Vanilla,
        Some("Testing"),
        Some(3),
    ),
    (
        "Cobblemon Adventures",
        "1.21.1",
        Loader::Fabric,
        Some("Modpacks"),
        Some(4),
    ),
    (
        "Hardcore World",
        "1.20.4",
        Loader::Vanilla,
        Some("Survival"),
        Some(5),
    ),
    (
        "All the Mods 10",
        "1.21.1",
        Loader::NeoForge,
        Some("Modpacks"),
        Some(6),
    ),
    (
        "Snapshot Playground",
        "26.2-snapshot-3",
        Loader::Vanilla,
        Some("Testing"),
        Some(7),
    ),
    (
        "Server Mirror: SMP",
        "1.21.1",
        Loader::Fabric,
        Some("Servers"),
        Some(9),
    ),
    (
        "Quilt Experiments",
        "1.21.1",
        Loader::Quilt,
        Some("Testing"),
        Some(11),
    ),
    (
        "Skyblock Reloaded",
        "1.20.1",
        Loader::Forge,
        Some("Modpacks"),
        Some(13),
    ),
    (
        "Retro 1.8.9 PvP",
        "1.8.9",
        Loader::Vanilla,
        Some("Servers"),
        Some(15),
    ),
    (
        "Terralith Worldgen",
        "1.21.1",
        Loader::Fabric,
        Some("Survival"),
        Some(17),
    ),
    ("Photography Pack", "1.20.1", Loader::Fabric, None, Some(19)),
    (
        "Better Minecraft",
        "1.20.1",
        Loader::Fabric,
        Some("Modpacks"),
        Some(21),
    ),
    (
        "Creative Builds",
        "1.21.4",
        Loader::Vanilla,
        Some("Survival"),
        Some(24),
    ),
    (
        "Applied Energistics Test",
        "1.21.1",
        Loader::NeoForge,
        Some("Testing"),
        Some(28),
    ),
    (
        "Hypixel Lobby",
        "1.8.9",
        Loader::Vanilla,
        Some("Servers"),
        Some(31),
    ),
    (
        "Valhelsia 6",
        "1.20.1",
        Loader::Forge,
        Some("Modpacks"),
        Some(36),
    ),
    (
        "Prominence II",
        "1.20.1",
        Loader::Fabric,
        Some("Modpacks"),
        Some(41),
    ),
    ("Old Beta Revival", "1.12.2", Loader::Forge, None, Some(47)),
    (
        "Quilted Fabric API",
        "1.21.1",
        Loader::Quilt,
        Some("Testing"),
        Some(52),
    ),
    (
        "Sodium Benchmarks",
        "1.21.1",
        Loader::Fabric,
        Some("Testing"),
        Some(58),
    ),
    (
        "Vanilla 1.19 Archive",
        "1.19.4",
        Loader::Vanilla,
        Some("Survival"),
        Some(66),
    ),
    (
        "RLCraft Revisit",
        "1.12.2",
        Loader::Forge,
        Some("Modpacks"),
        Some(74),
    ),
    (
        "Bedrock Parity Notes",
        "1.20.6",
        Loader::Vanilla,
        None,
        Some(83),
    ),
    (
        "Terraria-ish",
        "1.20.1",
        Loader::Forge,
        Some("Modpacks"),
        Some(97),
    ),
    (
        "NeoForge Dev Env",
        "1.21.1",
        Loader::NeoForge,
        Some("Testing"),
        Some(110),
    ),
    (
        "Pixelmon Reforged",
        "1.16.5",
        Loader::Forge,
        Some("Modpacks"),
        Some(132),
    ),
    (
        "Lithium Lab",
        "1.21.1",
        Loader::Fabric,
        Some("Testing"),
        Some(150),
    ),
    (
        "Skyfactory 4",
        "1.12.2",
        Loader::Forge,
        Some("Modpacks"),
        Some(190),
    ),
    (
        "Medieval Roleplay",
        "1.19.2",
        Loader::Forge,
        Some("Servers"),
        Some(230),
    ),
    (
        "Spawn Chunk Studies",
        "1.20.1",
        Loader::Vanilla,
        Some("Testing"),
        Some(300),
    ),
    ("Daily Driver", "26.1", Loader::Fabric, None, Some(0)),
    ("Fresh Install", "26.1", Loader::Vanilla, None, None),
    (
        "Modpack Draft A",
        "1.21.1",
        Loader::NeoForge,
        Some("Modpacks"),
        None,
    ),
    (
        "Modpack Draft B",
        "1.21.1",
        Loader::Fabric,
        Some("Modpacks"),
        None,
    ),
    (
        "Factions Mirror",
        "1.16.5",
        Loader::Vanilla,
        Some("Servers"),
        Some(400),
    ),
    ("Skin Showcase", "1.21.4", Loader::Vanilla, None, Some(8)),
    (
        "Datapack Testing",
        "1.21.4",
        Loader::Vanilla,
        Some("Testing"),
        Some(12),
    ),
];

fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

/// ~40 instances spanning every loader, four groups plus ungrouped, and one
/// running / two installing / three never-played instances.
pub fn library() -> Vec<LibraryItem> {
    TABLE
        .iter()
        .map(|&(name, version, loader, group, days)| {
            let mut item = LibraryItem::new(slug(name), name, version, loader);
            item.group = group.map(str::to_owned);
            item.last_played = days.map(|d| NOW - d * DAY - 3_600);
            // A thumbnail that never loads, to exercise the letter-tile fallback.
            if name == MISSING_ICON_NAME {
                item.icon = Some(MISSING_ICON.into());
            }
            item.state = match name {
                "Vanilla Survival" => InstanceState::Running,
                "Fresh Install" => InstanceState::Installing { progress: 0.42 },
                "Modpack Draft A" => InstanceState::Installing { progress: 0.87 },
                _ => InstanceState::Idle,
            };
            item
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn mock_library_is_diverse_and_unique() {
        let items = library();
        assert_eq!(items.len(), 40);
        let keys: HashSet<_> = items.iter().map(|i| i.key.clone()).collect();
        assert_eq!(keys.len(), items.len(), "instance keys must be unique");
        let loaders: HashSet<_> = items.iter().map(|i| i.loader).collect();
        assert_eq!(loaders.len(), Loader::ALL.len());
        assert!(items.iter().any(|i| i.group.is_none()));
        assert!(items.iter().any(|i| i.state == InstanceState::Running));
    }
}

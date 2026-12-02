//! Shared helpers for the integration tests.
#![allow(dead_code)]

use std::path::PathBuf;

use lodestone_meta::{ArgVars, VersionJson};
use lodestone_types::{Arch, Os, Platform};

pub const ERAS: [&str; 6] = ["1.7.10", "1.12.2", "1.16.5", "1.20.1", "1.21.11", "26.3"];

pub const OSX_ARM: Platform = Platform {
    os: Os::MacOs,
    arch: Arch::Aarch64,
};
pub const OSX_X64: Platform = Platform {
    os: Os::MacOs,
    arch: Arch::X86_64,
};
pub const LINUX_X64: Platform = Platform {
    os: Os::Linux,
    arch: Arch::X86_64,
};

pub const PLATFORMS: [(&str, Platform); 3] = [
    ("osx_aarch64", OSX_ARM),
    ("osx_x86_64", OSX_X64),
    ("linux_x86_64", LINUX_X64),
];

pub fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

pub fn version(id: &str) -> VersionJson {
    VersionJson::parse(&fixture_bytes(&format!("{id}.json"))).expect("fixture parses")
}

/// A fixed set of placeholder values covering every name Mojang's JSONs use.
pub fn vars() -> ArgVars {
    [
        ("auth_player_name", "Steve"),
        ("version_name", "VERSION"),
        ("game_directory", "/game"),
        ("assets_root", "/data/assets"),
        ("game_assets", "/data/assets/virtual/legacy"),
        ("assets_index_name", "INDEX"),
        ("auth_uuid", "00000000000000000000000000000000"),
        ("auth_access_token", "TOKEN"),
        ("auth_session", "token:TOKEN"),
        ("auth_xuid", "XUID"),
        ("clientid", "CLIENTID"),
        ("user_properties", "{}"),
        ("user_type", "msa"),
        ("version_type", "release"),
        ("natives_directory", "/natives"),
        ("launcher_name", "Lodestone"),
        ("launcher_version", "0.0.1"),
        ("classpath", "CLASSPATH"),
        ("library_directory", "/data/libraries"),
        ("classpath_separator", ":"),
        ("resolution_width", "854"),
        ("resolution_height", "480"),
        ("quickPlayPath", "/game/quickPlay/log.json"),
        ("quickPlaySingleplayer", "World"),
        ("quickPlayMultiplayer", "example.org:25565"),
        ("quickPlayRealms", "REALM"),
    ]
    .into_iter()
    .collect()
}

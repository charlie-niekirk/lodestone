//! Shared helpers for the integration tests.
#![allow(dead_code, clippy::unwrap_used)]

use lodestone_instance::{
    EffectiveSettings, GlobalSettings, Instance, InstanceConfig, InstanceSettings,
    effective_settings,
};
use lodestone_java::{JavaInstall, JavaSource};
use lodestone_types::{
    AccountId, AccountKind, Arch, LaunchIdentity, Loader, McVersion, PlayerProfile, Secret,
};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

pub const TOKEN: &str = "eyJsecret-access-token-0123456789";

pub fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

pub fn instance(dir: PathBuf, version: &str) -> Instance {
    Instance {
        id: "test".into(),
        dir,
        config: InstanceConfig {
            format: 1,
            name: "Test".into(),
            group: None,
            icon: None,
            game_version: McVersion::new(version),
            loader: Loader::Vanilla,
            loader_version: None,
            created: OffsetDateTime::UNIX_EPOCH,
            last_played: None,
            settings: InstanceSettings::default(),
            extra: Default::default(),
        },
    }
}

pub fn settings(jvm_args: &[&str]) -> EffectiveSettings {
    let instance = InstanceSettings {
        memory_min_mb: Some(1024),
        memory_max_mb: Some(3072),
        jvm_args: (!jvm_args.is_empty())
            .then(|| jvm_args.iter().map(|s| (*s).to_owned()).collect()),
        ..InstanceSettings::default()
    };
    effective_settings(&GlobalSettings::default(), &instance)
}

pub fn identity() -> LaunchIdentity {
    LaunchIdentity {
        kind: AccountKind::Microsoft,
        profile: PlayerProfile {
            id: AccountId::new("0123456789abcdef0123456789abcdef"),
            uuid: "01234567-89ab-cdef-0123-456789abcdef".into(),
            name: "Steve".into(),
            skin_url: None,
        },
        access_token: Secret::new(TOKEN),
        user_type: "msa".into(),
        xuid: Some("2535400000000000".into()),
        client_id: Some("client-id".into()),
    }
}

pub fn java(path: &str, arch: Arch) -> JavaInstall {
    JavaInstall {
        java: PathBuf::from(path),
        home: PathBuf::from(path),
        major: 21,
        version: "21.0.4".into(),
        arch,
        vendor: None,
        source: JavaSource::User,
    }
}

/// Create an executable script in one step (mode 0o755) and close it before returning, so no
/// writer of ours is still open when the script is spawned (Linux `ETXTBSY`).
#[cfg(unix)]
pub fn write_executable(path: &Path, contents: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o755)
        .open(path)
        .unwrap();
    f.write_all(contents.as_bytes()).unwrap();
    f.sync_all().unwrap();
}

/// A shell script standing in for `java`: answers the `-XshowSettings` probe the way a real
/// JVM does (on stderr) so `RuntimeManager::ensure_with` accepts it as a user override.
#[cfg(unix)]
pub fn fake_java(dir: &Path, arch: &str) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let java = bin.join("java");
    let script = format!(
        "#!/bin/sh\ncat >&2 <<'EOF'\nProperty settings:\n    java.home = {}\n    java.vendor = Fake\n    java.version = 21.0.4\n    os.arch = {arch}\nEOF\n",
        dir.display()
    );
    write_executable(&java, &script);
    java
}

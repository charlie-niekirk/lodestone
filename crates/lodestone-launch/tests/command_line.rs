//! Golden command lines for real version JSONs on a fixed, fake layout (no I/O, no network).
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use common::{TOKEN, fixture, identity, instance, java, settings};
use lodestone_launch::{InstallPlan, Installed, LaunchPlan, PlannedAssets, build_launch};
use lodestone_meta::{AssetIndex, VersionJson};
use lodestone_store::DataDirs;
use lodestone_types::{Arch, Os, Platform};

const MAC_ARM: Platform = Platform {
    os: Os::MacOs,
    arch: Arch::Aarch64,
};
const MAC_X64: Platform = Platform {
    os: Os::MacOs,
    arch: Arch::X86_64,
};
const LINUX: Platform = Platform {
    os: Os::Linux,
    arch: Arch::X86_64,
};
const WINDOWS: Platform = Platform {
    os: Os::Windows,
    arch: Arch::X86_64,
};

struct Built {
    plan: InstallPlan,
    launch: LaunchPlan,
}

fn build(version: &str, host: Platform, asset_index: Option<(&str, &str)>) -> Built {
    let v = VersionJson::parse(&fixture(&format!("{version}.json"))).unwrap();
    let dirs = DataDirs::at("/data");
    let inst = instance("/data/instances/test".into(), version);
    let assets = asset_index.map(|(id, json)| PlannedAssets {
        id: id.into(),
        index: AssetIndex::parse(json.as_bytes()).unwrap(),
    });
    let plan = InstallPlan::new(v, host, &dirs, &inst, assets).unwrap();
    let installed = Installed::assume(&plan, &dirs, java("/java/bin/java", plan.platform.arch));
    let launch = build_launch(
        &installed,
        &inst,
        &settings(&["-XX:+UseG1GC", "-Dexample=a b"]),
        &identity(),
    )
    .unwrap();
    Built { plan, launch }
}

/// One argument per line, classpath split per entry, token redacted.
fn golden(b: &Built) -> String {
    let mut out = format!(
        "platform: {:?}/{:?}\njava: {} {:?}\ncwd: {}\nprogram: {}\n",
        b.plan.platform.os,
        b.plan.platform.arch,
        b.plan.java.major,
        b.plan.java.component,
        b.launch.cwd.display(),
        b.launch.program.display()
    );
    out.push_str(&format!(
        "natives to extract: {:?}\n",
        b.plan
            .natives
            .iter()
            .map(|n| n.artifact.path.as_str())
            .collect::<Vec<_>>()
    ));
    let mut prev_cp = false;
    for arg in &b.launch.args {
        let arg = b.launch.redact(arg);
        if prev_cp {
            for (i, entry) in arg.split([':', ';']).enumerate() {
                out.push_str(if i == 0 { "  " } else { "  | " });
                out.push_str(entry);
                out.push('\n');
            }
        } else {
            out.push_str(&arg);
            out.push('\n');
        }
        prev_cp = arg == "-cp";
    }
    out
}

fn pos(args: &[String], needle: &str) -> usize {
    args.iter()
        .position(|a| a == needle)
        .unwrap_or_else(|| panic!("{needle} not in {args:?}"))
}

fn value_after<'a>(args: &'a [String], flag: &str) -> &'a str {
    &args[pos(args, flag) + 1]
}

fn common_checks(b: &Built) {
    let args = &b.launch.args;
    // Token appears exactly once, as the value of --accessToken, and never in the display.
    assert_eq!(value_after(args, "--accessToken"), TOKEN);
    assert_eq!(args.iter().filter(|a| a.contains(TOKEN)).count(), 1);
    let shown = b.launch.redacted();
    assert!(!shown.contains(TOKEN));
    assert!(shown.contains("--accessToken <redacted>"), "{shown}");
    assert!(!format!("{:?}", b.launch).contains(TOKEN));
    // Ordering: memory, version JVM args, user JVM args, log config, main class, game args.
    let main = pos(args, "net.minecraft.client.main.Main");
    let xmx = pos(args, "-Xmx3072M");
    let cp = pos(args, "-cp");
    let user = pos(args, "-XX:+UseG1GC");
    let log = args
        .iter()
        .position(|a| a.starts_with("-Dlog4j.configurationFile=/data/assets/log_configs/"))
        .unwrap();
    assert!(
        xmx < cp && cp < user && user < log && log < main,
        "{args:?}"
    );
    assert_eq!(
        pos(args, "-Dexample=a b"),
        user + 1,
        "user args are not split"
    );
    assert!(pos(args, "--username") > main);
    // Client jar last on the classpath.
    let classpath = &args[cp + 1];
    let sep = if b.plan.platform.os == Os::Windows {
        ';'
    } else {
        ':'
    };
    let last = classpath.rsplit(sep).next().unwrap();
    assert!(
        last.starts_with("/data/versions/") && last.ends_with(".jar"),
        "{last}"
    );
    assert_eq!(
        b.launch.cwd.to_str(),
        Some("/data/instances/test/.minecraft")
    );
    assert_eq!(
        value_after(args, "--gameDir"),
        "/data/instances/test/.minecraft"
    );
    // Every placeholder was filled.
    assert!(!args.iter().any(|a| a.contains("${")), "{args:?}");
}

#[test]
fn modern_1_21_1_on_apple_silicon_runs_native_with_first_thread_flag() {
    let b = build("1.21.1", MAC_ARM, None);
    common_checks(&b);
    assert_eq!(b.plan.platform, MAC_ARM);
    assert!(
        b.plan.natives.is_empty(),
        "LWJGL 3.3 natives are classpath jars"
    );
    let args = &b.launch.args;
    assert!(args.contains(&"-XstartOnFirstThread".to_owned()));
    let cp = value_after(args, "-cp");
    assert!(cp.contains("natives-macos-arm64"), "{cp}");
    assert_eq!(value_after(args, "--width"), "854");
    assert_eq!(value_after(args, "--xuid"), "2535400000000000");
    assert_eq!(value_after(args, "--clientId"), "client-id");
    insta::assert_snapshot!("1.21.1_osx_aarch64", golden(&b));
}

#[test]
fn modern_1_21_1_on_linux_and_windows() {
    let linux = build("1.21.1", LINUX, None);
    common_checks(&linux);
    assert!(
        !linux
            .launch
            .args
            .contains(&"-XstartOnFirstThread".to_owned())
    );
    insta::assert_snapshot!("1.21.1_linux_x86_64", golden(&linux));

    let win = build("1.21.1", WINDOWS, None);
    common_checks(&win);
    let cp = value_after(&win.launch.args, "-cp");
    assert!(cp.contains(';') && !cp.contains(":/"), "{cp}");
    assert!(
        win.launch
            .args
            .iter()
            .any(|a| a.starts_with("-XX:HeapDumpPath=MojangTricks"))
    );
}

#[test]
fn lwjgl3_1_16_5_on_apple_silicon_runs_as_x86_64() {
    let b = build("1.16.5", MAC_ARM, None);
    common_checks(&b);
    assert_eq!(b.plan.platform, MAC_X64, "no arm64 natives → Rosetta");
    assert_eq!(b.plan.java.major, 8);
    // LWJGL 3 on macOS needs the flag, and it comes from the version JSON.
    assert!(b.launch.args.contains(&"-XstartOnFirstThread".to_owned()));
    let natives: Vec<_> = b
        .plan
        .natives
        .iter()
        .map(|n| n.artifact.name.as_str())
        .collect();
    assert!(
        natives
            .iter()
            .all(|n| n.ends_with(":natives-macos") || n.ends_with(":natives-osx")),
        "{natives:?}"
    );
    assert!(!natives.is_empty());
    assert!(
        b.plan
            .natives
            .iter()
            .filter(|n| n.artifact.name.starts_with("ca.weblite"))
            .all(|n| n.extract_exclude == vec!["META-INF/".to_owned()])
    );
    // Same result as a real Intel Mac.
    let intel = build("1.16.5", MAC_X64, None);
    assert_eq!(intel.launch.args, b.launch.args);
    insta::assert_snapshot!("1.16.5_osx_aarch64", golden(&b));
}

#[test]
fn legacy_1_7_10_on_apple_silicon() {
    let b = build("1.7.10", MAC_ARM, None);
    common_checks(&b);
    assert_eq!(b.plan.platform, MAC_X64);
    let args = &b.launch.args;
    // LWJGL 2 drives AWT: the flag would hang it.
    assert!(
        !args.iter().any(|a| a.contains("StartOnFirstThread")),
        "{args:?}"
    );
    assert!(args.contains(&"-Djava.library.path=/data/instances/test/natives".to_owned()));
    assert_eq!(value_after(args, "--assetsDir"), "/data/assets");
    assert_eq!(value_after(args, "--assetIndex"), "1.7.10");
    assert_eq!(value_after(args, "--userProperties"), "{}");
    assert_eq!(
        value_after(args, "--uuid"),
        "01234567-89ab-cdef-0123-456789abcdef"
    );
    // Legacy templates have no resolution: appended like the official launcher.
    assert_eq!(value_after(args, "--width"), "854");
    assert_eq!(value_after(args, "--height"), "480");
    let natives: Vec<_> = b
        .plan
        .natives
        .iter()
        .map(|n| n.artifact.name.as_str())
        .collect();
    assert!(
        natives.iter().any(|n| n.contains("lwjgl-platform")),
        "{natives:?}"
    );
    assert!(natives.iter().all(|n| !n.contains("arm64")), "{natives:?}");
    assert!(
        b.plan
            .natives
            .iter()
            .all(|n| n.extract_exclude == vec!["META-INF/".to_owned()])
    );
    // LWJGL 2.9.1 crashes at window creation on current macOS: Mojang's 2.9.2 nightly is used.
    assert_eq!(
        b.plan.substituted,
        [
            "org.lwjgl.lwjgl:lwjgl:2.9.1",
            "org.lwjgl.lwjgl:lwjgl_util:2.9.1",
            "org.lwjgl.lwjgl:lwjgl-platform:2.9.1"
        ]
    );
    let cp = value_after(args, "-cp");
    assert!(cp.contains("lwjgl-2.9.2-nightly-20140822.jar") && !cp.contains("lwjgl-2.9.1.jar"));
    assert!(
        natives.contains(&"org.lwjgl.lwjgl:lwjgl-platform:2.9.2-nightly-20140822:natives-osx"),
        "{natives:?}"
    );
    // Elsewhere the JSON's own LWJGL is used.
    let linux = build("1.7.10", LINUX, None);
    common_checks(&linux);
    assert!(linux.plan.substituted.is_empty());
    assert!(value_after(&linux.launch.args, "-cp").contains("lwjgl-2.9.1.jar"));
    insta::assert_snapshot!("1.7.10_osx_aarch64", golden(&b));
}

#[test]
fn legacy_virtual_and_resources_asset_layouts() {
    let legacy = r#"{"virtual": true, "objects": {"a.txt": {"hash": "0d000710b71ca9aafabd8f587768431d0b560b32", "size": 546}}}"#;
    let b = build("1.7.10", LINUX, Some(("legacy", legacy)));
    let dirs = DataDirs::at("/data");
    let installed = Installed::assume(&b.plan, &dirs, java("/j", Arch::X86_64));
    assert_eq!(
        installed.game_assets.to_str(),
        Some("/data/assets/virtual/legacy")
    );
    assert_eq!(installed.assets_index_name, "legacy");
    assert_eq!(b.plan.assets.len(), 1);
    assert_eq!(
        b.plan.assets[0].dest.to_str(),
        Some("/data/assets/objects/0d/0d000710b71ca9aafabd8f587768431d0b560b32")
    );

    let pre16 = r#"{"map_to_resources": true, "objects": {"a.txt": {"hash": "0d000710b71ca9aafabd8f587768431d0b560b32", "size": 546}}}"#;
    let b = build("1.7.10", LINUX, Some(("pre-1.6", pre16)));
    let installed = Installed::assume(&b.plan, &dirs, java("/j", Arch::X86_64));
    assert_eq!(
        installed.game_assets.to_str(),
        Some("/data/instances/test/.minecraft/resources")
    );

    let bad = r#"{"objects": {"a": {"hash": "../../../etc/passwd", "size": 1}}}"#;
    let v = VersionJson::parse(&fixture("1.7.10.json")).unwrap();
    let inst = instance("/data/instances/test".into(), "1.7.10");
    let planned = PlannedAssets {
        id: "x".into(),
        index: AssetIndex::parse(bad.as_bytes()).unwrap(),
    };
    assert!(InstallPlan::new(v, LINUX, &dirs, &inst, Some(planned)).is_err());
}

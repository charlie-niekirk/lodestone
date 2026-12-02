//! `inheritsFrom` merging with a Fabric profile.

mod common;

use common::*;
use lodestone_meta::{RuleContext, VersionJson, build_arguments, resolve_libraries};
use serde::Serialize;

/// A struct, not `json!`: map key order would depend on serde_json features enabled elsewhere
/// in the workspace.
#[derive(Serialize)]
struct MergedGolden {
    main_class: Option<String>,
    classpath: Vec<(String, Option<String>)>,
    jvm: Vec<String>,
    game: Vec<String>,
}

fn fabric() -> VersionJson {
    VersionJson::parse(&fixture_bytes("fabric-loader-0.20.1-1.21.1.json")).expect("parses")
}

#[test]
fn fabric_profile_parses() {
    let f = fabric();
    assert_eq!(f.inherits_from.as_ref().map(|v| v.as_str()), Some("1.21.1"));
    assert!(f.release_time.is_some(), "`+0000` timestamps are accepted");
    assert_eq!(f.java_version, None);
    // Real profiles carry hashes on most libraries but not on intermediary/loader.
    let asm = &f.libraries[0];
    assert!(
        asm.sha1.is_some() && asm.sha256.is_some() && asm.sha512.is_some() && asm.size.is_some()
    );
    let loader = f.libraries.last().expect("libraries");
    assert!(loader.name.starts_with("net.fabricmc:fabric-loader:"));
    assert_eq!(loader.sha1, None);
    let a = asm.classpath_artifact().expect("artifact");
    assert_eq!(a.sha1, asm.sha1);
    assert_eq!(a.sha512, asm.sha512);
}

#[test]
fn merged_fabric_1_21_1() {
    let merged = fabric().merge_inherits(version("1.21.1"));
    assert_eq!(merged.id.as_str(), "fabric-loader-0.20.1-1.21.1");
    assert_eq!(merged.inherits_from, None);
    assert_eq!(merged.client_jar_id(), "1.21.1");
    assert_eq!(merged.java_requirement().major, 21);
    assert_eq!(merged.assets.as_deref(), Some("17"));
    assert!(merged.client_download().is_some());
    assert!(merged.logging.contains_key("client"));

    let ctx = RuleContext::new(LINUX_X64);
    let libs = resolve_libraries(&merged, &ctx);
    let args = build_arguments(&merged, &ctx, &vars());
    let classpath: Vec<(String, Option<String>)> = libs
        .classpath
        .into_iter()
        .map(|a| (a.path, a.url))
        .collect();
    insta::assert_json_snapshot!(
        "fabric_1.21.1__linux_x86_64",
        MergedGolden {
            main_class: merged.main_class.clone(),
            classpath,
            jvm: args.jvm,
            game: args.game,
        }
    );
}

#[test]
fn merged_fabric_over_legacy_parent_keeps_minecraft_arguments() {
    // Mixed styles: a 1.12.2-era parent with `minecraftArguments` and a Fabric child with
    // `arguments.jvm`. Both must survive.
    let mut child = fabric();
    child.id = "fabric-loader-0.20.1-1.12.2".into();
    child.inherits_from = Some("1.12.2".into());
    let merged = child.merge_inherits(version("1.12.2"));
    assert!(merged.is_legacy_arguments());

    let args = build_arguments(&merged, &RuleContext::new(LINUX_X64), &vars());
    let cp = args
        .jvm
        .iter()
        .position(|a| a == "-cp")
        .expect("legacy -cp");
    assert_eq!(args.jvm[cp + 1], "CLASSPATH");
    assert_eq!(
        args.jvm.last().map(String::as_str),
        Some("-DFabricMcEmu= net.minecraft.client.main.Main ")
    );
    assert_eq!(&args.game[..2], ["--username", "Steve"]);
    assert_eq!(merged.java_requirement().major, 8);
}

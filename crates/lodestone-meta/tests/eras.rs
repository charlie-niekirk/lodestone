//! Golden tests across Minecraft eras and platforms.

mod common;

use common::*;
use lodestone_meta::{
    Features, JavaRequirement, RuleContext, build_arguments, default_user_jvm_arguments, feature,
    needs_rosetta, resolve_libraries,
};
use lodestone_types::Platform;
use serde::Serialize;

#[derive(Serialize)]
struct Golden {
    java: JavaRequirement,
    needs_rosetta: bool,
    main_class: Option<String>,
    client_jar: String,
    classpath: Vec<String>,
    natives: Vec<GoldenNative>,
    jvm: Vec<String>,
    game: Vec<String>,
    default_user_jvm: Vec<String>,
}

#[derive(Serialize)]
struct GoldenNative {
    path: String,
    exclude: Vec<String>,
}

fn golden(id: &str, platform: Platform, ctx: &RuleContext) -> Golden {
    let v = version(id);
    let libs = resolve_libraries(&v, ctx);
    let args = build_arguments(&v, ctx, &vars());
    Golden {
        java: v.java_requirement(),
        needs_rosetta: needs_rosetta(&v, platform),
        main_class: v.main_class.clone(),
        client_jar: v.client_jar_id().to_owned(),
        classpath: libs.classpath.into_iter().map(|a| a.path).collect(),
        natives: libs
            .natives
            .into_iter()
            .map(|n| GoldenNative {
                path: n.artifact.path,
                exclude: n.extract_exclude,
            })
            .collect(),
        jvm: args.jvm,
        game: args.game,
        default_user_jvm: default_user_jvm_arguments(&v, ctx, &vars()),
    }
}

#[test]
fn golden_eras_and_platforms() {
    for id in ERAS {
        for (name, platform) in PLATFORMS {
            let ctx = RuleContext::new(platform);
            insta::assert_json_snapshot!(format!("{id}__{name}"), golden(id, platform, &ctx));
        }
    }
}

#[test]
fn golden_features_enabled() {
    let features = Features::new()
        .with(feature::HAS_CUSTOM_RESOLUTION, true)
        .with(feature::HAS_QUICK_PLAYS_SUPPORT, true)
        .with(feature::IS_QUICK_PLAY_MULTIPLAYER, true);
    let ctx = RuleContext::new(LINUX_X64).with_features(features);
    let g = golden("1.20.1", LINUX_X64, &ctx);
    insta::assert_json_snapshot!("1.20.1__linux_x86_64__features", g.game);
}

#[test]
fn rosetta_by_era() {
    for id in ["1.7.10", "1.12.2", "1.16.5"] {
        assert!(needs_rosetta(&version(id), OSX_ARM), "{id} needs Rosetta");
    }
    for id in ["1.20.1", "1.21.11", "26.3"] {
        assert!(!needs_rosetta(&version(id), OSX_ARM), "{id} runs natively");
    }
    for id in ERAS {
        assert!(!needs_rosetta(&version(id), OSX_X64));
        assert!(!needs_rosetta(&version(id), LINUX_X64));
    }
}

#[test]
fn java_requirements_by_era() {
    let req = |id: &str| {
        let r = version(id).java_requirement();
        (r.major, r.component.unwrap_or_default())
    };
    assert_eq!(req("1.7.10"), (8, "jre-legacy".into()));
    assert_eq!(req("1.16.5"), (8, "jre-legacy".into()));
    assert_eq!(req("1.20.1"), (17, "java-runtime-gamma".into()));
    assert_eq!(req("1.21.11"), (21, "java-runtime-delta".into()));
    assert_eq!(req("26.3"), (25, "java-runtime-epsilon".into()));
}

#[test]
fn mojang_libraries_all_have_downloads() {
    for id in ERAS {
        for (_, platform) in PLATFORMS {
            let libs = resolve_libraries(&version(id), &RuleContext::new(platform));
            assert!(!libs.classpath.is_empty());
            for a in libs
                .classpath
                .iter()
                .chain(libs.natives.iter().map(|n| &n.artifact))
            {
                assert!(
                    a.url.as_deref().is_some_and(|u| u.starts_with("https://")),
                    "{id}: {a:?}"
                );
                assert!(a.sha1.is_some() && a.size.is_some(), "{id}: {a:?}");
            }
        }
    }
}

#[test]
fn legacy_natives_only_where_expected() {
    // LWJGL 2 / early LWJGL 3 extract natives; 1.19+ ships them as classpath jars.
    for id in ["1.7.10", "1.12.2", "1.16.5"] {
        for (_, platform) in PLATFORMS {
            let libs = resolve_libraries(&version(id), &RuleContext::new(platform));
            assert!(!libs.natives.is_empty(), "{id} has natives to extract");
        }
    }
    for id in ["1.20.1", "1.21.11", "26.3"] {
        let libs = resolve_libraries(&version(id), &RuleContext::new(OSX_ARM));
        assert!(libs.natives.is_empty());
        assert!(
            libs.classpath
                .iter()
                .any(|a| a.path.ends_with("natives-macos-arm64.jar"))
        );
    }
}

#[test]
fn osx_gets_its_own_lwjgl_in_1_12_2() {
    // 1.12.2 disallows LWJGL 2.9.4 on osx and allows 2.9.2 there instead.
    let v = version("1.12.2");
    let osx = resolve_libraries(&v, &RuleContext::new(OSX_X64));
    let linux = resolve_libraries(&v, &RuleContext::new(LINUX_X64));
    let has = |libs: &lodestone_meta::ResolvedLibraries, s: &str| {
        libs.classpath.iter().any(|a| a.path.contains(s))
    };
    assert!(has(&osx, "2.9.2-nightly") && !has(&osx, "2.9.4-nightly"));
    assert!(has(&linux, "2.9.4-nightly") && !has(&linux, "2.9.2-nightly"));
}

#[test]
fn duplicate_entries_keep_both_roles_1_16_5() {
    // 1.16.5 lists `org.lwjgl:lwjgl:3.2.2` twice: once plain, once with natives.
    let libs = resolve_libraries(&version("1.16.5"), &RuleContext::new(LINUX_X64));
    let jar = "org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2.jar";
    assert_eq!(libs.classpath.iter().filter(|a| a.path == jar).count(), 1);
    assert!(
        libs.natives
            .iter()
            .any(|n| n.artifact.path == "org/lwjgl/lwjgl/3.2.2/lwjgl-3.2.2-natives-linux.jar")
    );
}

#[test]
fn unknown_placeholders_stay_verbatim() {
    let v = version("1.20.1");
    let args = build_arguments(
        &v,
        &RuleContext::new(LINUX_X64),
        &lodestone_meta::ArgVars::new(),
    );
    assert!(args.game.contains(&"${auth_player_name}".to_owned()));
    assert!(args.jvm.contains(&"${classpath}".to_owned()));
}

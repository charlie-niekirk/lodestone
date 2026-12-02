//! Narrow, launcher-side library substitutions for known upstream crashes.
//!
//! Keyed on exact Maven coordinates (never on Minecraft version ids) and applied only on the
//! platform that needs them. Each replacement is a library Mojang itself publishes on
//! `libraries.minecraft.net` and ships in its own later version JSONs, with Mojang's sha1s.

use lodestone_meta::{Library, VersionJson};
use lodestone_types::{Os, Platform};

/// LWJGL 2.9.1 (pinned by 1.7.x version JSONs on every OS) intermittently crashes on current
/// macOS inside `Display.create` (`MacOSXContextImplementation.setView` → `objc_release` while
/// popping an autorelease pool), killing the game before its window appears. Mojang's own later
/// JSONs (1.8.2 → 1.12.2) use `2.9.2-nightly-20140822` on macOS; we substitute that build.
const LWJGL_2_9_2_NIGHTLY: &str = r#"[
  {"name": "org.lwjgl.lwjgl:lwjgl:2.9.2-nightly-20140822",
   "downloads": {"artifact": {
     "path": "org/lwjgl/lwjgl/lwjgl/2.9.2-nightly-20140822/lwjgl-2.9.2-nightly-20140822.jar",
     "sha1": "7707204c9ffa5d91662de95f0a224e2f721b22af", "size": 1045632,
     "url": "https://libraries.minecraft.net/org/lwjgl/lwjgl/lwjgl/2.9.2-nightly-20140822/lwjgl-2.9.2-nightly-20140822.jar"}}},
  {"name": "org.lwjgl.lwjgl:lwjgl_util:2.9.2-nightly-20140822",
   "downloads": {"artifact": {
     "path": "org/lwjgl/lwjgl/lwjgl_util/2.9.2-nightly-20140822/lwjgl_util-2.9.2-nightly-20140822.jar",
     "sha1": "f0e612c840a7639c1f77f68d72a28dae2f0c8490", "size": 173887,
     "url": "https://libraries.minecraft.net/org/lwjgl/lwjgl/lwjgl_util/2.9.2-nightly-20140822/lwjgl_util-2.9.2-nightly-20140822.jar"}}},
  {"name": "org.lwjgl.lwjgl:lwjgl-platform:2.9.2-nightly-20140822",
   "natives": {"osx": "natives-osx"},
   "extract": {"exclude": ["META-INF/"]},
   "downloads": {"classifiers": {"natives-osx": {
     "path": "org/lwjgl/lwjgl/lwjgl-platform/2.9.2-nightly-20140822/lwjgl-platform-2.9.2-nightly-20140822-natives-osx.jar",
     "sha1": "79f5ce2fea02e77fe47a3c745219167a542121d7", "size": 468116,
     "url": "https://libraries.minecraft.net/org/lwjgl/lwjgl/lwjgl-platform/2.9.2-nightly-20140822/lwjgl-platform-2.9.2-nightly-20140822-natives-osx.jar"}}}}
]"#;

/// The coordinates replaced on macOS, in the same order as [`LWJGL_2_9_2_NIGHTLY`].
const LWJGL_2_9_1: [&str; 3] = [
    "org.lwjgl.lwjgl:lwjgl:2.9.1",
    "org.lwjgl.lwjgl:lwjgl_util:2.9.1",
    "org.lwjgl.lwjgl:lwjgl-platform:2.9.1",
];

/// Applies the substitutions for `platform` (the platform the game runs as). The replaced
/// library keeps its original `rules`, so whether it applies is unchanged. Returns the
/// coordinates that were replaced.
pub fn apply(version: &mut VersionJson, platform: Platform) -> Vec<String> {
    let mut replaced = Vec::new();
    if platform.os != Os::MacOs {
        return replaced;
    }
    let Ok(replacements) = serde_json::from_str::<Vec<Library>>(LWJGL_2_9_2_NIGHTLY) else {
        tracing::error!("built-in LWJGL replacement does not parse; skipping");
        return replaced;
    };
    for lib in &mut version.libraries {
        if let Some(i) = LWJGL_2_9_1.iter().position(|c| *c == lib.name)
            && let Some(new) = replacements.get(i)
        {
            replaced.push(lib.name.clone());
            let rules = std::mem::take(&mut lib.rules);
            *lib = Library {
                rules,
                ..new.clone()
            };
        }
    }
    if !replaced.is_empty() {
        tracing::info!(
            version = %version.id,
            ?replaced,
            "using LWJGL 2.9.2-nightly-20140822 on macOS (2.9.1 crashes at window creation)"
        );
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestone_meta::{RuleContext, resolve_libraries};
    use lodestone_types::Arch;

    fn v() -> VersionJson {
        VersionJson::parse(
            br#"{"id": "x", "libraries": [
            {"name": "org.lwjgl.lwjgl:lwjgl:2.9.1", "rules": [{"action": "allow"}]},
            {"name": "org.lwjgl.lwjgl:lwjgl_util:2.9.1"},
            {"name": "org.lwjgl.lwjgl:lwjgl-platform:2.9.1",
             "natives": {"linux": "natives-linux", "osx": "natives-osx", "windows": "natives-windows"},
             "extract": {"exclude": ["META-INF/"]}},
            {"name": "org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209"},
            {"name": "com.example:other:2.9.1"}
        ]}"#,
        )
        .unwrap()
    }

    #[test]
    fn replaces_exact_lwjgl_2_9_1_on_macos_only() {
        let mac = Platform {
            os: Os::MacOs,
            arch: Arch::X86_64,
        };
        let mut version = v();
        let replaced = apply(&mut version, mac);
        assert_eq!(replaced, LWJGL_2_9_1);
        let names: Vec<_> = version.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "org.lwjgl.lwjgl:lwjgl:2.9.2-nightly-20140822",
                "org.lwjgl.lwjgl:lwjgl_util:2.9.2-nightly-20140822",
                "org.lwjgl.lwjgl:lwjgl-platform:2.9.2-nightly-20140822",
                "org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209",
                "com.example:other:2.9.1",
            ]
        );
        assert_eq!(version.libraries[0].rules.len(), 1, "original rules kept");
        let libs = resolve_libraries(&version, &RuleContext::new(mac));
        assert_eq!(libs.natives.len(), 1);
        let n = &libs.natives[0];
        assert_eq!(
            n.artifact.sha1.as_deref(),
            Some("79f5ce2fea02e77fe47a3c745219167a542121d7")
        );
        assert_eq!(n.extract_exclude, ["META-INF/"]);

        for os in [Os::Linux, Os::Windows] {
            let mut version = v();
            assert!(
                apply(
                    &mut version,
                    Platform {
                        os,
                        arch: Arch::X86_64
                    }
                )
                .is_empty()
            );
            assert_eq!(version, v());
        }
    }
}

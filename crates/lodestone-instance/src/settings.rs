//! Global launch settings, per-instance overrides and their merge.

use crate::config::{InstanceSettings, Resolution};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// File name under the data dir.
pub const SETTINGS_FILE: &str = "settings.toml";

pub(crate) fn default_format() -> u32 {
    crate::config::CURRENT_FORMAT
}

/// Launcher-wide defaults (`<data>/settings.toml`). Every field has a concrete default
/// so a missing or partial file is fine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalSettings {
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    /// `None` = pick a managed runtime from the version JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub java_path: Option<PathBuf>,
    pub jvm_args: Vec<String>,
    pub resolution: Resolution,
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrapper_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_launch_hook: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_exit_hook: Option<String>,
    /// Keys this version does not know; kept on rewrite.
    #[serde(flatten)]
    pub extra: toml::Table,
}

impl Default for GlobalSettings {
    fn default() -> Self {
        Self {
            memory_min_mb: 512,
            memory_max_mb: 4096,
            java_path: None,
            jvm_args: Vec::new(),
            resolution: Resolution::default(),
            env: BTreeMap::new(),
            wrapper_command: None,
            pre_launch_hook: None,
            post_exit_hook: None,
            extra: toml::Table::new(),
        }
    }
}

/// Concrete values after merging global settings with an instance's overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSettings {
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    pub java_path: Option<PathBuf>,
    pub jvm_args: Vec<String>,
    pub resolution: Resolution,
    pub env: BTreeMap<String, String>,
    pub wrapper_command: Option<String>,
    pub pre_launch_hook: Option<String>,
    pub post_exit_hook: Option<String>,
}

/// Merge `instance` over `global`.
///
/// * Scalars, `java_path`, `jvm_args` and `resolution`: the instance value replaces the global one
///   (`jvm_args` is replaced as a whole, not appended).
/// * `env`: merged per key, the instance wins.
/// * `wrapper_command` / hooks: an instance value replaces the global one; an empty or
///   whitespace-only instance value *clears* it (to opt out of a global wrapper).
/// * Memory: an explicit instance value always wins over the global one, and the other bound
///   is adjusted so that `memory_min_mb <= memory_max_mb`. Only the instance's max set: the
///   minimum is lowered to it if needed. Only its min set: the maximum is raised to it if
///   needed. Both set but inverted: the maximum (the ceiling) wins and the minimum is
///   lowered to it.
pub fn effective_settings(
    global: &GlobalSettings,
    instance: &InstanceSettings,
) -> EffectiveSettings {
    let (memory_min_mb, memory_max_mb) = match (instance.memory_min_mb, instance.memory_max_mb) {
        (Some(min), Some(max)) => (min.min(max), max),
        (Some(min), None) => (min, global.memory_max_mb.max(min)),
        (None, Some(max)) => (global.memory_min_mb.min(max), max),
        (None, None) => (
            global.memory_min_mb.min(global.memory_max_mb),
            global.memory_max_mb,
        ),
    };

    let mut env = global.env.clone();
    if let Some(over) = &instance.env {
        env.extend(over.iter().map(|(k, v)| (k.clone(), v.clone())));
    }

    EffectiveSettings {
        memory_min_mb,
        memory_max_mb,
        java_path: instance
            .java_path
            .clone()
            .or_else(|| global.java_path.clone()),
        jvm_args: instance
            .jvm_args
            .clone()
            .unwrap_or_else(|| global.jvm_args.clone()),
        resolution: instance.resolution.unwrap_or(global.resolution),
        env,
        wrapper_command: merge_command(&global.wrapper_command, &instance.wrapper_command),
        pre_launch_hook: merge_command(&global.pre_launch_hook, &instance.pre_launch_hook),
        post_exit_hook: merge_command(&global.post_exit_hook, &instance.post_exit_hook),
    }
}

fn merge_command(global: &Option<String>, instance: &Option<String>) -> Option<String> {
    let chosen = match instance {
        Some(v) => Some(v),
        None => global.as_ref(),
    };
    chosen.filter(|s| !s.trim().is_empty()).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn global() -> GlobalSettings {
        GlobalSettings {
            jvm_args: vec!["-Xss1M".into()],
            env: BTreeMap::from([("A".into(), "global".into()), ("B".into(), "global".into())]),
            wrapper_command: Some("gamemoderun".into()),
            pre_launch_hook: Some("echo pre".into()),
            ..GlobalSettings::default()
        }
    }

    #[test]
    fn defaults_apply_without_overrides() {
        let e = effective_settings(&GlobalSettings::default(), &InstanceSettings::default());
        assert_eq!(e.memory_min_mb, 512);
        assert_eq!(e.memory_max_mb, 4096);
        assert_eq!(e.resolution, Resolution::default());
        assert_eq!((e.resolution.width, e.resolution.height), (854, 480));
        assert!(e.jvm_args.is_empty() && e.env.is_empty());
        assert_eq!(e.java_path, None);
        assert_eq!(e.wrapper_command, None);
    }

    #[test]
    fn instance_overrides_global() {
        let inst = InstanceSettings {
            memory_max_mb: Some(8192),
            java_path: Some("/opt/java/bin/java".into()),
            jvm_args: Some(vec!["-XX:+UseZGC".into()]),
            resolution: Some(Resolution {
                width: 1920,
                height: 1080,
                fullscreen: true,
            }),
            wrapper_command: Some("mangohud --dlsym".into()),
            ..InstanceSettings::default()
        };
        let e = effective_settings(&global(), &inst);
        assert_eq!(e.memory_min_mb, 512, "unset override falls through");
        assert_eq!(e.memory_max_mb, 8192);
        assert_eq!(e.java_path, Some("/opt/java/bin/java".into()));
        assert_eq!(e.jvm_args, vec!["-XX:+UseZGC".to_string()]);
        assert!(e.resolution.fullscreen);
        assert_eq!(e.wrapper_command.as_deref(), Some("mangohud --dlsym"));
        assert_eq!(e.pre_launch_hook.as_deref(), Some("echo pre"));
    }

    #[test]
    fn env_merges_per_key_and_instance_wins() {
        let inst = InstanceSettings {
            env: Some(BTreeMap::from([
                ("B".into(), "instance".into()),
                ("C".into(), "instance".into()),
            ])),
            ..InstanceSettings::default()
        };
        let e = effective_settings(&global(), &inst);
        assert_eq!(e.env["A"], "global");
        assert_eq!(e.env["B"], "instance");
        assert_eq!(e.env["C"], "instance");
    }

    #[test]
    fn empty_instance_command_clears_global() {
        let inst = InstanceSettings {
            wrapper_command: Some("  ".into()),
            pre_launch_hook: Some(String::new()),
            ..InstanceSettings::default()
        };
        let e = effective_settings(&global(), &inst);
        assert_eq!(e.wrapper_command, None);
        assert_eq!(e.pre_launch_hook, None);
    }

    #[test]
    fn explicit_instance_memory_wins_and_the_other_bound_adapts() {
        let g = GlobalSettings::default(); // 512 / 4096
        let mem = |min, max| {
            let e = effective_settings(
                &g,
                &InstanceSettings {
                    memory_min_mb: min,
                    memory_max_mb: max,
                    ..InstanceSettings::default()
                },
            );
            (e.memory_min_mb, e.memory_max_mb)
        };
        assert_eq!(mem(Some(6000), None), (6000, 6000), "min raises max");
        assert_eq!(
            mem(None, Some(256)),
            (256, 256),
            "max lowers min, not vice versa"
        );
        assert_eq!(mem(None, Some(2048)), (512, 2048));
        assert_eq!(mem(Some(1024), Some(2048)), (1024, 2048));
        assert_eq!(
            mem(Some(3000), Some(2000)),
            (2000, 2000),
            "inverted: ceiling wins"
        );
        assert_eq!(mem(None, None), (512, 4096));
    }

    #[test]
    fn inconsistent_global_memory_is_normalised() {
        let g = GlobalSettings {
            memory_min_mb: 8000,
            memory_max_mb: 4096,
            ..GlobalSettings::default()
        };
        let e = effective_settings(&g, &InstanceSettings::default());
        assert_eq!((e.memory_min_mb, e.memory_max_mb), (4096, 4096));
    }

    #[test]
    fn global_roundtrip_and_partial_file() {
        let g: GlobalSettings =
            toml::from_str("memory_max_mb = 2048\nfuture_key = true\n").unwrap();
        assert_eq!(g.memory_max_mb, 2048);
        assert_eq!(g.memory_min_mb, 512);
        let text = toml::to_string_pretty(&g).unwrap();
        assert!(text.contains("future_key = true"), "{text}");
        assert_eq!(toml::from_str::<GlobalSettings>(&text).unwrap(), g);
    }
}

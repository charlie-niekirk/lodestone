//! Launch arguments: modern `arguments { game, jvm }` with rules, legacy `minecraftArguments`,
//! and `${placeholder}` substitution.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::rules::{OsRule, Rule, RuleAction, RuleContext, rules_allow};
use crate::version::VersionJson;

/// The modern `arguments` object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArgumentsSection {
    #[serde(default)]
    pub game: Vec<Argument>,
    #[serde(default)]
    pub jvm: Vec<Argument>,
    /// 26.x+: the launcher's *default* user JVM options (heap size, GC). Not part of
    /// [`build_arguments`]; see [`default_user_jvm_arguments`].
    #[serde(
        default,
        rename = "default-user-jvm",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub default_user_jvm: Vec<Argument>,
}

/// One element of `arguments.game` / `arguments.jvm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Argument {
    Plain(String),
    Conditional {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rules: Vec<Rule>,
        value: ArgValue,
    },
    /// A shape this launcher does not understand. Kept so the JSON still parses; never emitted.
    Unknown(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgValue {
    One(String),
    Many(Vec<String>),
}

/// Placeholder values: `auth_player_name` → `Steve`, `classpath` → `...`, etc.
///
/// May hold the access token, so `Debug` prints keys only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ArgVars(pub BTreeMap<String, String>);

/// Final JVM and game arguments, placeholders substituted. Contains the access token: never
/// log it as a whole.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arguments {
    pub jvm: Vec<String>,
    pub game: Vec<String>,
}

impl ArgVars {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.0.insert(key.into(), value.into());
    }

    #[must_use]
    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.set(key, value);
        self
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    /// Replaces every `${name}` in `template`. Unknown names stay verbatim and are reported
    /// with `tracing::warn!` (the name only, never a value).
    pub fn substitute(&self, template: &str) -> String {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            match after.find('}') {
                Some(end) => {
                    let key = &after[..end];
                    match self.0.get(key) {
                        Some(value) => out.push_str(value),
                        None => {
                            tracing::warn!(
                                placeholder = key,
                                "unknown launch argument placeholder left as is"
                            );
                            out.push_str(&rest[start..start + 2 + end + 1]);
                        }
                    }
                    rest = &after[end + 1..];
                }
                None => {
                    out.push_str(&rest[start..]);
                    rest = "";
                }
            }
        }
        out.push_str(rest);
        out
    }
}

impl fmt::Debug for ArgVars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for ArgVars {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self(
            iter.into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        )
    }
}

/// Appends the templates of every argument whose rules allow it in `ctx`.
fn evaluate(args: &[Argument], ctx: &RuleContext, out: &mut Vec<String>) {
    for arg in args {
        match arg {
            Argument::Plain(s) => out.push(s.clone()),
            Argument::Conditional { rules, value } => {
                if rules_allow(rules, ctx) {
                    match value {
                        ArgValue::One(s) => out.push(s.clone()),
                        ArgValue::Many(v) => out.extend(v.iter().cloned()),
                    }
                }
            }
            Argument::Unknown(_) => {
                tracing::warn!("skipping argument with an unrecognised shape");
            }
        }
    }
}

/// The JVM arguments the official launcher adds for versions that only have
/// `minecraftArguments` (pre-1.13).
///
/// Deliberately **no** `-XstartOnFirstThread`: these versions use LWJGL 2, which drives AWT on
/// macOS and hangs at window creation with that flag. LWJGL 3 versions carry the flag in their
/// own `arguments.jvm` under an `osx` rule.
fn legacy_jvm_defaults() -> Vec<Argument> {
    let when = |os: OsRule, value: &[&str]| Argument::Conditional {
        rules: vec![Rule {
            action: RuleAction::Allow,
            os: Some(os),
            features: BTreeMap::new(),
        }],
        value: ArgValue::Many(value.iter().map(|s| (*s).to_owned()).collect()),
    };
    let os = |name: Option<&str>, version: Option<&str>, arch: Option<&str>| OsRule {
        name: name.map(str::to_owned),
        version: version.map(str::to_owned),
        arch: arch.map(str::to_owned),
        version_range: None,
    };
    vec![
        when(
            os(Some("windows"), None, None),
            &[
                "-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump",
            ],
        ),
        when(
            os(Some("windows"), Some("^10\\."), None),
            &["-Dos.name=Windows 10", "-Dos.version=10.0"],
        ),
        when(os(None, None, Some("x86")), &["-Xss1M"]),
        Argument::Plain("-Djava.library.path=${natives_directory}".into()),
        Argument::Plain("-Dminecraft.launcher.brand=${launcher_name}".into()),
        Argument::Plain("-Dminecraft.launcher.version=${launcher_version}".into()),
        Argument::Plain("-cp".into()),
        Argument::Plain("${classpath}".into()),
    ]
}

/// Builds the JVM and game arguments for `v` in `ctx`.
///
/// * Modern versions: `arguments.jvm` / `arguments.game`, filtered by rules.
/// * Legacy versions (`minecraftArguments`): the official launcher's default JVM arguments
///   (`-Djava.library.path=${natives_directory}`, launcher brand/version, `-cp ${classpath}`,
///   plus Windows/x86 extras; never `-XstartOnFirstThread`) and the template split on
///   whitespace. Any `arguments` a
///   loader profile merged on top (e.g. Fabric's `-DFabricMcEmu=`) are appended.
///
/// Placeholders are then substituted from `vars`; unknown ones stay verbatim (with a warning).
/// Memory flags, the main class and the logging argument are the caller's business.
pub fn build_arguments(v: &VersionJson, ctx: &RuleContext, vars: &ArgVars) -> Arguments {
    let mut jvm = Vec::new();
    let mut game = Vec::new();
    if let Some(legacy) = &v.minecraft_arguments {
        evaluate(&legacy_jvm_defaults(), ctx, &mut jvm);
        game.extend(legacy.split_whitespace().map(str::to_owned));
    }
    if let Some(a) = &v.arguments {
        evaluate(&a.jvm, ctx, &mut jvm);
        evaluate(&a.game, ctx, &mut game);
    }
    Arguments {
        jvm: jvm.iter().map(|s| vars.substitute(s)).collect(),
        game: game.iter().map(|s| vars.substitute(s)).collect(),
    }
}

/// The version's recommended default user JVM options (`arguments.default-user-jvm`, 26.x+),
/// filtered by rules and substituted. Empty for versions that do not declare them.
pub fn default_user_jvm_arguments(
    v: &VersionJson,
    ctx: &RuleContext,
    vars: &ArgVars,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(a) = &v.arguments {
        evaluate(&a.default_user_jvm, ctx, &mut out);
    }
    out.iter().map(|s| vars.substitute(s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestone_types::{Arch, Os, Platform};

    #[test]
    fn substitution() {
        let vars = ArgVars::new()
            .with("a", "1")
            .with("natives_directory", "/n");
        assert_eq!(vars.substitute("${a}-${a}"), "1-1");
        assert_eq!(
            vars.substitute("-Dx=${natives_directory}/java"),
            "-Dx=/n/java"
        );
        assert_eq!(vars.substitute("${missing} ${a}"), "${missing} 1");
        assert_eq!(
            vars.substitute("trailing ${unterminated"),
            "trailing ${unterminated"
        );
        assert_eq!(vars.substitute("no vars"), "no vars");
        assert_eq!(vars.substitute("$a ${}"), "$a ${}");
    }

    #[test]
    fn debug_hides_values() {
        let vars = ArgVars::new().with("auth_access_token", "SECRET");
        let dbg = format!("{vars:?}");
        assert!(dbg.contains("auth_access_token"));
        assert!(!dbg.contains("SECRET"));
    }

    #[test]
    fn legacy_defaults_follow_rules() {
        let win32 = RuleContext::new(Platform {
            os: Os::Windows,
            arch: Arch::X86,
        })
        .with_os_version("10.0.19045");
        let mut out = Vec::new();
        evaluate(&legacy_jvm_defaults(), &win32, &mut out);
        assert!(out.contains(&"-Dos.name=Windows 10".to_owned()));
        assert!(out.contains(&"-Xss1M".to_owned()));
        assert!(!out.contains(&"-XstartOnFirstThread".to_owned()));

        let osx = RuleContext::new(Platform {
            os: Os::MacOs,
            arch: Arch::X86_64,
        });
        let mut out = Vec::new();
        evaluate(&legacy_jvm_defaults(), &osx, &mut out);
        assert!(
            !out.contains(&"-XstartOnFirstThread".to_owned()),
            "LWJGL 2 hangs on macOS with -XstartOnFirstThread"
        );
    }
}

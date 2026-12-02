//! Mojang's `rules` vocabulary: `{ action, os: { name, version, arch, versionRange }, features }`.
//!
//! Semantics match the official launcher: an empty rule list allows; otherwise the result
//! starts as *disallow* and each rule whose conditions all match sets the result to its action,
//! so the last matching rule wins.

use std::collections::BTreeMap;
use std::fmt;

use lodestone_types::{Arch, Os, Platform};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum RuleAction {
    Allow,
    Disallow,
    /// An action this launcher does not know. Such a rule never changes the outcome.
    #[serde(other)]
    Unknown,
}

/// `os` condition of a rule. Every present field must match.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsRule {
    /// `osx`, `linux`, `windows`. Third-party metadata sometimes writes `osx-arm64`; the part
    /// after `-` is treated as an `arch` condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A Java regex matched against [`RuleContext::os_version`] (e.g. `^10\\.`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `x86` (32-bit), `x86_64`, `arm64`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    /// Dotted numeric OS version range (26.x JSONs use it for Windows builds).
    #[serde(
        default,
        rename = "versionRange",
        skip_serializing_if = "Option::is_none"
    )]
    pub version_range: Option<VersionRange>,
}

/// `min` is inclusive, `max` exclusive, compared numerically component by component.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub action: RuleAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<OsRule>,
    /// Feature name → required value. Names this launcher has never heard of are looked up in
    /// [`Features::extra`] (missing counts as `false`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub features: BTreeMap<String, bool>,
}

/// Names of the features Mojang's JSONs use today. Any other name works too via
/// [`Features::set`]; these constants just avoid typos.
pub mod feature {
    pub const IS_DEMO_USER: &str = "is_demo_user";
    pub const HAS_CUSTOM_RESOLUTION: &str = "has_custom_resolution";
    pub const HAS_QUICK_PLAYS_SUPPORT: &str = "has_quick_plays_support";
    pub const IS_QUICK_PLAY_SINGLEPLAYER: &str = "is_quick_play_singleplayer";
    pub const IS_QUICK_PLAY_MULTIPLAYER: &str = "is_quick_play_multiplayer";
    pub const IS_QUICK_PLAY_REALMS: &str = "is_quick_play_realms";
}

/// Launcher feature flags that rules can test.
///
/// The named fields cover the features known today. Later code can set any other flag without
/// changing this crate: [`Features::set`] stores unknown names in [`Features::extra`], and rule
/// evaluation reads them back through [`Features::get`]. A feature that is not set is `false`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Features {
    pub is_demo_user: bool,
    pub has_custom_resolution: bool,
    pub has_quick_plays_support: bool,
    pub is_quick_play_singleplayer: bool,
    pub is_quick_play_multiplayer: bool,
    pub is_quick_play_realms: bool,
    /// Every other feature, by its JSON name. Entries whose name matches a named field are
    /// ignored by [`Features::get`]; use [`Features::set`] to write either kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, bool>,
}

impl Features {
    pub fn new() -> Self {
        Self::default()
    }

    /// Value of a feature by its JSON name; unknown and unset names are `false`.
    pub fn get(&self, name: &str) -> bool {
        match name {
            feature::IS_DEMO_USER => self.is_demo_user,
            feature::HAS_CUSTOM_RESOLUTION => self.has_custom_resolution,
            feature::HAS_QUICK_PLAYS_SUPPORT => self.has_quick_plays_support,
            feature::IS_QUICK_PLAY_SINGLEPLAYER => self.is_quick_play_singleplayer,
            feature::IS_QUICK_PLAY_MULTIPLAYER => self.is_quick_play_multiplayer,
            feature::IS_QUICK_PLAY_REALMS => self.is_quick_play_realms,
            other => self.extra.get(other).copied().unwrap_or(false),
        }
    }

    /// Sets a feature by its JSON name, routing known names to their field.
    pub fn set(&mut self, name: &str, value: bool) {
        match name {
            feature::IS_DEMO_USER => self.is_demo_user = value,
            feature::HAS_CUSTOM_RESOLUTION => self.has_custom_resolution = value,
            feature::HAS_QUICK_PLAYS_SUPPORT => self.has_quick_plays_support = value,
            feature::IS_QUICK_PLAY_SINGLEPLAYER => self.is_quick_play_singleplayer = value,
            feature::IS_QUICK_PLAY_MULTIPLAYER => self.is_quick_play_multiplayer = value,
            feature::IS_QUICK_PLAY_REALMS => self.is_quick_play_realms = value,
            other => {
                self.extra.insert(other.to_owned(), value);
            }
        }
    }

    /// Builder form of [`Features::set`].
    #[must_use]
    pub fn with(mut self, name: &str, value: bool) -> Self {
        self.set(name, value);
        self
    }
}

/// Everything rules can test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleContext {
    /// The platform the *game* runs as. On Apple Silicon under Rosetta this is `osx/x86_64`.
    pub platform: Platform,
    /// OS version string (`10.0.22631`, `14.5`). `None` makes every `version`/`versionRange`
    /// condition fail to match.
    pub os_version: Option<String>,
    pub features: Features,
}

impl RuleContext {
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            os_version: None,
            features: Features::default(),
        }
    }

    #[must_use]
    pub fn with_os_version(mut self, version: impl Into<String>) -> Self {
        self.os_version = Some(version.into());
        self
    }

    #[must_use]
    pub fn with_features(mut self, features: Features) -> Self {
        self.features = features;
        self
    }
}

/// Evaluates a rule list. Empty → allowed; otherwise the last matching rule decides, and with
/// no matching rule the answer is "disallow".
pub fn rules_allow(rules: &[Rule], ctx: &RuleContext) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for rule in rules {
        if rule.matches(ctx) {
            match rule.action {
                RuleAction::Allow => allowed = true,
                RuleAction::Disallow => allowed = false,
                RuleAction::Unknown => {}
            }
        }
    }
    allowed
}

impl Rule {
    /// Whether every condition of this rule holds in `ctx` (ignoring the action).
    pub fn matches(&self, ctx: &RuleContext) -> bool {
        if let Some(os) = &self.os
            && !os.matches(ctx)
        {
            return false;
        }
        self.features
            .iter()
            .all(|(name, wanted)| ctx.features.get(name) == *wanted)
    }
}

impl OsRule {
    pub fn matches(&self, ctx: &RuleContext) -> bool {
        if let Some(name) = &self.name {
            let (os_name, arch_suffix) = match name.split_once('-') {
                Some((os, arch)) => (os, Some(arch)),
                None => (name.as_str(), None),
            };
            if !os_name_matches(os_name, ctx.platform.os) {
                return false;
            }
            if let Some(arch) = arch_suffix
                && !arch_matches(arch, ctx.platform.arch)
            {
                return false;
            }
        }
        if let Some(arch) = &self.arch
            && !arch_matches(arch, ctx.platform.arch)
        {
            return false;
        }
        if let Some(pattern) = &self.version {
            let Some(version) = &ctx.os_version else {
                return false;
            };
            match regex::Regex::new(pattern) {
                Ok(re) => {
                    if !re.is_match(version) {
                        return false;
                    }
                }
                Err(err) => {
                    tracing::warn!(%pattern, %err, "invalid os.version regex in rule; treating as no match");
                    return false;
                }
            }
        }
        if let Some(range) = &self.version_range {
            let Some(version) = &ctx.os_version else {
                return false;
            };
            if !range.contains(version) {
                return false;
            }
        }
        true
    }
}

impl VersionRange {
    pub fn contains(&self, version: &str) -> bool {
        if let Some(min) = &self.min
            && compare_versions(version, min) == std::cmp::Ordering::Less
        {
            return false;
        }
        if let Some(max) = &self.max
            && compare_versions(version, max) != std::cmp::Ordering::Less
        {
            return false;
        }
        true
    }
}

/// Compares dotted versions numerically (`10.0.9` < `10.0.17134`); missing parts are 0 and
/// non-numeric parts use their leading digits.
fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn parts(s: &str) -> Vec<u64> {
        s.split('.')
            .map(|p| {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().unwrap_or(0)
            })
            .collect()
    }
    let (a, b) = (parts(a), parts(b));
    let len = a.len().max(b.len());
    for i in 0..len {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

fn os_name_matches(name: &str, os: Os) -> bool {
    name == os.mojang_name() || (name == "macos" && os == Os::MacOs)
}

/// Mojang's arch vocabulary: `x86` means 32-bit x86.
pub(crate) fn arch_matches(name: &str, arch: Arch) -> bool {
    match name {
        "x86" | "i386" | "i686" => arch == Arch::X86,
        "x86_64" | "amd64" | "x64" => arch == Arch::X86_64,
        "arm64" | "aarch64" | "aarch_64" => arch == Arch::Aarch64,
        "arm" | "arm32" => arch == Arch::Arm,
        _ => false,
    }
}

impl fmt::Display for RuleAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RuleAction::Allow => "allow",
            RuleAction::Disallow => "disallow",
            RuleAction::Unknown => "unknown",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rules(v: serde_json::Value) -> Vec<Rule> {
        serde_json::from_value(v).unwrap()
    }

    fn ctx(os: Os, arch: Arch) -> RuleContext {
        RuleContext::new(Platform { os, arch })
    }

    #[test]
    fn empty_rules_allow() {
        assert!(rules_allow(&[], &ctx(Os::Linux, Arch::X86_64)));
    }

    #[test]
    fn allow_then_disallow_osx() {
        let r = rules(json!([{"action": "allow"}, {"action": "disallow", "os": {"name": "osx"}}]));
        assert!(rules_allow(&r, &ctx(Os::Linux, Arch::X86_64)));
        assert!(rules_allow(&r, &ctx(Os::Windows, Arch::X86_64)));
        assert!(!rules_allow(&r, &ctx(Os::MacOs, Arch::Aarch64)));
    }

    #[test]
    fn allow_only_osx() {
        let r = rules(json!([{"action": "allow", "os": {"name": "osx"}}]));
        assert!(rules_allow(&r, &ctx(Os::MacOs, Arch::X86_64)));
        assert!(!rules_allow(&r, &ctx(Os::Linux, Arch::X86_64)));
    }

    #[test]
    fn arch_conditions() {
        let r = rules(json!([{"action": "allow", "os": {"arch": "x86"}}]));
        assert!(rules_allow(&r, &ctx(Os::Windows, Arch::X86)));
        assert!(!rules_allow(&r, &ctx(Os::Windows, Arch::X86_64)));

        let r = rules(json!([{"action": "allow", "os": {"name": "osx", "arch": "arm64"}}]));
        assert!(rules_allow(&r, &ctx(Os::MacOs, Arch::Aarch64)));
        assert!(!rules_allow(&r, &ctx(Os::MacOs, Arch::X86_64)));

        let r = rules(json!([{"action": "allow", "os": {"name": "osx-arm64"}}]));
        assert!(rules_allow(&r, &ctx(Os::MacOs, Arch::Aarch64)));
        assert!(!rules_allow(&r, &ctx(Os::MacOs, Arch::X86_64)));
    }

    #[test]
    fn os_version_regex() {
        let r = rules(json!([{"action": "allow", "os": {"name": "windows", "version": "^10\\."}}]));
        let win = ctx(Os::Windows, Arch::X86_64);
        assert!(!rules_allow(&r, &win), "unknown OS version never matches");
        assert!(rules_allow(&r, &win.clone().with_os_version("10.0.22631")));
        assert!(!rules_allow(&r, &win.with_os_version("6.1.7601")));
    }

    #[test]
    fn os_version_range() {
        let zgc = rules(json!([
            {"action": "allow", "os": {"name": "osx"}},
            {"action": "allow", "os": {"name": "linux"}},
            {"action": "allow", "os": {"name": "windows", "versionRange": {"min": "10.0.17134"}}}
        ]));
        let g1 = rules(json!([
            {"action": "allow", "os": {"name": "windows", "versionRange": {"max": "10.0.17134"}}}
        ]));
        let new_win = ctx(Os::Windows, Arch::X86_64).with_os_version("10.0.22631");
        let old_win = ctx(Os::Windows, Arch::X86_64).with_os_version("10.0.9200");
        let edge = ctx(Os::Windows, Arch::X86_64).with_os_version("10.0.17134");
        assert!(rules_allow(&zgc, &new_win) && !rules_allow(&g1, &new_win));
        assert!(!rules_allow(&zgc, &old_win) && rules_allow(&g1, &old_win));
        assert!(rules_allow(&zgc, &edge) && !rules_allow(&g1, &edge));
        assert!(rules_allow(&zgc, &ctx(Os::Linux, Arch::X86_64)));
    }

    #[test]
    fn named_features() {
        let r = rules(json!([{"action": "allow", "features": {"is_demo_user": true}}]));
        let mut c = ctx(Os::Linux, Arch::X86_64);
        assert!(!rules_allow(&r, &c));
        c.features.is_demo_user = true;
        assert!(rules_allow(&r, &c));
    }

    #[test]
    fn unknown_feature_uses_extra_map() {
        let r = rules(json!([{"action": "allow", "features": {"has_shiny_new_thing": true}}]));
        let c = ctx(Os::Linux, Arch::X86_64);
        assert!(!rules_allow(&r, &c), "missing feature counts as false");

        let c = c.with_features(Features::new().with("has_shiny_new_thing", true));
        assert!(c.features.extra.contains_key("has_shiny_new_thing"));
        assert!(rules_allow(&r, &c));

        let r = rules(json!([{"action": "allow", "features": {"has_shiny_new_thing": false}}]));
        assert!(rules_allow(&r, &ctx(Os::Linux, Arch::X86_64)));
    }

    #[test]
    fn set_routes_known_names_to_fields() {
        let f = Features::new().with(feature::IS_QUICK_PLAY_MULTIPLAYER, true);
        assert!(f.is_quick_play_multiplayer);
        assert!(f.extra.is_empty());
        assert!(f.get(feature::IS_QUICK_PLAY_MULTIPLAYER));
    }

    #[test]
    fn features_deserialize_partially() {
        let f: Features = serde_json::from_value(json!({ "is_demo_user": true })).unwrap();
        assert!(f.is_demo_user && !f.has_custom_resolution && f.extra.is_empty());
    }

    #[test]
    fn unknown_action_is_ignored() {
        let r = rules(json!([{"action": "allow"}, {"action": "maybe"}]));
        assert_eq!(r[1].action, RuleAction::Unknown);
        assert!(rules_allow(&r, &ctx(Os::Linux, Arch::X86_64)));
    }

    #[test]
    fn version_compare() {
        use std::cmp::Ordering::*;
        assert_eq!(compare_versions("10.0.9200", "10.0.17134"), Less);
        assert_eq!(compare_versions("10.0", "10.0.0"), Equal);
        assert_eq!(compare_versions("14.5", "13.6.7"), Greater);
    }
}

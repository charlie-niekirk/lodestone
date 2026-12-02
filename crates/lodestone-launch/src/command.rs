//! The exact command line that starts the game.

use crate::install::Installed;
use lodestone_instance::{EffectiveSettings, Instance};
use lodestone_meta::{ArgVars, Features, RuleContext, build_arguments, default_user_jvm_arguments};
use lodestone_types::{Error, LaunchIdentity, Os, Result, Secret};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// `${launcher_name}`.
pub const LAUNCHER_NAME: &str = "Lodestone";
/// `${launcher_version}`.
pub const LAUNCHER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Replaces secrets in [`LaunchPlan::redacted`] and in captured logs.
pub const REDACTED: &str = "<redacted>";

/// Tokens shorter than this are placeholders (offline accounts use `"0"`), not secrets, and
/// are not redacted (replacing every `0` would mangle the output).
const MIN_SECRET_LEN: usize = 8;

/// Where Quick Play should take the player (1.20+ versions that declare support).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum QuickPlay {
    /// World folder name under `saves/`.
    Singleplayer(String),
    /// `host[:port]`.
    Multiplayer(String),
    /// Realm id.
    Realms(String),
}

/// Extra, per-launch choices beyond the instance settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// Ignored (with a warning) for versions without Quick Play support.
    pub quick_play: Option<QuickPlay>,
    pub demo: bool,
}

/// A ready-to-spawn command. Holds the access token in `args`: use [`redacted`](Self::redacted)
/// (or `Debug`, which is redacted) for anything that is shown or logged.
#[derive(Clone)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The instance's `.minecraft/`.
    pub cwd: PathBuf,
    /// Added to the launcher's environment.
    pub env: BTreeMap<String, String>,
    /// A wrapper command (`gamemoderun`, `prime-run`, ...) the program and args are appended to.
    pub wrapper: Option<Vec<String>>,
    secrets: Vec<Secret>,
}

impl LaunchPlan {
    /// Build a plan by hand (tests, tools). `secrets` are redacted from output and logs.
    pub fn new(
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        env: BTreeMap<String, String>,
        wrapper: Option<Vec<String>>,
        secrets: Vec<Secret>,
    ) -> Self {
        Self {
            program,
            args,
            cwd,
            env,
            wrapper,
            secrets: secrets
                .into_iter()
                .filter(|s| s.expose().len() >= MIN_SECRET_LEN)
                .collect(),
        }
    }

    /// Replace every secret in `text` with `<redacted>`.
    pub fn redact(&self, text: &str) -> String {
        redact_with(&self.secrets, text)
    }

    pub(crate) fn secrets(&self) -> &[Secret] {
        &self.secrets
    }

    /// The full command line, shell-quoted, with the access token replaced by `<redacted>`.
    pub fn redacted(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(w) = &self.wrapper {
            parts.extend(w.iter().map(|s| shell_quote(s)));
        }
        parts.push(shell_quote(&self.program.to_string_lossy()));
        parts.extend(self.args.iter().map(|a| shell_quote(a)));
        self.redact(&parts.join(" "))
    }
}

impl fmt::Debug for LaunchPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchPlan")
            .field("command", &self.redacted())
            .field("cwd", &self.cwd)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .finish()
    }
}

pub(crate) fn redact_with(secrets: &[Secret], text: &str) -> String {
    let mut out = text.to_owned();
    for s in secrets {
        if out.contains(s.expose()) {
            out = out.replace(s.expose(), REDACTED);
        }
    }
    out
}

/// POSIX-shell quoting for display.
fn shell_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%^".contains(&b));
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Splits a wrapper or hook command line into words: whitespace separates, single and double
/// quotes group, backslash escapes the next character outside single quotes.
pub fn split_command(s: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = s.chars();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), c) => cur.push(c),
            (Some('"'), '\\') | (None, '\\') => match chars.next() {
                Some(n) => {
                    cur.push(n);
                    in_word = true;
                }
                None => cur.push('\\'),
            },
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            (None, c) => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err(Error::parse(
            "command",
            format!("unterminated quote in `{s}`"),
        ));
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

fn classpath_separator(os: Os) -> &'static str {
    match os {
        Os::Windows => ";",
        _ => ":",
    }
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// [`build_launch_with`] with default [`LaunchOptions`].
pub fn build_launch(
    installed: &Installed,
    instance: &Instance,
    settings: &EffectiveSettings,
    identity: &LaunchIdentity,
) -> Result<LaunchPlan> {
    build_launch_with(
        installed,
        instance,
        settings,
        identity,
        &LaunchOptions::default(),
    )
}

/// Builds the command line. Pure: no I/O.
///
/// Order: the version's recommended default JVM options (26.x+), `-Xms`/`-Xmx` from settings
/// (after them, so they win), the version's JVM arguments (natives path, classpath, and on macOS
/// `-XstartOnFirstThread` only when the version JSON asks for it), the user's extra JVM
/// arguments, the log4j config argument, the main class, then the game arguments.
///
/// Rules are evaluated for [`Installed::platform`] (x86_64 under Rosetta for old versions on
/// Apple Silicon), with `has_custom_resolution` set and Quick Play features from `options`.
pub fn build_launch_with(
    installed: &Installed,
    instance: &Instance,
    settings: &EffectiveSettings,
    identity: &LaunchIdentity,
    options: &LaunchOptions,
) -> Result<LaunchPlan> {
    let v = &installed.version;
    let main_class = v.main_class.clone().ok_or_else(|| {
        Error::parse(
            format!("version {}", v.id),
            "the version JSON has no mainClass",
        )
    })?;
    let game_dir = instance.minecraft_dir();
    let sep = classpath_separator(installed.platform.os);
    let classpath = installed
        .classpath
        .iter()
        .map(|p| path_str(p))
        .collect::<Vec<_>>()
        .join(sep);

    let token = identity.access_token.expose();
    let xuid = identity.xuid.clone().unwrap_or_else(|| "0".into());
    let client_id = identity.client_id.clone().unwrap_or_else(|| "0".into());
    let mut vars = ArgVars::new()
        .with("auth_player_name", &identity.profile.name)
        .with("auth_uuid", &identity.profile.uuid)
        .with("auth_access_token", token)
        .with(
            "auth_session",
            format!("token:{token}:{}", identity.profile.uuid.replace('-', "")),
        )
        .with("auth_xuid", xuid)
        .with("clientid", client_id)
        .with("user_type", &identity.user_type)
        .with("user_properties", "{}")
        .with("version_name", v.id.as_str())
        .with(
            "version_type",
            v.kind.as_ref().map_or("release", |k| k.as_str()),
        )
        .with("game_directory", path_str(&game_dir))
        .with("assets_root", path_str(&installed.assets_root))
        .with("assets_index_name", &installed.assets_index_name)
        .with("game_assets", path_str(&installed.game_assets))
        .with("natives_directory", path_str(&installed.natives_dir))
        .with("library_directory", path_str(&installed.libraries_dir))
        .with("classpath", classpath)
        .with("classpath_separator", sep)
        .with("launcher_name", LAUNCHER_NAME)
        .with("launcher_version", LAUNCHER_VERSION)
        .with("resolution_width", settings.resolution.width.to_string())
        .with("resolution_height", settings.resolution.height.to_string())
        .with(
            "quickPlayPath",
            path_str(&game_dir.join("quickPlay").join("log.json")),
        );

    let mut features = Features::new()
        .with(lodestone_meta::feature::HAS_CUSTOM_RESOLUTION, true)
        .with(lodestone_meta::feature::IS_DEMO_USER, options.demo);
    if let Some(qp) = &options.quick_play {
        let (feature, key, value) = match qp {
            QuickPlay::Singleplayer(w) => (
                lodestone_meta::feature::IS_QUICK_PLAY_SINGLEPLAYER,
                "quickPlaySingleplayer",
                w,
            ),
            QuickPlay::Multiplayer(s) => (
                lodestone_meta::feature::IS_QUICK_PLAY_MULTIPLAYER,
                "quickPlayMultiplayer",
                s,
            ),
            QuickPlay::Realms(r) => (
                lodestone_meta::feature::IS_QUICK_PLAY_REALMS,
                "quickPlayRealms",
                r,
            ),
        };
        features.set(feature, true);
        features.set(lodestone_meta::feature::HAS_QUICK_PLAYS_SUPPORT, true);
        vars.set(key, value.clone());
    }
    let ctx = RuleContext::new(installed.platform).with_features(features);
    let built = build_arguments(v, &ctx, &vars);

    if options.quick_play.is_some() && !built.game.iter().any(|a| a.starts_with("--quickPlay")) {
        tracing::warn!(version = %v.id, "this version does not support Quick Play; ignoring it");
    }

    let mut args = default_user_jvm_arguments(v, &ctx, &vars);
    args.push(format!("-Xms{}M", settings.memory_min_mb));
    args.push(format!("-Xmx{}M", settings.memory_max_mb));
    args.extend(built.jvm);
    args.extend(settings.jvm_args.iter().cloned());
    if let Some(log) = &installed.logging {
        args.push(
            ArgVars::new()
                .with("path", path_str(&log.path))
                .substitute(&log.argument),
        );
    }
    // Belt and braces against Log4Shell for configs that predate Mojang's patched ones.
    args.push("-Dlog4j2.formatMsgNoLookups=true".into());
    args.push(main_class);
    let mut game = built.game;
    // Legacy templates have no resolution placeholders; the official launcher appends these.
    if v.is_legacy_arguments() && !game.iter().any(|a| a == "--width") {
        game.extend([
            "--width".into(),
            settings.resolution.width.to_string(),
            "--height".into(),
            settings.resolution.height.to_string(),
        ]);
    }
    if settings.resolution.fullscreen && !game.iter().any(|a| a == "--fullscreen") {
        game.push("--fullscreen".into());
    }
    args.extend(game);

    let wrapper = match settings.wrapper_command.as_deref().map(str::trim) {
        Some(w) if !w.is_empty() => Some(split_command(w)?),
        _ => None,
    }
    .filter(|w| !w.is_empty());

    Ok(LaunchPlan::new(
        installed.java.java.clone(),
        args,
        game_dir,
        settings.env.clone(),
        wrapper,
        vec![identity.access_token.clone()],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_words() {
        assert_eq!(
            split_command(r#"  gamemoderun  "a b" 'c "d"' e\ f "g\"h" "#).unwrap(),
            vec!["gamemoderun", "a b", "c \"d\"", "e f", "g\"h"]
        );
        assert_eq!(split_command("\"\"").unwrap(), vec![""]);
        assert!(split_command("'open").is_err());
        assert!(split_command("   ").unwrap().is_empty());
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("-Xmx2G"), "-Xmx2G");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn short_placeholder_tokens_are_not_redacted() {
        let plan = LaunchPlan::new(
            "java".into(),
            vec!["--accessToken".into(), "0".into(), "x10".into()],
            "/".into(),
            BTreeMap::new(),
            None,
            vec![Secret::new("0")],
        );
        assert_eq!(plan.redacted(), "java --accessToken 0 x10");
    }
}

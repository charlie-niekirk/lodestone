//! Finding Java runtimes that are already on the machine.

use crate::probe::{JavaInstall, JavaSource, probe};
use futures::stream::{self, StreamExt};
use lodestone_store::DataDirs;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const PROBE_CONCURRENCY: usize = 8;
/// Deepest nesting searched under a runtime directory for `bin/java`
/// (`jre.bundle/Contents/Home/bin/java` is 3 below the runtime root).
const MAX_SEARCH_DEPTH: usize = 5;

#[cfg(windows)]
const JAVA_EXE: &str = "java.exe";
#[cfg(not(windows))]
const JAVA_EXE: &str = "java";

/// Everything discovery reads from its environment, so tests can point it at a temp dir.
#[derive(Debug, Clone, Default)]
pub struct DiscoverEnv {
    pub java_home: Option<OsString>,
    pub path: Option<OsString>,
    pub home: Option<PathBuf>,
    /// Directories whose children are JDK/JRE roots (`/usr/lib/jvm`, ...).
    pub jvm_dirs: Vec<PathBuf>,
    /// Extra literal java binaries (for example parsed from `/usr/libexec/java_home -V`).
    pub extra_binaries: Vec<PathBuf>,
}

impl DiscoverEnv {
    /// The real machine.
    pub fn from_system() -> Self {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let mut jvm_dirs: Vec<PathBuf> = Vec::new();
        if cfg!(target_os = "macos") {
            jvm_dirs.push("/Library/Java/JavaVirtualMachines".into());
            if let Some(h) = &home {
                jvm_dirs.push(h.join("Library/Java/JavaVirtualMachines"));
            }
            for prefix in ["/opt/homebrew/opt", "/usr/local/opt"] {
                // `openjdk`, `openjdk@17`, ...: brew links each to its keg.
                jvm_dirs.extend(glob_children(Path::new(prefix), |n| {
                    n.starts_with("openjdk")
                }));
            }
        } else if cfg!(target_os = "linux") {
            jvm_dirs.push("/usr/lib/jvm".into());
            jvm_dirs.push("/usr/lib64/jvm".into());
            jvm_dirs.extend(glob_children(
                Path::new("/home/linuxbrew/.linuxbrew/opt"),
                |n| n.starts_with("openjdk"),
            ));
        }
        if let Some(h) = &home {
            jvm_dirs.push(h.join(".sdkman/candidates/java"));
            jvm_dirs.push(h.join(".jdks")); // IntelliJ's download location
        }
        Self {
            java_home: std::env::var_os("JAVA_HOME"),
            path: std::env::var_os("PATH"),
            home,
            jvm_dirs,
            extra_binaries: Vec::new(),
        }
    }
}

/// Children of `dir` whose file name satisfies `keep`.
fn glob_children(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(&keep))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// Find a runtime's `bin/java` without assuming its layout: `<root>/bin/java` on Linux and for
/// Temurin, `<root>/Contents/Home/bin/java` for macOS JDKs, `<root>/jre.bundle/Contents/Home/bin/java`
/// for Mojang's macOS runtimes. Shallowest match wins; symlinked directories are not followed.
pub fn find_java_binary(root: &Path) -> Option<PathBuf> {
    let mut level = vec![root.to_path_buf()];
    for _ in 0..=MAX_SEARCH_DEPTH {
        let mut next = Vec::new();
        let mut found: Vec<PathBuf> = Vec::new();
        for dir in &level {
            let candidate = dir.join("bin").join(JAVA_EXE);
            if candidate.is_file() {
                found.push(candidate);
                continue;
            }
            if let Ok(rd) = std::fs::read_dir(dir) {
                for entry in rd.flatten() {
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        next.push(entry.path());
                    }
                }
            }
        }
        if !found.is_empty() {
            found.sort();
            return found.into_iter().next();
        }
        next.sort();
        level = next;
        if level.is_empty() {
            break;
        }
    }
    None
}

/// Java binaries Lodestone installed itself: `java/<component>/<platform>/…/bin/java`.
fn lodestone_runtimes(dirs: &DataDirs) -> Vec<(PathBuf, JavaSource)> {
    let mut out = Vec::new();
    for component in glob_children(&dirs.java(), |n| !n.starts_with('.')) {
        let Some(name) = component.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let source = if name.starts_with(crate::adoptium::DIR_PREFIX) {
            JavaSource::Adoptium
        } else {
            JavaSource::Mojang {
                component: name.to_owned(),
            }
        };
        for platform in glob_children(&component, |n| !n.starts_with('.')) {
            if !platform.join(crate::install::MARKER_FILE).is_file() {
                continue; // half-installed or foreign
            }
            if let Some(java) = find_java_binary(&platform) {
                out.push((java, source.clone()));
            }
        }
    }
    out
}

/// Candidate binaries from the environment, in discovery order (before de-duplication).
pub(crate) fn system_candidates(env: &DiscoverEnv) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    // Relative entries would resolve against whatever the working directory is.
    if let Some(jh) = &env.java_home
        && Path::new(jh).is_absolute()
    {
        out.push(Path::new(jh).join("bin").join(JAVA_EXE));
    }
    if let Some(path) = &env.path {
        for dir in std::env::split_paths(path).filter(|d| d.is_absolute()) {
            // macOS ships a `/usr/bin/java` shim that may pop an installer dialog instead
            // of running; the real JVMs it fronts are found through the directories below.
            if cfg!(target_os = "macos") && dir == Path::new("/usr/bin") {
                continue;
            }
            out.push(dir.join(JAVA_EXE));
        }
    }
    out.extend(env.extra_binaries.iter().cloned());
    for dir in &env.jvm_dirs {
        for root in glob_children(dir, |_| true) {
            if let Some(java) = find_java_binary(&root) {
                out.push(java);
            }
        }
        // The directory itself may be a runtime (Homebrew's `opt/openjdk` link).
        if let Some(java) = find_java_binary(dir) {
            out.push(java);
        }
    }
    out
}

/// macOS: `/usr/libexec/java_home -V` lists every registered JVM on stderr, each line ending in
/// `" - <path>"` style output such as `    21.0.4 (arm64) "Eclipse Adoptium" - "OpenJDK 21" /Library/.../Home`.
#[cfg(target_os = "macos")]
async fn java_home_listing() -> Vec<PathBuf> {
    let run = tokio::process::Command::new("/usr/libexec/java_home")
        .arg("-V")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let Ok(Ok(out)) = tokio::time::timeout(std::time::Duration::from_secs(10), run).await else {
        return Vec::new();
    };
    parse_java_home_listing(&String::from_utf8_lossy(&out.stderr))
}

#[cfg(not(target_os = "macos"))]
async fn java_home_listing() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_java_home_listing(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            // Only the version lines start with a digit; the path is the final field.
            if !line.starts_with(|c: char| c.is_ascii_digit()) {
                return None;
            }
            let idx = line.find(" /")?;
            let home = Path::new(line[idx + 1..].trim());
            Some(home.join("bin").join(JAVA_EXE))
        })
        .collect()
}

/// Probe every candidate (de-duplicated by canonical path) concurrently.
pub(crate) async fn probe_all(candidates: Vec<(PathBuf, JavaSource)>) -> Vec<JavaInstall> {
    let mut seen = HashSet::new();
    let unique: Vec<(PathBuf, JavaSource)> = candidates
        .into_iter()
        .filter_map(|(path, source)| {
            let canon = std::fs::canonicalize(&path).ok()?;
            canon.is_file().then_some(())?;
            seen.insert(canon).then_some((path, source))
        })
        .collect();
    let mut results: Vec<(usize, JavaInstall)> = stream::iter(unique.into_iter().enumerate())
        .map(|(i, (path, source))| async move {
            match probe(&path).await {
                Ok(mut install) => {
                    install.source = source;
                    Some((i, install))
                }
                Err(e) => {
                    tracing::debug!(java = %path.display(), "skipping unusable java: {e}");
                    None
                }
            }
        })
        .buffer_unordered(PROBE_CONCURRENCY)
        .filter_map(|r| async move { r })
        .collect()
        .await;
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, install)| install).collect()
}

/// Every Java on this machine: `JAVA_HOME`, `PATH`, the usual install directories, plus the
/// runtimes Lodestone installed under `java/`. De-duplicated by canonical path, probed
/// concurrently; binaries that fail to run are skipped. Lodestone's own runtimes come first.
pub async fn discover(dirs: &DataDirs) -> Vec<JavaInstall> {
    let mut env = DiscoverEnv::from_system();
    env.extra_binaries = java_home_listing().await;
    discover_with(dirs, &env).await
}

/// [`discover`] against an explicit environment.
pub async fn discover_with(dirs: &DataDirs, env: &DiscoverEnv) -> Vec<JavaInstall> {
    let mut candidates: Vec<(PathBuf, JavaSource)> = lodestone_runtimes(dirs);
    candidates.extend(
        system_candidates(env)
            .into_iter()
            .map(|p| (p, JavaSource::System)),
    );
    probe_all(candidates).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testutil::write_fake_java;

    #[test]
    fn finds_java_in_every_layout() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, rel) in [
            ("linux", "bin/java"),
            ("mac", "Contents/Home/bin/java"),
            ("mojang-mac", "jre.bundle/Contents/Home/bin/java"),
        ] {
            let root = tmp.path().join(name);
            let java = root.join(rel);
            std::fs::create_dir_all(java.parent().unwrap()).unwrap();
            std::fs::write(&java, "x").unwrap();
            assert_eq!(find_java_binary(&root), Some(java), "{name}");
        }
        assert_eq!(find_java_binary(&tmp.path().join("missing")), None);
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(empty.join("a/b")).unwrap();
        assert_eq!(find_java_binary(&empty), None);
    }

    #[test]
    fn parses_java_home_listing() {
        let text = "Matching Java Virtual Machines (2):\n    21.0.4 (arm64) \"Eclipse Adoptium\" - \"OpenJDK 21.0.4\" /Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home\n    1.8.0_402 (x86_64) \"Azul Systems, Inc.\" - \"Zulu 8.76.0.17\" /Library/Java/JavaVirtualMachines/zulu-8.jdk/Contents/Home\n\n/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home\n";
        let v = parse_java_home_listing(text);
        assert_eq!(
            v,
            vec![
                PathBuf::from(
                    "/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home/bin/java"
                ),
                PathBuf::from(
                    "/Library/Java/JavaVirtualMachines/zulu-8.jdk/Contents/Home/bin/java"
                ),
            ]
        );
    }

    #[test]
    fn path_discovery_ignores_empty_and_relative_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let abs = tmp.path().join("bin");
        let path = std::env::join_paths([
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("relative/bin"),
            abs.clone(),
        ])
        .unwrap();
        let env = DiscoverEnv {
            java_home: Some("relative-home".into()),
            path: Some(path),
            ..DiscoverEnv::default()
        };
        assert_eq!(system_candidates(&env), vec![abs.join("java")]);
    }

    #[tokio::test]
    async fn discovers_dedupes_and_labels_sources() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(tmp.path().join("data"));
        // A system JDK reachable three ways: JAVA_HOME, PATH and a jvm dir (via a symlink).
        let jdk = tmp.path().join("jvm/jdk-17");
        let jdk_java = write_fake_java(&jdk, "17.0.2", "amd64", &jdk);
        let alias = tmp.path().join("jvm/alias-17");
        std::os::unix::fs::symlink(&jdk, &alias).unwrap();
        // A second JDK only on PATH, and one that is broken.
        let jdk8 = tmp.path().join("path-jdk8");
        write_fake_java(&jdk8, "1.8.0_402", "x86_64", &jdk8);
        let broken = tmp.path().join("jvm/broken");
        std::fs::create_dir_all(broken.join("bin")).unwrap();
        std::fs::write(broken.join("bin/java"), "not executable").unwrap();
        // A Lodestone-installed Mojang runtime (with marker) and a half-installed one (without).
        let mojang = dirs.java().join("java-runtime-gamma/linux");
        write_fake_java(&mojang, "17.0.8", "amd64", &mojang);
        std::fs::write(mojang.join(crate::install::MARKER_FILE), "{}").unwrap();
        let half = dirs.java().join("java-runtime-delta/linux");
        write_fake_java(&half, "21.0.1", "amd64", &half);

        let env = DiscoverEnv {
            java_home: Some(jdk.clone().into_os_string()),
            path: Some(std::env::join_paths([jdk.join("bin"), jdk8.join("bin")]).unwrap()),
            home: None,
            jvm_dirs: vec![tmp.path().join("jvm")],
            extra_binaries: vec![jdk_java.clone()],
        };
        let found = discover_with(&dirs, &env).await;
        let summary: Vec<(u32, JavaSource)> =
            found.iter().map(|i| (i.major, i.source.clone())).collect();
        assert_eq!(
            summary,
            vec![
                (
                    17,
                    JavaSource::Mojang {
                        component: "java-runtime-gamma".into()
                    }
                ),
                (17, JavaSource::System),
                (8, JavaSource::System),
            ],
            "{found:#?}"
        );
    }
}

//! Running a `java` binary to learn what it is.

use lodestone_types::{Arch, Error, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// How long a `java -XshowSettings` probe may take before it is killed.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How much of a probe's stderr is kept; the property list is a few KiB.
const MAX_OUTPUT: u64 = 64 * 1024;

/// One usable Java runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaInstall {
    /// The `bin/java` executable.
    pub java: PathBuf,
    /// `java.home` as reported by the JVM.
    pub home: PathBuf,
    /// Feature release (8, 17, 21, ...).
    pub major: u32,
    /// `java.version` verbatim (`1.8.0_402`, `21.0.4`).
    pub version: String,
    /// Architecture the JVM itself was built for (`os.arch`), which under Rosetta differs
    /// from the machine's.
    pub arch: Arch,
    pub vendor: Option<String>,
    pub source: JavaSource,
}

/// Where a [`JavaInstall`] came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JavaSource {
    /// Found on the system; offered to the user, never auto-picked.
    System,
    /// A Mojang runtime that Lodestone installed (`java-runtime-gamma`, `jre-legacy`, ...).
    Mojang { component: String },
    /// A Temurin build that Lodestone installed.
    Adoptium,
    /// Chosen explicitly by the user.
    User,
}

/// Run `java -XshowSettings:properties -version` and parse what it prints (on stderr).
/// Times out after [`PROBE_TIMEOUT`]. The result is [`JavaSource::System`]; callers that
/// know better replace it.
pub async fn probe(java: &Path) -> Result<JavaInstall> {
    probe_with_timeout(java, PROBE_TIMEOUT).await
}

/// Spawn attempts when the kernel answers `ETXTBSY` ("Text file busy").
const SPAWN_ATTEMPTS: u32 = 20;

/// Spawn `java`, retrying briefly on `ETXTBSY`.
///
/// Linux refuses to `exec` a file while any process still holds it open for writing. That is
/// transient and benign: a JRE that was just extracted or written, whose writer fd leaked into
/// a concurrently forked child that has not reached its own `exec` yet (which closes it). Waiting
/// a few milliseconds resolves it. The retry is bounded (20 attempts, ~1.5 s at most, and the
/// caller also runs it under the probe timeout); other errors, and a file that stays busy, are
/// returned unchanged.
async fn spawn_java(java: &Path) -> std::io::Result<tokio::process::Child> {
    let mut delay = Duration::from_millis(5);
    let mut attempt = 1;
    loop {
        let spawned = Command::new(java)
            .args(["-XshowSettings:properties", "-version"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        match spawned {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt < SPAWN_ATTEMPTS =>
            {
                tracing::debug!(java = %java.display(), attempt, "java is busy (ETXTBSY); retrying");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_millis(100));
                attempt += 1;
            }
            other => return other,
        }
    }
}

pub(crate) async fn probe_with_timeout(java: &Path, timeout: Duration) -> Result<JavaInstall> {
    // One deadline for spawn (including ETXTBSY retries) and the run, so `timeout` bounds all.
    let deadline = tokio::time::Instant::now() + timeout;
    let timed_out = || {
        Error::Process(format!(
            "{} did not answer within {} s",
            java.display(),
            timeout.as_secs_f32()
        ))
    };
    let mut child = match tokio::time::timeout_at(deadline, spawn_java(java)).await {
        Ok(spawned) => spawned.map_err(|e| Error::io(java, e))?,
        Err(_) => return Err(timed_out()),
    };
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::other("java stderr was not captured"))?;

    let run = async {
        // Keep a bounded prefix (the properties come first), but keep draining so a chatty JVM
        // can never block on a full pipe.
        let mut out = Vec::new();
        (&mut stderr)
            .take(MAX_OUTPUT)
            .read_to_end(&mut out)
            .await
            .map_err(|e| Error::io(java, e))?;
        tokio::io::copy(&mut stderr, &mut tokio::io::sink())
            .await
            .map_err(|e| Error::io(java, e))?;
        let status = child.wait().await.map_err(|e| Error::io(java, e))?;
        Ok::<_, Error>((out, status))
    };
    let (out, status) = match tokio::time::timeout_at(deadline, run).await {
        Ok(result) => result?,
        Err(_) => {
            // Kill and reap now; relying on drop would leave a zombie until tokio's reaper runs.
            let _ = child.kill().await;
            return Err(timed_out());
        }
    };
    if !status.success() {
        return Err(Error::Process(format!(
            "{} exited with {status}",
            java.display()
        )));
    }
    let mut install = parse_show_settings(&String::from_utf8_lossy(&out))
        .map_err(|e| Error::parse(java.display().to_string(), e))?;
    install.java = java.to_path_buf();
    Ok(install)
}

/// Parse the `Property settings:` block of `-XshowSettings:properties`.
///
/// Values may continue on following, more deeply indented lines (`java.library.path`); only
/// single-line values matter here, so continuations are skipped.
pub(crate) fn parse_show_settings(text: &str) -> std::result::Result<JavaInstall, String> {
    let mut props: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        // Properties are indented four spaces; continuation lines eight.
        let Some(rest) = line.strip_prefix("    ") else {
            continue;
        };
        if rest.starts_with(' ') {
            continue;
        }
        if let Some((key, value)) = rest.split_once(" = ") {
            props.insert(key.trim(), value.trim());
        } else if let Some(key) = rest.strip_suffix(" =") {
            props.insert(key.trim(), "");
        }
    }
    let version = props
        .get("java.version")
        .filter(|v| !v.is_empty())
        .ok_or("no java.version in the output")?;
    let major =
        parse_major(version).ok_or_else(|| format!("unrecognised java.version {version}"))?;
    let os_arch = props.get("os.arch").ok_or("no os.arch in the output")?;
    let arch = parse_arch(os_arch).ok_or_else(|| format!("unrecognised os.arch {os_arch}"))?;
    let home = props
        .get("java.home")
        .filter(|h| !h.is_empty())
        .ok_or("no java.home in the output")?;
    Ok(JavaInstall {
        java: PathBuf::new(),
        home: PathBuf::from(home),
        major,
        version: (*version).to_owned(),
        arch,
        vendor: props
            .get("java.vendor")
            .filter(|v| !v.is_empty())
            .map(|v| (*v).to_owned()),
        source: JavaSource::System,
    })
}

/// Feature release from `java.version`: `1.8.0_402` → 8, `17.0.12` → 17, `21` → 21,
/// `22-ea` → 22. (This is the JVM's own scheme, unrelated to Minecraft version strings.)
pub(crate) fn parse_major(version: &str) -> Option<u32> {
    let mut parts = version.split(['.', '-', '+', '_']);
    let first: u32 = parts.next()?.parse().ok()?;
    if first == 1 {
        parts.next()?.parse().ok()
    } else {
        Some(first)
    }
}

pub(crate) fn parse_arch(os_arch: &str) -> Option<Arch> {
    match os_arch {
        "amd64" | "x86_64" | "x64" => Some(Arch::X86_64),
        "aarch64" | "arm64" => Some(Arch::Aarch64),
        "x86" | "i386" | "i486" | "i586" | "i686" => Some(Arch::X86),
        s if s.starts_with("arm") => Some(Arch::Arm),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::testutil::{write_executable, write_fake_java};

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/probe")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"))
    }

    #[test]
    fn temurin_21_macos() {
        let i = parse_show_settings(&fixture("temurin21_macos_aarch64.txt")).unwrap();
        assert_eq!(i.major, 21);
        assert_eq!(i.version, "21.0.13");
        assert_eq!(i.arch, Arch::Aarch64);
        assert_eq!(i.vendor.as_deref(), Some("Eclipse Adoptium"));
        assert_eq!(
            i.home,
            PathBuf::from("/Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home")
        );
    }

    #[test]
    fn temurin_17_linux_with_multiline_library_path() {
        let i = parse_show_settings(&fixture("temurin17_linux_x64.txt")).unwrap();
        assert_eq!((i.major, i.arch), (17, Arch::X86_64));
        assert_eq!(i.version, "17.0.12");
        assert_eq!(i.home, PathBuf::from("/usr/lib/jvm/temurin-17-jre"));
    }

    #[test]
    fn temurin_8_uses_the_one_dot_scheme() {
        let i = parse_show_settings(&fixture("temurin8_linux_x64.txt")).unwrap();
        assert_eq!((i.major, i.arch), (8, Arch::X86_64));
        assert_eq!(i.version, "1.8.0_422");
        assert_eq!(i.vendor.as_deref(), Some("Temurin"));
        assert_eq!(i.home, PathBuf::from("/opt/java/openjdk/jre"));
    }

    #[test]
    fn zulu_builds() {
        let i = parse_show_settings(&fixture("zulu8_macos_x64.txt")).unwrap();
        assert_eq!((i.major, i.arch), (8, Arch::X86_64));
        assert_eq!(i.vendor.as_deref(), Some("Azul Systems, Inc."));
        let i = parse_show_settings(&fixture("zulu21_linux_aarch64.txt")).unwrap();
        assert_eq!((i.major, i.arch), (21, Arch::Aarch64));
        assert_eq!(i.version, "21.0.4");
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(parse_show_settings("").is_err());
        assert!(parse_show_settings("    java.version = 17\n").is_err());
        assert!(
            parse_show_settings("    java.version = 17\n    os.arch = sparc\n    java.home = /x\n")
                .is_err()
        );
    }

    #[test]
    fn major_versions() {
        assert_eq!(parse_major("1.8.0_402"), Some(8));
        assert_eq!(parse_major("1.7.0_80"), Some(7));
        assert_eq!(parse_major("9"), Some(9));
        assert_eq!(parse_major("11.0.2"), Some(11));
        assert_eq!(parse_major("22-ea"), Some(22));
        assert_eq!(parse_major("25.0.1+9"), Some(25));
        assert_eq!(parse_major("x"), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_runs_a_real_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let java = write_fake_java(tmp.path(), "17.0.1", "amd64", tmp.path());
        let i = probe(&java).await.unwrap();
        assert_eq!(i.java, java);
        assert_eq!((i.major, i.arch), (17, Arch::X86_64));
        assert_eq!(i.source, JavaSource::System);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runaway_output_is_capped_but_still_drained() {
        let tmp = tempfile::tempdir().unwrap();
        let java = tmp.path().join("noisy");
        // Properties first, then ~8 MiB of noise that would block the child if nobody read it.
        write_executable(
            &java,
            "#!/bin/sh\nprintf '    java.home = /x\\n    java.version = 21\\n    os.arch = amd64\\n' >&2\nhead -c 8388608 /dev/zero | tr '\\0' 'a' >&2\n",
        );
        let i = probe(&java).await.unwrap();
        assert_eq!(i.major, 21);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_failures_are_errors() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(probe(&tmp.path().join("missing")).await.is_err());
        let bad = tmp.path().join("bad");
        write_executable(&bad, "#!/bin/sh\nexit 3\n");
        assert!(matches!(probe(&bad).await, Err(Error::Process(_))));
        let junk = tmp.path().join("junk");
        write_executable(&junk, "#!/bin/sh\necho hello >&2\n");
        assert!(matches!(probe(&junk).await, Err(Error::Parse { .. })));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_times_out_and_kills_the_child() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("pid");
        let slow = tmp.path().join("slow");
        write_executable(
            &slow,
            &format!(
                "#!/bin/sh\necho $$ > {}\nexec sleep 30\n",
                pid_file.display()
            ),
        );
        let started = std::time::Instant::now();
        let err = probe_with_timeout(&slow, Duration::from_millis(500))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Process(_)), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The process must be gone (kill_on_drop); poll briefly for the reaper.
        let mut alive = true;
        for _ in 0..50 {
            let out = std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .output()
                .unwrap();
            alive = out.status.success();
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive, "probe left pid {pid} running");
    }

    /// A file held open for writing makes `exec` fail with ETXTBSY on Linux; once the writer
    /// lets go the probe must succeed rather than surface the transient error.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn probe_waits_out_a_file_that_is_still_open_for_writing() {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let java = tmp.path().join("java");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&java)
            .unwrap();
        f.write_all(
            b"#!/bin/sh\nprintf '    java.home = /x\\n    java.version = 21\\n    os.arch = amd64\\n' >&2\n",
        )
        .unwrap();
        // Still open: exec is refused right now. Some kernels (6.11+) no longer deny exec of a
        // file open for writing; there is nothing to retry on those, so skip.
        match std::process::Command::new(&java).output() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {}
            other => {
                eprintln!(
                    "skipping: this kernel allows exec of a file open for writing ({other:?})"
                );
                return;
            }
        }
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(f);
        });
        let i = probe(&java).await.unwrap();
        assert_eq!(i.major, 21);
        release.await.unwrap();
    }
}

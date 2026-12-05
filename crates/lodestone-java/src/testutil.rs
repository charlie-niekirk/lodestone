//! Helpers shared by unit tests.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

/// Write an executable script. The file is created `0o755` in one step and the handle is closed
/// before returning, so no writer of ours outlives the call. (A concurrent test thread's `fork`
/// can still briefly inherit the fd; the probe's spawn retries `ETXTBSY` for that.)
pub(crate) fn write_executable(path: &Path, contents: &str) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o755)
        .open(path)
        .unwrap();
    f.write_all(contents.as_bytes()).unwrap();
    f.sync_all().unwrap();
}

pub(crate) fn write_fake_java(dir: &Path, version: &str, arch: &str, home: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let java = bin.join("java");
    let script = format!(
        "#!/bin/sh\ncat >&2 <<'EOF'\nProperty settings:\n    java.home = {}\n    java.vendor = Fake\n    java.version = {version}\n    os.arch = {arch}\nEOF\n",
        home.display()
    );
    write_executable(&java, &script);
    java
}

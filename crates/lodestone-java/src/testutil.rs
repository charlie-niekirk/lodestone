//! Helpers shared by unit tests.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

pub(crate) fn write_fake_java(dir: &Path, version: &str, arch: &str, home: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let java = bin.join("java");
    let script = format!(
        "#!/bin/sh\ncat >&2 <<'EOF'\nProperty settings:\n    java.home = {}\n    java.vendor = Fake\n    java.version = {version}\n    os.arch = {arch}\nEOF\n",
        home.display()
    );
    std::fs::write(&java, script).unwrap();
    std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();
    java
}

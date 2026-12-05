//! A [`Core`] over a temporary data directory seeded with fixtures, for UI and integration
//! tests (feature `test-support`). It is offline: the version list comes from a trimmed copy
//! of Mojang's manifest, and nothing touches the network or the user's real data.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::events::CoreEvent;
use crate::{Core, CoreConfig};
use lodestone_instance::{Instance, NewInstance};
use lodestone_launch::LogLine;
use lodestone_types::{InstanceId, Loader, McVersion};
use std::path::Path;

/// A trimmed `version_manifest_v2.json` (releases 1.7.10 … 26.3, one snapshot, one beta and
/// one alpha).
pub const MANIFEST_FIXTURE: &str = include_str!("../tests/fixtures/version_manifest_v2.json");

/// A fake game script (see [`TestCore::fake_game`]) that ignores SIGTERM and keeps its output
/// open: only SIGKILL ends it.
pub const STUBBORN_GAME: &str = "trap '' TERM\necho started\nwhile true; do sleep 0.2; done\n";

/// A started, offline core in a temp dir. Dropping it shuts the core down and removes the dir.
pub struct TestCore {
    // Declared first: the core shuts down before its directory is removed.
    pub core: Core,
    pub dir: tempfile::TempDir,
}

impl Default for TestCore {
    fn default() -> Self {
        Self::start()
    }
}

impl TestCore {
    /// Start a core in a fresh temp dir with the manifest fixture cached, on a small runtime
    /// (tests run many cores in parallel).
    pub fn start() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        seed_manifest(dir.path());
        let core = Core::start(CoreConfig::at(dir.path()).offline(true).small_runtime())
            .expect("core starts");
        Self { core, dir }
    }

    /// Create a vanilla instance (blocking).
    pub fn seed(&self, name: &str, version: &str, group: Option<&str>) -> Instance {
        futures::executor::block_on(self.core.instances().create(NewInstance {
            name: name.to_owned(),
            group: group.map(str::to_owned),
            game_version: McVersion::new(version),
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        }))
        .expect("seed instance")
    }

    /// Emit an event as if the core had (UI tests: logs, game started/exited, ...).
    pub fn emit(&self, event: CoreEvent) {
        self.core.services().emit(event);
    }

    /// Emit a log line for `instance` and keep it in the core's log history.
    pub fn log(&self, instance: &InstanceId, line: LogLine) {
        let services = self.core.services();
        services
            .state::<crate::launch::LaunchState>()
            .record_log(services, instance, line);
    }

    /// Run a shell script (`body`, after `#!/bin/sh`) as if it were `id`'s game: it is
    /// registered as running and watched like a real one (logs, Stop, exit). Unix only.
    #[cfg(unix)]
    pub fn fake_game(&self, id: &InstanceId, body: &str) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let dir = self.dir.path().join("fake");
        std::fs::create_dir_all(&dir).expect("fake game dir");
        let program = dir.join(format!("{id}.sh"));
        // Created executable in one step and closed before the spawn below, so no writer of
        // ours is open when the script is exec'd (Linux ETXTBSY).
        let mut script = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o755)
            .open(&program)
            .expect("create fake game");
        script
            .write_all(format!("#!/bin/sh\n{body}").as_bytes())
            .and_then(|()| script.sync_all())
            .expect("write fake game");
        drop(script);
        let plan = lodestone_launch::LaunchPlan::new(
            program,
            vec![],
            dir,
            std::collections::BTreeMap::new(),
            None,
            vec![],
        );
        let services = self.core.services().clone();
        let game = futures::executor::block_on(self.core.run(async move {
            lodestone_launch::spawn(&plan, &lodestone_launch::Hooks::default()).await
        }))
        .expect("spawn fake game");
        crate::launch::start_watching(&services, id, game);
    }
}

/// Write the manifest fixture where `VersionService::cached_manifest` reads it.
pub fn seed_manifest(data_dir: &Path) {
    let versions = data_dir.join("versions");
    std::fs::create_dir_all(&versions).expect("versions dir");
    std::fs::write(
        versions.join(lodestone_launch::MANIFEST_FILE),
        MANIFEST_FIXTURE,
    )
    .expect("write manifest");
}

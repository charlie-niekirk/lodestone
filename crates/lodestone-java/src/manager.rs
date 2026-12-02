//! [`RuntimeManager`]: installs Mojang and Temurin runtimes and decides which one a version gets.

use crate::adoptium;
use crate::discover::find_java_binary;
use crate::install::{
    DirLock, Marker, Staging, materialize_manifest, read_marker, sweep_leftovers, write_marker,
};
use crate::mojang::{
    MOJANG_RUNTIME_INDEX_URL, MojangSelection, RuntimeIndex, RuntimeManifest, component_for_major,
};
use crate::probe::{JavaInstall, JavaSource, probe};
use lodestone_meta::JavaRequirement;
use lodestone_net::{Download, DownloadManager, HttpClient};
use lodestone_store::{DataDirs, MultiHasher, verify_hashes};
use lodestone_types::{Arch, Error, HashAlgo, Hashes, Os, Platform, ProgressSink, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Where the manager fetches its metadata from (overridable for tests).
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub mojang_index: String,
    pub adoptium_api: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            mojang_index: MOJANG_RUNTIME_INDEX_URL.to_owned(),
            adoptium_api: adoptium::ADOPTIUM_API_URL.to_owned(),
        }
    }
}

type Locks = Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>;

#[derive(Clone)]
pub struct RuntimeManager {
    dirs: DataDirs,
    http: HttpClient,
    downloads: DownloadManager,
    endpoints: Endpoints,
    host: Platform,
    /// `Some` forces the answer to "is Rosetta installed?" (tests); `None` asks the system.
    rosetta: Option<bool>,
    /// One installer per target directory at a time within this process.
    locks: Arc<Locks>,
}

impl std::fmt::Debug for RuntimeManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeManager")
            .field("root", &self.dirs.root)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl RuntimeManager {
    pub fn new(dirs: DataDirs, http: HttpClient, downloads: DownloadManager) -> Self {
        Self {
            dirs,
            http,
            downloads,
            endpoints: Endpoints::default(),
            host: Platform::current(),
            rosetta: None,
            locks: Arc::default(),
        }
    }

    pub fn with_endpoints(mut self, endpoints: Endpoints) -> Self {
        self.endpoints = endpoints;
        self
    }

    /// Pretend to run on `host` (tests exercise Apple Silicon and Linux ARM on any machine).
    pub fn with_host(mut self, host: Platform) -> Self {
        self.host = host;
        self
    }

    /// Force whether Rosetta counts as installed instead of asking the system (tests).
    pub fn with_rosetta_installed(mut self, installed: bool) -> Self {
        self.rosetta = Some(installed);
        self
    }

    /// `java/<component>/<platform>/` for a Mojang runtime.
    pub fn mojang_dir(&self, component: &str, platform: &str) -> PathBuf {
        self.dirs.java().join(component).join(platform)
    }

    /// `java/temurin-<major>/<os>-<arch>/` for a Temurin runtime.
    pub fn adoptium_dir(&self, major: u32, arch: Arch) -> PathBuf {
        self.dirs
            .java()
            .join(format!("{}{major}", adoptium::DIR_PREFIX))
            .join(adoptium_platform(self.host.os, arch))
    }

    /// Install (or update) a Mojang runtime component for `arch`.
    ///
    /// When Mojang has no build of `component` for `arch` on this OS (`jre-legacy` has no Apple
    /// Silicon build) the x86_64 one is installed instead and the returned
    /// [`JavaInstall::arch`] says so; it then needs Rosetta to run.
    pub async fn install_mojang(
        &self,
        component: &str,
        arch: Arch,
        progress: &ProgressSink,
    ) -> Result<JavaInstall> {
        let index = self.fetch_index().await?;
        let sel = index
            .select(self.host.os, arch, component)
            .ok_or_else(|| no_mojang_runtime(component, self.host.os, arch))?;
        self.install_selection(&sel, progress).await
    }

    /// Install the newest Temurin JRE of feature release `major` for `arch`.
    pub async fn install_adoptium(
        &self,
        major: u32,
        arch: Arch,
        progress: &ProgressSink,
    ) -> Result<JavaInstall> {
        self.ensure_rosetta(arch).await?;
        let url = adoptium::latest_url(&self.endpoints.adoptium_api, major, self.host.os, arch)?;
        let body = self.http.get_bytes(&url).await?;
        let release = adoptium::select_release(&body)?.ok_or_else(|| {
            Error::NotFound(format!(
                "Eclipse Temurin publishes no Java {major} JRE for {:?}/{arch:?}",
                self.host.os
            ))
        })?;
        if !release.file_name.ends_with(".tar.gz") {
            return Err(Error::Unsupported(format!(
                "Temurin archive {} is not a .tar.gz (zip archives are not supported yet)",
                release.file_name
            )));
        }
        let dest = self.adoptium_dir(major, arch);
        let component = format!("{}{major}", adoptium::DIR_PREFIX);
        let _held = self.lock_for_install(&dest).await?;
        if let Some(existing) = self
            .current_install(&dest, &release.version, arch, JavaSource::Adoptium)
            .await?
        {
            return Ok(existing);
        }
        progress.stage(format!("Downloading Java {major} (Temurin)"));
        // The archive lives in its own scratch directory so it never ends up in the install.
        let work = Staging::new(&dest)?;
        let archive = work.path().join("runtime.tar.gz");
        self.downloads
            .download_all(
                vec![Download {
                    url: release.url.clone(),
                    dest: archive.clone(),
                    hashes: release.hashes(),
                    size: Some(release.size),
                }],
                progress,
            )
            .await?;
        progress.stage(format!("Unpacking Java {major}"));
        let staging = Staging::new(&dest)?;
        let target = staging.path().to_path_buf();
        tokio::task::spawn_blocking(move || adoptium::extract_tar_gz(&archive, &target))
            .await
            .map_err(|e| Error::other(format!("extract task failed: {e}")))??;
        drop(work);
        let marker = Marker {
            source: "adoptium".into(),
            component,
            platform: adoptium_platform(self.host.os, arch),
            version: release.version.clone(),
        };
        self.finish(staging, &dest, &marker, JavaSource::Adoptium, arch)
            .await
    }

    /// The runtime a version should launch with, installing it if needed.
    ///
    /// Order: matching Lodestone runtime already on disk (no network) → Mojang's component for
    /// this platform and `arch` → Eclipse Temurin of the same major → (Apple Silicon only) Mojang's
    /// x86_64 build under Rosetta when nothing native exists. System JREs are never picked here;
    /// pass one as a user override with [`ensure_with`](Self::ensure_with).
    pub async fn ensure(
        &self,
        req: &JavaRequirement,
        arch: Arch,
        progress: &ProgressSink,
    ) -> Result<JavaInstall> {
        self.ensure_with(req, arch, None, progress).await
    }

    /// [`ensure`](Self::ensure) with an optional user-chosen `java` binary that wins over
    /// everything. A broken override is an error (not silently replaced); one older than the
    /// requirement only produces a warning, since the user may know better.
    pub async fn ensure_with(
        &self,
        req: &JavaRequirement,
        arch: Arch,
        user_override: Option<&Path>,
        progress: &ProgressSink,
    ) -> Result<JavaInstall> {
        if let Some(java) = user_override {
            let mut install = probe(java).await?;
            install.source = JavaSource::User;
            if install.major < req.major {
                progress.warning(format!(
                    "{} is Java {}, but this version asks for Java {}",
                    java.display(),
                    install.major,
                    req.major
                ));
            }
            return Ok(install);
        }
        self.ensure_rosetta(arch).await?;
        let component = req
            .component
            .clone()
            .or_else(|| component_for_major(req.major).map(str::to_owned));

        // 1. Already installed: no network needed. An installed runtime that fails to run is
        // an error, never a reason to delete or replace it (it may be in use right now).
        if let Some(found) = self.find_installed(req, arch, component.as_deref()).await? {
            return Ok(found);
        }

        // 2. Mojang's own runtime for this exact architecture. Only "Mojang has no such build"
        // moves on to Temurin; network, checksum and disk failures are reported as they are.
        let mut fallback: Option<MojangSelection> = None;
        let mut absent: Vec<Error> = Vec::new();
        if let Some(component) = &component {
            let index = self.fetch_index().await?;
            match index.select(self.host.os, arch, component) {
                Some(sel) if sel.arch == arch => {
                    let i = self.install_selection(&sel, progress).await?;
                    if i.major >= req.major {
                        return Ok(i);
                    }
                    absent.push(Error::Unsupported(format!(
                        "Mojang's {component} is Java {}, but Java {} is required",
                        i.major, req.major
                    )));
                }
                Some(sel) => fallback = Some(sel),
                None => absent.push(no_mojang_runtime(component, self.host.os, arch)),
            }
        }

        // 3. Temurin.
        match self.install_adoptium(req.major, arch, progress).await {
            Ok(i) => return Ok(i),
            Err(e) if is_absent(&e) => {
                tracing::debug!("no Temurin {} for {arch:?}: {e}", req.major);
                absent.push(e);
            }
            Err(e) => return Err(e),
        }

        // 4. Only an emulated Mojang build exists (Java 8 on Apple Silicon).
        if let Some(sel) = fallback {
            progress.warning(format!(
                "No native Java {} for {arch:?}; using Mojang's {:?} runtime",
                req.major, sel.arch
            ));
            self.ensure_rosetta(sel.arch).await?;
            let install = self.install_selection(&sel, progress).await?;
            if install.major >= req.major {
                return Ok(install);
            }
        }

        Err(absent.into_iter().next().unwrap_or_else(|| {
            Error::NotFound(format!(
                "no Java {} runtime is available for {:?}/{arch:?}",
                req.major, self.host.os
            ))
        }))
    }

    /// A runtime already on disk that satisfies `req` for `arch`, probed to prove it runs.
    /// `Err` if an installed runtime exists but does not run.
    async fn find_installed(
        &self,
        req: &JavaRequirement,
        arch: Arch,
        component: Option<&str>,
    ) -> Result<Option<JavaInstall>> {
        let os = self.host.os;
        let mut dirs: Vec<(PathBuf, Arch, JavaSource)> = Vec::new();
        if let Some(component) = component
            && let Some(platform) = crate::mojang::platform_key(os, arch)
        {
            dirs.push((
                self.mojang_dir(component, platform),
                arch,
                JavaSource::Mojang {
                    component: component.to_owned(),
                },
            ));
        }
        dirs.push((
            self.adoptium_dir(req.major, arch),
            arch,
            JavaSource::Adoptium,
        ));
        // The emulated Mojang build, if an earlier `ensure` had to settle for it.
        if let Some(component) = component
            && matches!(os, Os::MacOs | Os::Windows)
            && arch == Arch::Aarch64
            && let Some(platform) = crate::mojang::platform_key(os, Arch::X86_64)
        {
            dirs.push((
                self.mojang_dir(component, platform),
                Arch::X86_64,
                JavaSource::Mojang {
                    component: component.to_owned(),
                },
            ));
        }
        for (dir, want_arch, source) in dirs {
            if !dir.is_dir() {
                continue; // nothing there; avoid creating lock files for runtimes never installed
            }
            // Shared with installers: never probe a directory while it is being swapped.
            let _held = self.lock(&dir).await?;
            if let Found::Ready(i) = self.inspect(&dir, want_arch, source).await?
                && i.major >= req.major
            {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    /// Look at a install directory. A directory without a marker is not an install (absent or
    /// interrupted); one with a marker that does not run is an error to surface, not to repair.
    async fn inspect(&self, dir: &Path, arch: Arch, source: JavaSource) -> Result<Found> {
        if read_marker(dir).is_none() {
            return Ok(Found::Absent);
        }
        let broken = |why: String| {
            Error::Process(format!(
                "the installed Java runtime at {} is unusable ({why}); delete that folder to \
                 reinstall it",
                dir.display()
            ))
        };
        let java = find_java_binary(dir).ok_or_else(|| broken("it contains no bin/java".into()))?;
        let mut install = probe(&java).await.map_err(|e| broken(e.to_string()))?;
        if install.arch != arch {
            return Ok(Found::OtherArch);
        }
        install.source = source;
        Ok(Found::Ready(install))
    }

    /// The install in `dir` if its marker records `version` (and it runs). `None` means "replace
    /// it": absent, interrupted, a different version, or built for another architecture.
    async fn current_install(
        &self,
        dir: &Path,
        version: &str,
        arch: Arch,
        source: JavaSource,
    ) -> Result<Option<JavaInstall>> {
        match read_marker(dir) {
            Some(m) if m.version == version => {}
            _ => return Ok(None),
        }
        Ok(match self.inspect(dir, arch, source).await? {
            Found::Ready(i) => Some(i),
            _ => None,
        })
    }

    async fn install_selection(
        &self,
        sel: &MojangSelection,
        progress: &ProgressSink,
    ) -> Result<JavaInstall> {
        self.ensure_rosetta(sel.arch).await?;
        let dest = self.mojang_dir(&sel.component, sel.platform);
        let source = JavaSource::Mojang {
            component: sel.component.clone(),
        };
        let _held = self.lock_for_install(&dest).await?;
        if let Some(existing) = self
            .current_install(&dest, &sel.entry.version.name, sel.arch, source.clone())
            .await?
        {
            return Ok(existing);
        }

        progress.stage(format!("Downloading Java runtime {}", sel.component));
        let manifest_bytes = self.http.get_bytes(&sel.entry.manifest.url).await?;
        let mut hasher = MultiHasher::new(&[HashAlgo::Sha1])?;
        hasher.update(&manifest_bytes);
        verify_hashes(
            &sel.entry.manifest.url,
            &Hashes::sha1(&sel.entry.manifest.sha1),
            &hasher.finalize(),
        )?;
        let manifest = RuntimeManifest::parse(&manifest_bytes)?;

        let staging = Staging::new(&dest)?;
        materialize_manifest(&manifest, staging.path(), &self.downloads, progress).await?;
        let marker = Marker {
            source: "mojang".into(),
            component: sel.component.clone(),
            platform: sel.platform.to_owned(),
            version: sel.entry.version.name.clone(),
        };
        self.finish(staging, &dest, &marker, source, sel.arch).await
    }

    /// Write the marker, prove the staged runtime runs, move it into `dest`, and describe it.
    /// Nothing at `dest` is touched unless the new runtime works; `dest` is never deleted here.
    async fn finish(
        &self,
        staging: Staging,
        dest: &Path,
        marker: &Marker,
        source: JavaSource,
        arch: Arch,
    ) -> Result<JavaInstall> {
        let marker = marker.clone();
        let staged = {
            let root = staging.path().to_path_buf();
            tokio::task::spawn_blocking(move || -> Result<PathBuf> {
                let java = find_java_binary(&root).ok_or_else(|| {
                    Error::NotFound("the downloaded runtime contains no bin/java".into())
                })?;
                write_marker(&root, &marker)?;
                Ok(java)
            })
            .await
            .map_err(|e| Error::other(format!("install task failed: {e}")))??
        };
        let probed = probe(&staged).await?;
        if probed.arch != arch {
            return Err(Error::Unsupported(format!(
                "the downloaded runtime is built for {:?}, not {arch:?}",
                probed.arch
            )));
        }
        tokio::task::spawn_blocking(move || staging.commit())
            .await
            .map_err(|e| Error::other(format!("install task failed: {e}")))??;
        let java = find_java_binary(dest)
            .ok_or_else(|| Error::NotFound("the installed runtime contains no bin/java".into()))?;
        let mut install = probe(&java).await?;
        install.source = source;
        Ok(install)
    }

    async fn fetch_index(&self) -> Result<RuntimeIndex> {
        let bytes = self.http.get_bytes(&self.endpoints.mojang_index).await?;
        RuntimeIndex::parse(&bytes)
    }

    /// Exclusive access to one install directory: ordered within this process and held across
    /// processes (a GUI and a CLI running at once) by a lock file.
    async fn lock(&self, dest: &Path) -> Result<Held> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            locks.entry(dest.to_path_buf()).or_default().clone()
        };
        let process = lock.lock_owned().await;
        let file = DirLock::acquire(dest).await?;
        Ok(Held {
            _process: process,
            _file: file,
        })
    }

    /// [`lock`](Self::lock), then clear scratch directories an interrupted install left behind.
    async fn lock_for_install(&self, dest: &Path) -> Result<Held> {
        let held = self.lock(dest).await?;
        let dest = dest.to_path_buf();
        tokio::task::spawn_blocking(move || sweep_leftovers(&dest))
            .await
            .map_err(|e| Error::other(format!("sweep task failed: {e}")))?;
        Ok(held)
    }

    /// x86_64 JVMs on Apple Silicon only run under Rosetta.
    async fn ensure_rosetta(&self, arch: Arch) -> Result<()> {
        if !(self.host.os == Os::MacOs && self.host.arch == Arch::Aarch64 && arch == Arch::X86_64) {
            return Ok(());
        }
        let installed = match self.rosetta {
            Some(v) => v,
            None => rosetta_installed().await,
        };
        if installed {
            Ok(())
        } else {
            Err(Error::Unsupported(
                "This Minecraft version needs an Intel (x86_64) Java, which runs through Rosetta 2, \
                 and Rosetta is not installed. Install it with `softwareupdate --install-rosetta \
                 --agree-to-license` and try again."
                    .into(),
            ))
        }
    }
}

/// Held for the duration of a check or install of one directory.
struct Held {
    _process: tokio::sync::OwnedMutexGuard<()>,
    _file: DirLock,
}

enum Found {
    /// No complete install (missing, or interrupted before the marker was written).
    Absent,
    /// A complete install built for a different architecture.
    OtherArch,
    Ready(JavaInstall),
}

/// "The thing you asked for does not exist" as opposed to "fetching it failed".
fn is_absent(e: &Error) -> bool {
    matches!(e, Error::NotFound(_) | Error::Unsupported(_))
}

fn adoptium_platform(os: Os, arch: Arch) -> String {
    format!(
        "{}-{}",
        os.mojang_name(),
        format!("{arch:?}").to_ascii_lowercase()
    )
}

fn no_mojang_runtime(component: &str, os: Os, arch: Arch) -> Error {
    Error::NotFound(format!(
        "Mojang publishes no {component} runtime for {os:?}/{arch:?}"
    ))
}

/// Whether an x86_64 binary can run here (macOS only; elsewhere there is nothing to check).
/// A check that hangs counts as "not installed".
async fn rosetta_installed() -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    let run = tokio::process::Command::new("/usr/bin/arch")
        .args(["-x86_64", "/usr/bin/true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    matches!(
        tokio::time::timeout(Duration::from_secs(10), run).await,
        Ok(Ok(status)) if status.success()
    )
}

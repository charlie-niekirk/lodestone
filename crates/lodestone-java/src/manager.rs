//! [`RuntimeManager`]: installs Mojang and Temurin runtimes and decides which one a version gets.

use crate::adoptium;
use crate::discover::find_java_binary;
use crate::install::{Marker, Staging, materialize_manifest, read_marker, write_marker};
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
        let _guard = self.lock(&dest).await;
        if let Some(existing) = self
            .valid_install(&dest, &release.version, arch, JavaSource::Adoptium)
            .await
        {
            return Ok(existing);
        }
        progress.stage(format!("Downloading Java {major} (Temurin)"));
        // The archive lives in its own scratch directory so it never ends up in the install.
        let work = self.staging()?;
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
        let staging = self.staging()?;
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

        // 1. Already installed: no network needed.
        if let Some(found) = self.find_installed(req, arch, component.as_deref()).await {
            return Ok(found);
        }

        // 2. Mojang's own runtime for this exact architecture.
        let mut fallback: Option<MojangSelection> = None;
        let mut errors: Vec<Error> = Vec::new();
        if let Some(component) = &component {
            match self.fetch_index().await {
                Ok(index) => match index.select(self.host.os, arch, component) {
                    Some(sel) if sel.arch == arch => {
                        match self.install_selection(&sel, progress).await {
                            Ok(i) if i.major >= req.major => return Ok(i),
                            Ok(i) => {
                                errors.push(Error::Unsupported(format!(
                                    "Mojang's {component} is Java {}, but Java {} is required",
                                    i.major, req.major
                                )));
                            }
                            Err(e) => {
                                tracing::warn!("Mojang runtime {component} failed: {e}");
                                errors.push(e);
                            }
                        }
                    }
                    Some(sel) => fallback = Some(sel),
                    None => {}
                },
                Err(e) => {
                    tracing::warn!("could not read the Mojang runtime index: {e}");
                    errors.push(e);
                }
            }
        }

        // 3. Temurin.
        match self.install_adoptium(req.major, arch, progress).await {
            Ok(i) => return Ok(i),
            Err(e) => {
                tracing::warn!("Temurin {} for {arch:?} failed: {e}", req.major);
                errors.push(e);
            }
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

        // The first failure is the preferred path's (Mojang's), the most useful to report.
        Err(errors.into_iter().next().unwrap_or_else(|| {
            Error::NotFound(format!(
                "no Java {} runtime is available for {:?}/{arch:?}",
                req.major, self.host.os
            ))
        }))
    }

    /// A runtime already on disk that satisfies `req` for `arch`, probed to prove it runs.
    async fn find_installed(
        &self,
        req: &JavaRequirement,
        arch: Arch,
        component: Option<&str>,
    ) -> Option<JavaInstall> {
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
            if let Some(i) = self.probe_dir(&dir, want_arch, source).await
                && i.major >= req.major
            {
                return Some(i);
            }
        }
        None
    }

    /// Probe a complete (marker present) install directory; `None` if missing, broken or built
    /// for another architecture.
    async fn probe_dir(&self, dir: &Path, arch: Arch, source: JavaSource) -> Option<JavaInstall> {
        read_marker(dir)?;
        let java = find_java_binary(dir)?;
        let mut install = probe(&java).await.ok()?;
        (install.arch == arch).then(|| {
            install.source = source;
            install
        })
    }

    /// Like [`probe_dir`](Self::probe_dir) but only when the marker records `version`.
    async fn valid_install(
        &self,
        dir: &Path,
        version: &str,
        arch: Arch,
        source: JavaSource,
    ) -> Option<JavaInstall> {
        (read_marker(dir)?.version == version).then_some(())?;
        self.probe_dir(dir, arch, source).await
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
        let _guard = self.lock(&dest).await;
        if let Some(existing) = self
            .valid_install(&dest, &sel.entry.version.name, sel.arch, source.clone())
            .await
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

        let staging = self.staging()?;
        materialize_manifest(&manifest, staging.path(), &self.downloads, progress).await?;
        let marker = Marker {
            source: "mojang".into(),
            component: sel.component.clone(),
            platform: sel.platform.to_owned(),
            version: sel.entry.version.name.clone(),
        };
        self.finish(staging, &dest, &marker, source, sel.arch).await
    }

    /// Write the marker, move the staged runtime into `dest` and prove the result runs.
    async fn finish(
        &self,
        staging: Staging,
        dest: &Path,
        marker: &Marker,
        source: JavaSource,
        arch: Arch,
    ) -> Result<JavaInstall> {
        let (marker, dest_owned) = (marker.clone(), dest.to_path_buf());
        tokio::task::spawn_blocking(move || -> Result<()> {
            find_java_binary(staging.path()).ok_or_else(|| {
                Error::NotFound("the downloaded runtime contains no bin/java".into())
            })?;
            write_marker(staging.path(), &marker)?;
            staging.commit(&dest_owned)
        })
        .await
        .map_err(|e| Error::other(format!("install task failed: {e}")))??;
        let java = find_java_binary(dest)
            .ok_or_else(|| Error::NotFound("the installed runtime contains no bin/java".into()))?;
        let mut install = match probe(&java).await {
            Ok(i) => i,
            Err(e) => {
                let _ = std::fs::remove_dir_all(dest);
                return Err(e);
            }
        };
        if install.arch != arch {
            tracing::warn!(
                "installed runtime reports {:?} but {arch:?} was expected",
                install.arch
            );
        }
        install.source = source;
        Ok(install)
    }

    fn staging(&self) -> Result<Staging> {
        let root = self.dirs.java();
        std::fs::create_dir_all(&root).map_err(|e| Error::io(&root, e))?;
        Staging::new(&root)
    }

    async fn fetch_index(&self) -> Result<RuntimeIndex> {
        let bytes = self.http.get_bytes(&self.endpoints.mojang_index).await?;
        RuntimeIndex::parse(&bytes)
    }

    async fn lock(&self, dest: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            locks.entry(dest.to_path_buf()).or_default().clone()
        };
        lock.lock_owned().await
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
async fn rosetta_installed() -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    tokio::process::Command::new("/usr/bin/arch")
        .args(["-x86_64", "/usr/bin/true"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

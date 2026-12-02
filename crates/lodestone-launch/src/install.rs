//! What a version needs on disk ([`InstallPlan`]) and getting it there ([`install`]).

use crate::files::{extract_natives, is_safe_relative, map_legacy_assets};
use crate::versions::VersionService;
use lodestone_instance::Instance;
use lodestone_java::{JavaInstall, JavaSource, RuntimeManager};
use lodestone_meta::{
    AssetIndex, JavaRequirement, NativeArtifact, RuleContext, VersionJson, effective_platform,
    resolve_libraries,
};
use lodestone_net::{Download, DownloadLimits, DownloadManager, HttpClient};
use lodestone_store::DataDirs;
use lodestone_types::{Error, Hashes, Platform, ProgressSink, Result};
use std::path::PathBuf;

/// Directory under the instance that receives extracted natives.
pub const NATIVES_DIR: &str = "natives";

/// The services an install needs. Cheap to clone.
#[derive(Debug, Clone)]
pub struct LaunchDeps {
    pub dirs: DataDirs,
    pub downloads: DownloadManager,
    pub java: RuntimeManager,
}

impl LaunchDeps {
    /// Production wiring: default download limits, Mojang/Adoptium endpoints.
    pub fn new(dirs: DataDirs, http: HttpClient) -> Self {
        let downloads = DownloadManager::new(http.clone(), DownloadLimits::default());
        let java = RuntimeManager::new(dirs.clone(), http, downloads.clone());
        Self {
            dirs,
            downloads,
            java,
        }
    }

    /// A [`VersionService`] sharing this download manager.
    pub fn versions(&self) -> VersionService {
        VersionService::new(self.dirs.clone(), self.downloads.clone())
    }
}

/// The log4j configuration a version ships, and the JVM argument that selects it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogConfig {
    /// Template such as `-Dlog4j.configurationFile=${path}`.
    pub argument: String,
    /// `assets/log_configs/<file>`.
    pub path: PathBuf,
}

/// The version's asset index, already fetched.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedAssets {
    /// Index id (`17`, `1.7.10`, `legacy`, `pre-1.6`).
    pub id: String,
    pub index: AssetIndex,
}

/// Everything a version needs on disk for one instance. Built by [`plan_install`] (which
/// fetches the version JSON and asset index) or [`InstallPlan::new`] (pure).
#[derive(Debug, Clone)]
pub struct InstallPlan {
    pub version: VersionJson,
    /// The platform the game runs as: `x86_64` on Apple Silicon when the version has no arm64
    /// natives (see [`lodestone_meta::needs_rosetta`]). Rules were evaluated for it.
    pub platform: Platform,
    pub java: JavaRequirement,
    /// A user-chosen `java` binary that wins over managed runtimes (settings `java_path`).
    pub java_override: Option<PathBuf>,
    /// Client jar, libraries (classpath and native jars) and the logging config.
    pub downloads: Vec<Download>,
    /// Asset objects (kept apart: there are thousands and they get a cheaper presence check).
    pub assets: Vec<Download>,
    /// Legacy native jars to extract into [`natives_dir`](Self::natives_dir).
    pub natives: Vec<NativeArtifact>,
    /// Absolute classpath, in order, client jar last.
    pub classpath: Vec<PathBuf>,
    /// Libraries swapped for known-good builds on this platform (see the `compat` module:
    /// LWJGL 2.9.1 → 2.9.2-nightly-20140822 on macOS). Empty almost always.
    pub substituted: Vec<String>,
    /// Classpath entries with no download (written by a loader installer); must exist.
    pub local_only: Vec<PathBuf>,
    pub client_jar: PathBuf,
    pub asset_index: Option<PlannedAssets>,
    pub logging: Option<LogConfig>,
    pub instance_dir: PathBuf,
    /// The game directory (`.minecraft/`); also the process working directory.
    pub game_dir: PathBuf,
    pub natives_dir: PathBuf,
}

fn library_download(dest: PathBuf, a: &lodestone_meta::LibraryArtifact) -> Option<Download> {
    let url = a.url.clone()?;
    Some(Download {
        url,
        dest,
        hashes: Hashes {
            sha1: a.sha1.clone().map(|h| h.to_ascii_lowercase()),
            sha256: a.sha256.clone().map(|h| h.to_ascii_lowercase()),
            sha512: a.sha512.clone().map(|h| h.to_ascii_lowercase()),
            murmur2: None,
        },
        size: a.size,
    })
}

fn is_sha1_hex(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl InstallPlan {
    /// Pure: works out every file `version` needs on `host` for `instance`. Rules are
    /// evaluated for the effective platform, after the `compat` library substitutions.
    pub fn new(
        version: VersionJson,
        host: Platform,
        dirs: &DataDirs,
        instance: &Instance,
        asset_index: Option<PlannedAssets>,
    ) -> Result<Self> {
        let mut version = version;
        let platform = effective_platform(&version, host);
        let substituted = crate::compat::apply(&mut version, platform);
        let ctx = RuleContext::new(platform);
        let libs = resolve_libraries(&version, &ctx);
        let libraries = dirs.libraries();

        let mut downloads = Vec::new();
        let mut classpath = Vec::new();
        let mut local_only = Vec::new();
        for a in &libs.classpath {
            if !is_safe_relative(&a.path) {
                return Err(Error::parse(
                    format!("version {}", version.id),
                    format!("library path `{}` escapes libraries/", a.path),
                ));
            }
            let dest = libraries.join(&a.path);
            match library_download(dest.clone(), a) {
                Some(d) => downloads.push(d),
                None => local_only.push(dest.clone()),
            }
            if !classpath.contains(&dest) {
                classpath.push(dest);
            }
        }
        for n in &libs.natives {
            if !is_safe_relative(&n.artifact.path) {
                return Err(Error::parse(
                    format!("version {}", version.id),
                    format!("native path `{}` escapes libraries/", n.artifact.path),
                ));
            }
            let dest = libraries.join(&n.artifact.path);
            match library_download(dest.clone(), &n.artifact) {
                Some(d) => downloads.push(d),
                None => local_only.push(dest),
            }
        }

        let jar_id = version.client_jar_id();
        if !is_safe_relative(jar_id) || jar_id.contains(['/', '\\']) {
            return Err(Error::parse(
                format!("version {}", version.id),
                format!("invalid jar id `{jar_id}`"),
            ));
        }
        let client_jar = dirs.versions().join(jar_id).join(format!("{jar_id}.jar"));
        match version.client_download() {
            Some(d) => downloads.push(Download {
                url: d.url.clone(),
                dest: client_jar.clone(),
                hashes: d.sha1.clone().map(Hashes::sha1).unwrap_or_default(),
                size: d.size,
            }),
            None => local_only.push(client_jar.clone()),
        }
        classpath.retain(|p| p != &client_jar);
        classpath.push(client_jar.clone());

        let logging = match version.logging.get("client") {
            Some(cfg) if is_safe_relative(&cfg.file.id) && !cfg.file.id.contains(['/', '\\']) => {
                let path = dirs.assets().join("log_configs").join(&cfg.file.id);
                downloads.push(Download {
                    url: cfg.file.url.clone(),
                    dest: path.clone(),
                    hashes: cfg.file.sha1.clone().map(Hashes::sha1).unwrap_or_default(),
                    size: cfg.file.size,
                });
                Some(LogConfig {
                    argument: cfg.argument.clone(),
                    path,
                })
            }
            Some(cfg) => {
                tracing::warn!(file = %cfg.file.id, "ignoring logging config with an unsafe name");
                None
            }
            None => None,
        };

        let objects = dirs.assets().join("objects");
        let mut assets = Vec::new();
        if let Some(a) = &asset_index {
            for obj in a.index.objects.values() {
                if !is_sha1_hex(&obj.hash) {
                    return Err(Error::parse(
                        format!("asset index {}", a.id),
                        format!("invalid object hash `{}`", obj.hash),
                    ));
                }
                assets.push(Download {
                    url: obj.url(),
                    dest: objects.join(obj.path()),
                    hashes: Hashes::sha1(&obj.hash),
                    size: Some(obj.size),
                });
            }
        }

        Ok(Self {
            java: version.java_requirement(),
            java_override: None,
            platform,
            downloads,
            assets,
            natives: libs.natives,
            classpath,
            substituted,
            local_only,
            client_jar,
            asset_index,
            logging,
            instance_dir: instance.dir.clone(),
            game_dir: instance.minecraft_dir(),
            natives_dir: instance.dir.join(NATIVES_DIR),
            version,
        })
    }

    /// Total bytes to fetch when nothing is present (sizes the JSON does not give count as 0).
    pub fn total_size(&self) -> u64 {
        self.downloads
            .iter()
            .chain(&self.assets)
            .filter_map(|d| d.size)
            .sum()
    }
}

/// Fetches (and caches) the version JSON `version_id` and its asset index, then plans the
/// install for `instance` on `host` (pass [`Platform::current`]).
///
/// `version_id` is normally the instance's game version; loader instances pass their loader
/// profile id once it is installed.
pub async fn plan_install(
    versions: &VersionService,
    version_id: &str,
    instance: &Instance,
    host: Platform,
) -> Result<InstallPlan> {
    let version = versions.resolve(version_id).await?;
    let asset_index = match &version.asset_index {
        Some(r) => {
            if !is_safe_relative(&r.id) || r.id.contains(['/', '\\']) {
                return Err(Error::parse(
                    format!("version {version_id}"),
                    format!("invalid asset index id `{}`", r.id),
                ));
            }
            let path = versions
                .dirs()
                .assets()
                .join("indexes")
                .join(format!("{}.json", r.id));
            versions
                .downloads()
                .download_one(
                    Download {
                        url: r.url.clone(),
                        dest: path.clone(),
                        hashes: r.sha1.clone().map(Hashes::sha1).unwrap_or_default(),
                        size: r.size,
                    },
                    &ProgressSink::noop(),
                )
                .await?;
            let bytes = tokio::fs::read(&path)
                .await
                .map_err(|e| Error::io(&path, e))?;
            Some(PlannedAssets {
                id: r.id.clone(),
                index: AssetIndex::parse(&bytes)?,
            })
        }
        None => None,
    };
    InstallPlan::new(version, host, versions.dirs(), instance, asset_index)
}

/// A version installed for an instance: everything [`build_launch`](crate::build_launch) needs.
#[derive(Debug, Clone)]
pub struct Installed {
    pub version: VersionJson,
    pub platform: Platform,
    pub java: JavaInstall,
    pub classpath: Vec<PathBuf>,
    pub natives_dir: PathBuf,
    pub libraries_dir: PathBuf,
    /// `assets/` (`${assets_root}`).
    pub assets_root: PathBuf,
    /// `${assets_index_name}`.
    pub assets_index_name: String,
    /// `${game_assets}`: the virtual/resources directory for legacy indexes, else `assets/`.
    pub game_assets: PathBuf,
    pub logging: Option<LogConfig>,
}

impl Installed {
    /// Describes `plan` as installed with `java`, without touching the disk (dry runs, tests).
    pub fn assume(plan: &InstallPlan, dirs: &DataDirs, java: JavaInstall) -> Self {
        let assets_root = dirs.assets();
        let assets_index_name = plan
            .asset_index
            .as_ref()
            .map(|a| a.id.clone())
            .or_else(|| plan.version.assets.clone())
            .unwrap_or_else(|| "legacy".into());
        let game_assets = match &plan.asset_index {
            Some(a) if a.index.r#virtual => assets_root.join("virtual").join(&a.id),
            Some(a) if a.index.map_to_resources => plan.game_dir.join("resources"),
            _ => assets_root.clone(),
        };
        Self {
            version: plan.version.clone(),
            platform: plan.platform,
            java,
            classpath: plan.classpath.clone(),
            natives_dir: plan.natives_dir.clone(),
            libraries_dir: dirs.libraries(),
            assets_root,
            assets_index_name,
            game_assets,
            logging: plan.logging.clone(),
        }
    }

    /// A stand-in for the Java runtime the plan would use, for `--dry-run`.
    pub fn placeholder_java(plan: &InstallPlan) -> JavaInstall {
        let java = plan.java_override.clone().unwrap_or_else(|| {
            PathBuf::from(format!(
                "<java {} {:?}>",
                plan.java.major, plan.platform.arch
            ))
        });
        JavaInstall {
            home: java.clone(),
            java,
            major: plan.java.major,
            version: plan.java.major.to_string(),
            arch: plan.platform.arch,
            vendor: None,
            source: JavaSource::User,
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::other(format!("install task failed: {e}")))?
}

/// Assets whose object file is missing or has the wrong size.
///
/// Objects are content-addressed (named by their sha1) and only ever written by a verified,
/// atomic download, so a file of the right size at its hash path is trusted without hashing
/// thousands of files on every launch. Everything else is hash-checked by the download manager.
async fn missing_assets(assets: &[Download]) -> Result<Vec<Download>> {
    let assets = assets.to_vec();
    blocking(move || {
        Ok(assets
            .into_iter()
            .filter(|d| {
                !std::fs::metadata(&d.dest).is_ok_and(|m| m.is_file() && Some(m.len()) == d.size)
            })
            .collect())
    })
    .await
}

/// Downloads and prepares everything in `plan`:
///
/// 1. client jar, libraries and logging config (hash-verified; present files are kept);
/// 2. asset objects; legacy `virtual` / `map_to_resources` indexes are then copied to
///    `assets/virtual/<id>/` or `<game dir>/resources/`;
/// 3. legacy natives extracted into the instance's `natives/` (honouring `extract.exclude`);
/// 4. Java via [`RuntimeManager::ensure_with`] for the plan's architecture.
///
/// Stages are reported on `progress`. Idempotent, and fast when everything is present.
/// Shared directories (`libraries/`, `assets/`, `versions/`) are only ever written through
/// unique temp files and atomic renames, so concurrent installs of different instances are safe.
pub async fn install(
    plan: &InstallPlan,
    deps: &LaunchDeps,
    progress: &ProgressSink,
) -> Result<Installed> {
    progress.stage("Downloading game files");
    deps.downloads
        .download_all(plan.downloads.clone(), progress)
        .await?;
    for path in &plan.local_only {
        if !tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file()) {
            return Err(Error::NotFound(format!(
                "{} (it has no download; reinstall the mod loader)",
                path.display()
            )));
        }
    }

    progress.stage("Downloading assets");
    let missing = missing_assets(&plan.assets).await?;
    if !missing.is_empty() {
        progress.message(format!("{} asset files to fetch", missing.len()));
    }
    deps.downloads.download_all(missing, progress).await?;

    if let Some(a) = &plan.asset_index {
        let target = if a.index.r#virtual {
            Some(deps.dirs.assets().join("virtual").join(&a.id))
        } else if a.index.map_to_resources {
            Some(plan.game_dir.join("resources"))
        } else {
            None
        };
        if let Some(target) = target {
            progress.stage("Preparing legacy assets");
            let index = a.index.clone();
            let objects = deps.dirs.assets().join("objects");
            blocking(move || map_legacy_assets(&index, &objects, &target)).await?;
        }
    }

    progress.stage("Extracting natives");
    {
        let natives = plan.natives.clone();
        let libraries = deps.dirs.libraries();
        let dest = plan.natives_dir.clone();
        let game_dir = plan.game_dir.clone();
        blocking(move || {
            std::fs::create_dir_all(&game_dir).map_err(|e| Error::io(&game_dir, e))?;
            extract_natives(&natives, &libraries, &dest)
        })
        .await?;
    }

    progress.stage("Preparing Java");
    let arch = plan.platform.arch;
    let mut java = deps
        .java
        .ensure_with(&plan.java, arch, plan.java_override.as_deref(), progress)
        .await?;
    if java.arch != arch && plan.java_override.is_some() {
        // The natives were chosen for `arch`; a JVM of another architecture cannot load them
        // (typically an arm64 JDK for a version that needs x86_64 under Rosetta).
        progress.warning(format!(
            "the Java override {} is built for {:?}, but this version runs as {:?}; \
             using Lodestone's own {:?} Java instead",
            java.java.display(),
            java.arch,
            arch,
            arch
        ));
        java = deps
            .java
            .ensure_with(&plan.java, arch, None, progress)
            .await?;
    }
    if java.arch != arch {
        return Err(Error::Unsupported(format!(
            "Java at {} is built for {:?}, but this version needs {:?}",
            java.java.display(),
            java.arch,
            arch
        )));
    }
    Ok(Installed::assume(plan, &deps.dirs, java))
}

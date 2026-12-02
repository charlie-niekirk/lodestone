//! [`InstanceManager`]: CRUD over `<data>/instances/`.

use crate::config::{
    CURRENT_FORMAT, ICON_FILE, INSTANCE_FILE, Instance, InstanceConfig, InstanceSettings,
    MINECRAFT_DIR, NewInstance,
};
use crate::icon::render_icon_png_async;
use crate::settings::{GlobalSettings, SETTINGS_FILE};
use crate::slug::{slugify, validate_id};
use lodestone_store::{DataDirs, atomic_write_async, unique_suffix};
use lodestone_types::{Error, ErrorKind, InstanceId, Result};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;
use tokio::sync::OwnedMutexGuard;

/// Directory (under the data root) deleted instances are moved to.
const TRASH_DIR: &str = "trash";
/// Give up looking for a free slug after this many candidates.
const MAX_SLUG_ATTEMPTS: u32 = 10_000;

/// Creates, reads, changes and deletes instances. Cheap to clone; clones share the same
/// per-instance locks, so concurrent [`update`](Self::update)s never lose writes.
///
/// Locks are in-process: two Lodestone processes (say the CLI and the app) editing the
/// same instance at once are not serialised.
#[derive(Clone)]
pub struct InstanceManager {
    inner: Arc<Inner>,
}

struct Inner {
    dirs: DataDirs,
    /// One async mutex per instance, keyed by lower-cased id (case-insensitive file systems).
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl InstanceManager {
    pub fn new(dirs: DataDirs) -> Self {
        Self {
            inner: Arc::new(Inner {
                dirs,
                locks: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn dirs(&self) -> &DataDirs {
        &self.inner.dirs
    }

    fn instances_dir(&self) -> PathBuf {
        self.inner.dirs.instances()
    }

    fn instance_dir(&self, id: &InstanceId) -> Result<PathBuf> {
        validate_id(id)?;
        Ok(self.instances_dir().join(id.as_str()))
    }

    async fn lock(&self, id: &InstanceId) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut map = self
                .inner
                .locks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.entry(id.as_str().to_lowercase()).or_default().clone()
        };
        mutex.lock_owned().await
    }

    fn forget_lock(&self, id: &InstanceId) {
        let mut map = self
            .inner
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.remove(&id.as_str().to_lowercase());
    }

    async fn load(&self, id: &InstanceId) -> Result<Instance> {
        let dir = self.instance_dir(id)?;
        let config = read_config(&dir).await.map_err(|e| match e.kind() {
            ErrorKind::NotFound => Error::NotFound(format!("instance `{id}`")),
            _ => e,
        })?;
        Ok(Instance {
            id: id.clone(),
            dir,
            config,
        })
    }

    /// Every readable instance, sorted by name. Directories that are not instances or that
    /// cannot be read are skipped with a warning.
    pub async fn list(&self) -> Result<Vec<Instance>> {
        let root = self.instances_dir();
        let mut entries = match tokio::fs::read_dir(&root).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::io(&root, e)),
        };
        let mut out = Vec::new();
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(e) => return Err(Error::io(&root, e)),
            };
            let Ok(name) = entry.file_name().into_string() else {
                tracing::warn!(path = %entry.path().display(), "skipping instance dir with a non-UTF-8 name");
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let dir = entry.path();
            // Follows symlinks, so a symlinked instance dir works.
            match tokio::fs::metadata(&dir).await {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => continue,
                Err(e) => {
                    tracing::warn!(path = %dir.display(), error = %e, "skipping unreadable instance dir");
                    continue;
                }
            }
            match read_config(&dir).await {
                Ok(config) => out.push(Instance {
                    id: InstanceId::new(name),
                    dir,
                    config,
                }),
                // Being created, or not an instance at all.
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    tracing::warn!(path = %dir.display(), "skipping directory without {INSTANCE_FILE}");
                }
                Err(e) => {
                    tracing::warn!(path = %dir.display(), error = %e, "skipping unreadable instance");
                }
            }
        }
        out.sort_by(|a, b| {
            (a.config.name.to_lowercase(), &a.id).cmp(&(b.config.name.to_lowercase(), &b.id))
        });
        Ok(out)
    }

    pub async fn get(&self, id: &InstanceId) -> Result<Instance> {
        self.load(id).await
    }

    /// Create an instance whose id is the unique slug of its name (`my-pack`, `my-pack-2`, …).
    pub async fn create(&self, new: NewInstance) -> Result<Instance> {
        let name = clean_name(&new.name)?;
        // Decode first so a bad icon leaves nothing behind.
        let icon_png = match &new.icon {
            Some(path) => Some(render_icon_png_async(path.clone()).await?),
            None => None,
        };
        let (id, dir) = self.claim_dir(&slugify(&name)).await?;
        let config = InstanceConfig {
            format: CURRENT_FORMAT,
            name,
            group: clean_group(new.group),
            icon: icon_png.as_ref().map(|_| ICON_FILE.to_owned()),
            game_version: new.game_version,
            loader: new.loader,
            loader_version: new.loader_version,
            created: now(),
            last_played: None,
            settings: InstanceSettings::default(),
            extra: toml::Table::new(),
        };
        let populate = async {
            let mc = dir.join(MINECRAFT_DIR);
            tokio::fs::create_dir_all(&mc)
                .await
                .map_err(|e| Error::io(&mc, e))?;
            if let Some(png) = icon_png {
                atomic_write_async(&dir.join(ICON_FILE), png).await?;
            }
            // Last: until instance.toml exists the directory is not listed as an instance.
            write_config(&dir, &config).await?;
            sync_dir(self.instances_dir());
            Ok::<_, Error>(())
        };
        if let Err(e) = populate.await {
            remove_dir_best_effort(&dir).await;
            return Err(e);
        }
        Ok(Instance { id, dir, config })
    }

    /// Change an instance's config. Calls for one instance run one at a time, each seeing
    /// the previous result. The file is rewritten atomically; unknown keys are kept.
    pub async fn update(
        &self,
        id: &InstanceId,
        f: impl FnOnce(&mut InstanceConfig) + Send,
    ) -> Result<Instance> {
        let _guard = self.lock(id).await;
        self.update_locked(id, f).await
    }

    async fn update_locked(
        &self,
        id: &InstanceId,
        f: impl FnOnce(&mut InstanceConfig),
    ) -> Result<Instance> {
        let mut inst = self.load(id).await?;
        f(&mut inst.config);
        inst.config.name = clean_name(&inst.config.name)?;
        inst.config.group = clean_group(inst.config.group.take());
        write_config(&inst.dir, &inst.config).await?;
        Ok(inst)
    }

    /// Change the display name. The id (and so the directory) stays as it was.
    pub async fn rename(&self, id: &InstanceId, name: &str) -> Result<Instance> {
        let name = clean_name(name)?;
        self.update(id, move |c| c.name = name).await
    }

    /// Copy the whole instance directory (reflinks where the file system supports them)
    /// under a new name and id. The copy starts with no play history.
    pub async fn duplicate(&self, id: &InstanceId, name: &str) -> Result<Instance> {
        let name = clean_name(name)?;
        // Hold the source's lock so we never copy a half-applied update.
        let _guard = self.lock(id).await;
        let src = self.load(id).await?;
        let (new_id, new_dir) = self.claim_dir(&slugify(&name)).await?;
        let mut config = src.config.clone();
        config.name = name;
        config.created = now();
        config.last_played = None;

        let copy = async {
            let (from, to) = (src.dir.clone(), new_dir.clone());
            tokio::task::spawn_blocking(move || copy_instance_tree(&from, &to, true))
                .await
                .map_err(|e| Error::other(format!("copy task failed: {e}")))??;
            let mc = new_dir.join(MINECRAFT_DIR);
            tokio::fs::create_dir_all(&mc)
                .await
                .map_err(|e| Error::io(&mc, e))?;
            write_config(&new_dir, &config).await?;
            sync_dir(self.instances_dir());
            Ok::<_, Error>(())
        };
        if let Err(e) = copy.await {
            remove_dir_best_effort(&new_dir).await;
            return Err(e);
        }
        Ok(Instance {
            id: new_id,
            dir: new_dir,
            config,
        })
    }

    /// Move the instance to `<data>/trash/<id>-<timestamp>/`. Nothing is destroyed.
    pub async fn delete(&self, id: &InstanceId) -> Result<()> {
        let guard = self.lock(id).await;
        let dir = self.instance_dir(id)?;
        match tokio::fs::metadata(&dir).await {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(Error::NotFound(format!("instance `{id}`"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::NotFound(format!("instance `{id}`")));
            }
            Err(e) => return Err(Error::io(&dir, e)),
        }
        let trash = self.inner.dirs.root.join(TRASH_DIR);
        tokio::fs::create_dir_all(&trash)
            .await
            .map_err(|e| Error::io(&trash, e))?;
        let stamp = OffsetDateTime::now_utc()
            .format(time::macros::format_description!(
                "[year][month][day]T[hour][minute][second]Z"
            ))
            .map_err(|e| Error::other(format!("formatting timestamp: {e}")))?;
        let mut target = trash.join(format!("{id}-{stamp}"));
        if tokio::fs::try_exists(&target).await.unwrap_or(true) {
            target = trash.join(format!("{id}-{stamp}-{}", unique_suffix()));
        }
        tokio::fs::rename(&dir, &target)
            .await
            .map_err(|e| Error::io(&dir, e))?;
        sync_dir(self.instances_dir());
        sync_dir(trash);
        self.forget_lock(id);
        drop(guard);
        Ok(())
    }

    /// Use `png` (any PNG or JPEG) as the instance icon: re-encoded as `icon.png`, shrunk
    /// to fit 256×256.
    pub async fn set_icon(&self, id: &InstanceId, png: &Path) -> Result<()> {
        let _guard = self.lock(id).await;
        let inst = self.load(id).await?;
        let bytes = render_icon_png_async(png.to_path_buf()).await?;
        atomic_write_async(&inst.dir.join(ICON_FILE), bytes).await?;
        self.update_locked(id, |c| c.icon = Some(ICON_FILE.to_owned()))
            .await?;
        Ok(())
    }

    /// Distinct group names in use, sorted.
    pub async fn groups(&self) -> Result<Vec<String>> {
        let groups: BTreeSet<String> = self
            .list()
            .await?
            .into_iter()
            .filter_map(|i| i.config.group)
            .collect();
        let mut groups: Vec<String> = groups.into_iter().collect();
        groups.sort_by_key(|g| g.to_lowercase());
        Ok(groups)
    }

    /// `<data>/settings.toml`, or the defaults when it does not exist yet. A file that
    /// exists but cannot be parsed is an error (it is never silently overwritten).
    pub async fn load_global(&self) -> Result<GlobalSettings> {
        let path = self.inner.dirs.root.join(SETTINGS_FILE);
        match tokio::fs::read_to_string(&path).await {
            Ok(text) => {
                toml::from_str(&text).map_err(|e| Error::parse(path.display().to_string(), e))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GlobalSettings::default()),
            Err(e) => Err(Error::io(&path, e)),
        }
    }

    pub async fn save_global(&self, s: &GlobalSettings) -> Result<()> {
        let path = self.inner.dirs.root.join(SETTINGS_FILE);
        let text = toml::to_string_pretty(s)
            .map_err(|e| Error::other(format!("serializing {SETTINGS_FILE}: {e}")))?;
        atomic_write_async(&path, text.into_bytes()).await
    }

    /// Record that the instance was launched just now.
    pub async fn touch_last_played(&self, id: &InstanceId) -> Result<()> {
        let at = now();
        self.update(id, move |c| c.last_played = Some(at)).await?;
        Ok(())
    }

    /// Atomically create a fresh `instances/<slug>[-n]` directory and return it. Candidates
    /// that match an existing directory ignoring case are skipped.
    async fn claim_dir(&self, base: &str) -> Result<(InstanceId, PathBuf)> {
        let root = self.instances_dir();
        let base = base.to_owned();
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&root).map_err(|e| Error::io(&root, e))?;
            let taken: HashSet<String> = std::fs::read_dir(&root)
                .map_err(|e| Error::io(&root, e))?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_lowercase())
                .collect();
            for n in 1..=MAX_SLUG_ATTEMPTS {
                let candidate = if n == 1 {
                    base.clone()
                } else {
                    format!("{base}-{n}")
                };
                if taken.contains(&candidate.to_lowercase()) {
                    continue;
                }
                let dir = root.join(&candidate);
                match std::fs::create_dir(&dir) {
                    Ok(()) => return Ok((InstanceId::new(candidate), dir)),
                    // Lost a race (or a case-insensitive FS knew better): try the next.
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(Error::io(&dir, e)),
                }
            }
            Err(Error::Conflict(format!(
                "no free instance id for `{base}` after {MAX_SLUG_ATTEMPTS} attempts"
            )))
        })
        .await
        .map_err(|e| Error::other(format!("slug task failed: {e}")))?
    }
}

fn now() -> OffsetDateTime {
    let t = OffsetDateTime::now_utc();
    t.replace_nanosecond(0).unwrap_or(t)
}

fn clean_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::other("instance name must not be empty"));
    }
    Ok(name.to_owned())
}

fn clean_group(group: Option<String>) -> Option<String> {
    group.map(|g| g.trim().to_owned()).filter(|g| !g.is_empty())
}

async fn read_config(dir: &Path) -> Result<InstanceConfig> {
    let path = dir.join(INSTANCE_FILE);
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::NotFound(path.display().to_string()));
        }
        Err(e) => return Err(Error::io(&path, e)),
    };
    let config: InstanceConfig =
        toml::from_str(&text).map_err(|e| Error::parse(path.display().to_string(), e))?;
    if config.format > CURRENT_FORMAT {
        return Err(Error::Unsupported(format!(
            "{} has format {} but this Lodestone only understands up to {CURRENT_FORMAT}",
            path.display(),
            config.format
        )));
    }
    Ok(config)
}

async fn write_config(dir: &Path, config: &InstanceConfig) -> Result<()> {
    let text = toml::to_string_pretty(config)
        .map_err(|e| Error::other(format!("serializing {INSTANCE_FILE}: {e}")))?;
    atomic_write_async(&dir.join(INSTANCE_FILE), text.into_bytes()).await
}

async fn remove_dir_best_effort(dir: &Path) {
    if let Err(e) = tokio::fs::remove_dir_all(dir).await {
        tracing::warn!(path = %dir.display(), error = %e, "could not clean up partial instance");
    }
}

/// Best-effort fsync of a directory so a rename/create in it survives a crash.
fn sync_dir(dir: PathBuf) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(&dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Recursively copy `from` into the existing directory `to`: files are reflinked when
/// possible, symlinks are recreated (never followed). At the top level `instance.toml`
/// and leftover atomic-write temp files are skipped; the caller writes the new config.
fn copy_instance_tree(from: &Path, to: &Path, top: bool) -> Result<()> {
    let entries = std::fs::read_dir(from).map_err(|e| Error::io(from, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(from, e))?;
        let name = entry.file_name();
        let lossy = name.to_string_lossy();
        if top && (lossy == INSTANCE_FILE || lossy.starts_with(&format!(".{INSTANCE_FILE}.tmp-"))) {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        let file_type = entry.file_type().map_err(|e| Error::io(&src, e))?;
        if file_type.is_dir() {
            std::fs::create_dir(&dst).map_err(|e| Error::io(&dst, e))?;
            copy_instance_tree(&src, &dst, false)?;
            if let Ok(meta) = std::fs::metadata(&src) {
                let _ = std::fs::set_permissions(&dst, meta.permissions());
            }
        } else if file_type.is_symlink() {
            copy_symlink(&src, &dst)?;
        } else if file_type.is_file() {
            reflink_copy::reflink_or_copy(&src, &dst).map_err(|e| Error::io(&dst, e))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(src: &Path, dst: &Path) -> Result<()> {
    let target = std::fs::read_link(src).map_err(|e| Error::io(src, e))?;
    std::os::unix::fs::symlink(target, dst).map_err(|e| Error::io(dst, e))
}

#[cfg(not(unix))]
fn copy_symlink(src: &Path, _dst: &Path) -> Result<()> {
    tracing::warn!(path = %src.display(), "not copying symlink");
    Ok(())
}

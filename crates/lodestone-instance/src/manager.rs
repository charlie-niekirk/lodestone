//! [`InstanceManager`]: CRUD over `<data>/instances/`.

use crate::config::{
    CURRENT_FORMAT, ICON_FILE, INSTANCE_FILE, Instance, InstanceConfig, InstanceSettings,
    MINECRAFT_DIR, NewInstance,
};
use crate::icon::render_icon_png_async;
use crate::settings::{GlobalSettings, SETTINGS_FILE};
use crate::slug::{slugify, validate_id};
use lodestone_store::{DataDirs, atomic_write, atomic_write_async, unique_suffix};
use lodestone_types::{Error, ErrorKind, InstanceId, Result};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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

    /// Drop the lock entry for `id` if nobody holds or waits for it. An entry that is
    /// still in use must stay: removing it would let later callers lock a fresh mutex
    /// while earlier waiters still queue on the old one.
    fn forget_lock(&self, id: &InstanceId) {
        let mut map = self
            .inner
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = id.as_str().to_lowercase();
        // Clones are only made while holding `map`, so this count cannot race.
        if map.get(&key).is_some_and(|m| Arc::strong_count(m) == 1) {
            map.remove(&key);
        }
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
        let mut consecutive_errors = 0;
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(path = %root.display(), error = %e, "skipping unreadable directory entry");
                    consecutive_errors += 1;
                    if consecutive_errors >= 16 {
                        tracing::warn!(path = %root.display(), "giving up listing instances");
                        break;
                    }
                    continue;
                }
            };
            consecutive_errors = 0;
            let Ok(name) = entry.file_name().into_string() else {
                tracing::warn!(path = %entry.path().display(), "skipping instance dir with a non-UTF-8 name");
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let id = InstanceId::new(name);
            // Never list an id that get/update/delete would refuse.
            if validate_id(&id).is_err() {
                tracing::warn!(path = %entry.path().display(), "skipping directory whose name is not a valid instance id");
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
                Ok(config) => out.push(Instance { id, dir, config }),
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
        // All the file work happens in one blocking task that owns the new directory and
        // removes it again if anything fails or this future is dropped.
        let root = self.instances_dir();
        let base = slugify(&config.name);
        let cancel = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = CancelOnDrop(cancel.clone());
        let cfg = config.clone();
        let (id, dir) =
            run_blocking(move || create_blocking(&root, &base, icon_png.as_deref(), &cfg, &cancel))
                .await?;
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
    ///
    /// The source is not locked while its files are copied: only its config is read under
    /// the lock. The copy gets that snapshot of the config.
    pub async fn duplicate(&self, id: &InstanceId, name: &str) -> Result<Instance> {
        let name = clean_name(name)?;
        let src = {
            let _guard = self.lock(id).await;
            self.load(id).await?
        };
        let mut config = src.config.clone();
        config.name = name;
        config.created = now();
        config.last_played = None;

        let root = self.instances_dir();
        let base = slugify(&config.name);
        let cancel = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = CancelOnDrop(cancel.clone());
        let (from, cfg) = (src.dir.clone(), config.clone());
        let (new_id, new_dir) =
            run_blocking(move || duplicate_blocking(&from, &root, &base, &cfg, &cancel)).await?;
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
        let root = self.instances_dir();
        let _ = tokio::task::spawn_blocking(move || {
            sync_dir(&root);
            sync_dir(&trash);
        })
        .await;
        drop(guard);
        self.forget_lock(id);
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
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::other(format!("file task failed: {e}")))?
}

/// Tells a running blocking task to stop (and clean up) when the awaiting future is dropped.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

/// A directory being built. Removed again on drop unless [`PartialDir::keep`] was called, so
/// an error, a panic or a cancelled operation never leaves a half-made instance behind.
struct PartialDir {
    path: PathBuf,
    armed: bool,
}

impl PartialDir {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn keep(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartialDir {
    fn drop(&mut self) {
        if self.armed
            && let Err(e) = std::fs::remove_dir_all(&self.path)
        {
            tracing::warn!(path = %self.path.display(), error = %e, "could not clean up partial instance");
        }
    }
}

/// Atomically create a fresh `<root>/<base>[-n]` directory and return it. Candidates that
/// match an existing directory ignoring case are skipped.
fn claim_dir(root: &Path, base: &str) -> Result<(InstanceId, PathBuf)> {
    std::fs::create_dir_all(root).map_err(|e| Error::io(root, e))?;
    let taken: HashSet<String> = std::fs::read_dir(root)
        .map_err(|e| Error::io(root, e))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();
    for n in 1..=MAX_SLUG_ATTEMPTS {
        let candidate = if n == 1 {
            base.to_owned()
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
}

fn create_blocking(
    root: &Path,
    base: &str,
    icon_png: Option<&[u8]>,
    config: &InstanceConfig,
    cancel: &AtomicBool,
) -> Result<(InstanceId, PathBuf)> {
    check_cancelled(cancel)?;
    let (id, dir) = claim_dir(root, base)?;
    let mut partial = PartialDir::new(dir.clone());
    let mc = dir.join(MINECRAFT_DIR);
    std::fs::create_dir_all(&mc).map_err(|e| Error::io(&mc, e))?;
    if let Some(png) = icon_png {
        atomic_write(&dir.join(ICON_FILE), png)?;
    }
    check_cancelled(cancel)?;
    // Last: until instance.toml exists the directory is not listed as an instance.
    write_config_sync(&dir, config)?;
    partial.keep();
    sync_dir(root);
    Ok((id, dir))
}

fn duplicate_blocking(
    from: &Path,
    root: &Path,
    base: &str,
    config: &InstanceConfig,
    cancel: &AtomicBool,
) -> Result<(InstanceId, PathBuf)> {
    check_cancelled(cancel)?;
    let (id, dir) = claim_dir(root, base)?;
    let mut partial = PartialDir::new(dir.clone());
    let mut ctx = CopyCtx {
        src_root: from.to_path_buf(),
        src_root_canon: std::fs::canonicalize(from).unwrap_or_else(|_| from.to_path_buf()),
        dst_root: dir.clone(),
        cancel,
        dir_perms: Vec::new(),
    };
    copy_instance_tree(&mut ctx, from, &dir, true)?;
    let mc = dir.join(MINECRAFT_DIR);
    std::fs::create_dir_all(&mc).map_err(|e| Error::io(&mc, e))?;
    check_cancelled(cancel)?;
    write_config_sync(&dir, config)?;
    // Permissions last (deepest first): a read-only directory in the copy would make the
    // cleanup of a failed copy impossible, and would stop us writing into it.
    let mut perms = std::mem::take(&mut ctx.dir_perms);
    perms.sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
    for (path, perm) in perms {
        let _ = std::fs::set_permissions(&path, perm);
    }
    partial.keep();
    sync_dir(root);
    Ok((id, dir))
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

fn serialize_config(config: &InstanceConfig) -> Result<String> {
    toml::to_string_pretty(config)
        .map_err(|e| Error::other(format!("serializing {INSTANCE_FILE}: {e}")))
}

async fn write_config(dir: &Path, config: &InstanceConfig) -> Result<()> {
    let text = serialize_config(config)?;
    atomic_write_async(&dir.join(INSTANCE_FILE), text.into_bytes()).await
}

fn write_config_sync(dir: &Path, config: &InstanceConfig) -> Result<()> {
    atomic_write(
        &dir.join(INSTANCE_FILE),
        serialize_config(config)?.as_bytes(),
    )
}

/// Best-effort fsync of a directory so a rename/create in it survives a crash.
/// Blocking: call from `spawn_blocking`.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

struct CopyCtx<'a> {
    src_root: PathBuf,
    src_root_canon: PathBuf,
    dst_root: PathBuf,
    cancel: &'a AtomicBool,
    /// Source permissions of copied directories, applied once everything succeeded.
    dir_perms: Vec<(PathBuf, std::fs::Permissions)>,
}

impl CopyCtx<'_> {
    /// Where a symlink in the copy should point: absolute targets inside the source
    /// instance are moved into the copy (otherwise writes through the copy would change
    /// the original); everything else is kept as it is.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn retarget(&self, target: &Path) -> PathBuf {
        if target.is_absolute() {
            for root in [&self.src_root, &self.src_root_canon] {
                if let Ok(rest) = target.strip_prefix(root) {
                    return self.dst_root.join(rest);
                }
            }
        }
        target.to_path_buf()
    }
}

/// Recursively copy `from` into the existing directory `to` in name order: files are
/// reflinked when possible, symlinks are recreated (never followed). At the top level
/// `instance.toml` and leftover atomic-write temp files are skipped; the caller writes
/// the new config. Stops with `Cancelled` when asked to.
fn copy_instance_tree(ctx: &mut CopyCtx<'_>, from: &Path, to: &Path, top: bool) -> Result<()> {
    let mut entries = std::fs::read_dir(from)
        .map_err(|e| Error::io(from, e))?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| Error::io(from, e))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        check_cancelled(ctx.cancel)?;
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
            copy_instance_tree(ctx, &src, &dst, false)?;
            if let Ok(meta) = std::fs::metadata(&src) {
                ctx.dir_perms.push((dst, meta.permissions()));
            }
        } else if file_type.is_symlink() {
            copy_symlink(ctx, &src, &dst)?;
        } else if file_type.is_file() {
            reflink_copy::reflink_or_copy(&src, &dst).map_err(|e| Error::io(&dst, e))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(ctx: &CopyCtx<'_>, src: &Path, dst: &Path) -> Result<()> {
    let target = std::fs::read_link(src).map_err(|e| Error::io(src, e))?;
    std::os::unix::fs::symlink(ctx.retarget(&target), dst).map_err(|e| Error::io(dst, e))
}

#[cfg(not(unix))]
fn copy_symlink(_ctx: &CopyCtx<'_>, src: &Path, _dst: &Path) -> Result<()> {
    tracing::warn!(path = %src.display(), "not copying symlink");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> (tempfile::TempDir, InstanceManager) {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = InstanceManager::new(DataDirs::at(tmp.path()));
        (tmp, mgr)
    }

    #[tokio::test]
    async fn forget_lock_keeps_entries_that_are_in_use() {
        let (_tmp, mgr) = manager();
        let id = InstanceId::new("x");
        let first = mgr.lock(&id).await;
        // A second caller queues on the same mutex.
        let waiter = tokio::spawn({
            let mgr = mgr.clone();
            let id = id.clone();
            async move { mgr.lock(&id).await }
        });
        while Arc::strong_count(mgr.inner.locks.lock().unwrap().get("x").unwrap()) < 3 {
            tokio::task::yield_now().await;
        }
        mgr.forget_lock(&id);
        assert!(
            mgr.inner.locks.lock().unwrap().contains_key("x"),
            "an entry with a holder and a waiter must survive"
        );
        drop(first);
        let second = waiter.await.unwrap();
        // The waiter holds it now; a newcomer must still queue behind it.
        let newcomer = mgr.lock(&id);
        tokio::pin!(newcomer);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut newcomer)
                .await
                .is_err(),
            "a new caller must wait for the current holder"
        );
        drop(second);
        let _third = newcomer.await;
    }

    #[tokio::test]
    async fn unused_lock_entries_are_forgotten() {
        let (_tmp, mgr) = manager();
        let id = InstanceId::new("x");
        drop(mgr.lock(&id).await);
        mgr.forget_lock(&id);
        assert!(mgr.inner.locks.lock().unwrap().is_empty());
    }
}

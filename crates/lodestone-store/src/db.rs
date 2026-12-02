//! SQLite cache (and, later, playtime). Never holds instance data — files are the
//! source of truth for that.

use lodestone_types::{Error, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Ordered schema migrations; entry `i` upgrades `user_version` `i` → `i + 1`.
/// Other PRs add tables by **appending** here. Never edit or reorder existing entries.
pub const MIGRATIONS: &[&str] = &[
    // 1: generic key/value cache with optional expiry (unix milliseconds).
    "CREATE TABLE kv (
         ns         TEXT    NOT NULL,
         key        TEXT    NOT NULL,
         value      BLOB    NOT NULL,
         expires_at INTEGER,
         PRIMARY KEY (ns, key)
     ) WITHOUT ROWID;
     CREATE INDEX kv_expires ON kv (expires_at) WHERE expires_at IS NOT NULL;",
];

fn db_err(e: rusqlite::Error) -> Error {
    Error::Other(format!("database error: {e}"))
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Milliseconds since the Unix epoch; injectable so TTL tests do not sleep.
type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// A WAL-mode SQLite database behind a mutex. Cheap to share via `Arc`; calls are
/// short and synchronous, so async callers should use `spawn_blocking` for bulk work.
pub struct Database {
    conn: Mutex<Connection>,
    clock: Clock,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database").finish_non_exhaustive()
    }
}

impl Database {
    /// Open (creating parent dirs and the file) and run pending migrations.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        let conn = Connection::open(path).map_err(db_err)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
        // Switching to WAL can fail with BUSY immediately (no busy-handler wait) while
        // another process is opening the same fresh file, so retry briefly.
        retry_busy(|| conn.pragma_update(None, "journal_mode", "WAL")).map_err(db_err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_err)?;
        Self::from_connection(conn, Arc::new(system_now_ms))
    }

    /// In-memory database (tests, throwaway caches).
    pub fn open_in_memory() -> Result<Self> {
        Self::from_connection(
            Connection::open_in_memory().map_err(db_err)?,
            Arc::new(system_now_ms),
        )
    }

    fn from_connection(mut conn: Connection, clock: Clock) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(db_err)?;
        migrate(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            clock,
        })
    }

    fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run arbitrary statements (for tables added by later PRs).
    pub fn with_connection<R>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<R>,
    ) -> Result<R> {
        f(&mut self.lock()).map_err(db_err)
    }

    /// Current schema version (`PRAGMA user_version`).
    pub fn schema_version(&self) -> Result<u32> {
        self.with_connection(|c| c.pragma_query_value(None, "user_version", |r| r.get(0)))
    }

    /// Fetch a value; expired entries read as absent (and are deleted).
    pub fn kv_get(&self, ns: &str, key: &str) -> Result<Option<Vec<u8>>> {
        let conn = self.lock();
        let row: Option<(Vec<u8>, Option<i64>)> = conn
            .query_row(
                "SELECT value, expires_at FROM kv WHERE ns = ?1 AND key = ?2",
                params![ns, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        match row {
            Some((_, Some(expires))) if expires <= self.now_ms() => {
                conn.execute(
                    "DELETE FROM kv WHERE ns = ?1 AND key = ?2 AND expires_at <= ?3",
                    params![ns, key, self.now_ms()],
                )
                .map_err(db_err)?;
                Ok(None)
            }
            Some((value, _)) => Ok(Some(value)),
            None => Ok(None),
        }
    }

    /// Insert or replace. `ttl: None` never expires.
    pub fn kv_put(&self, ns: &str, key: &str, value: &[u8], ttl: Option<Duration>) -> Result<()> {
        let expires = ttl.map(|t| {
            self.now_ms()
                .saturating_add(t.as_millis().min(i64::MAX as u128) as i64)
        });
        self.lock()
            .execute(
                "INSERT INTO kv (ns, key, value, expires_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (ns, key) DO UPDATE
                 SET value = excluded.value, expires_at = excluded.expires_at",
                params![ns, key, value, expires],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn kv_delete(&self, ns: &str, key: &str) -> Result<()> {
        self.lock()
            .execute(
                "DELETE FROM kv WHERE ns = ?1 AND key = ?2",
                params![ns, key],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Delete every expired entry; returns how many were removed.
    pub fn kv_purge_expired(&self) -> Result<usize> {
        self.lock()
            .execute(
                "DELETE FROM kv WHERE expires_at IS NOT NULL AND expires_at <= ?1",
                params![self.now_ms()],
            )
            .map_err(db_err)
    }
}

fn retry_busy<T>(mut op: impl FnMut() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    let mut attempts = 0;
    loop {
        match op() {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) && attempts < 100 =>
            {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

/// Apply pending migrations in one `BEGIN IMMEDIATE` transaction. The version is read
/// inside it, so when two processes open a fresh database the second waits (busy
/// timeout), then sees the finished schema and does nothing.
fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    let current: u32 = tx
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(db_err)?;
    let target = MIGRATIONS.len() as u32;
    if current > target {
        return Err(Error::Unsupported(format!(
            "database schema v{current} is newer than this Lodestone supports (v{target})"
        )));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        tx.execute_batch(sql).map_err(db_err)?;
        tx.pragma_update(None, "user_version", i as u32 + 1)
            .map_err(db_err)?;
        tracing::debug!(version = i + 1, "applied database migration");
    }
    tx.commit().map_err(db_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_migrates_and_reopens() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("sub/lodestone.db");
        {
            let db = Database::open(&path).unwrap();
            assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as u32);
            db.kv_put("ns", "k", b"v", None).unwrap();
        }
        let db = Database::open(&path).unwrap();
        assert_eq!(db.kv_get("ns", "k").unwrap().as_deref(), Some(&b"v"[..]));
        let mode: String = db
            .with_connection(|c| c.pragma_query_value(None, "journal_mode", |r| r.get(0)))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn newer_database_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("db");
        Database::open(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
        drop(conn);
        assert!(matches!(Database::open(&path), Err(Error::Unsupported(_))));
    }

    #[test]
    fn kv_namespaces_overwrite_delete() {
        let db = Database::open_in_memory().unwrap();
        db.kv_put("a", "k", b"1", None).unwrap();
        db.kv_put("b", "k", b"2", None).unwrap();
        db.kv_put("a", "k", b"3", None).unwrap();
        assert_eq!(db.kv_get("a", "k").unwrap().unwrap(), b"3");
        assert_eq!(db.kv_get("b", "k").unwrap().unwrap(), b"2");
        assert_eq!(db.kv_get("a", "missing").unwrap(), None);
        db.kv_delete("a", "k").unwrap();
        assert_eq!(db.kv_get("a", "k").unwrap(), None);
    }

    fn db_with_clock() -> (Database, Arc<std::sync::atomic::AtomicI64>) {
        use std::sync::atomic::{AtomicI64, Ordering};
        let now = Arc::new(AtomicI64::new(1_000_000));
        let n = now.clone();
        let db = Database::from_connection(
            Connection::open_in_memory().unwrap(),
            Arc::new(move || n.load(Ordering::SeqCst)),
        )
        .unwrap();
        (db, now)
    }

    #[test]
    fn kv_ttl_expires() {
        use std::sync::atomic::Ordering;
        let (db, now) = db_with_clock();
        db.kv_put("ns", "short", b"x", Some(Duration::from_secs(10)))
            .unwrap();
        db.kv_put("ns", "long", b"y", Some(Duration::from_secs(3600)))
            .unwrap();
        db.kv_put("ns", "forever", b"z", None).unwrap();
        now.fetch_add(9_999, Ordering::SeqCst);
        assert!(db.kv_get("ns", "short").unwrap().is_some());
        now.fetch_add(1, Ordering::SeqCst); // exactly at expiry: gone
        assert_eq!(db.kv_get("ns", "short").unwrap(), None);
        assert!(db.kv_get("ns", "long").unwrap().is_some());
        assert!(db.kv_get("ns", "forever").unwrap().is_some());

        db.kv_put("ns", "p", b"x", Some(Duration::from_millis(1)))
            .unwrap();
        now.fetch_add(10, Ordering::SeqCst);
        assert_eq!(db.kv_purge_expired().unwrap(), 1);
        // Re-putting an expired key resets its TTL.
        db.kv_put("ns", "p", b"x", None).unwrap();
        assert!(db.kv_get("ns", "p").unwrap().is_some());
    }

    #[test]
    fn real_clock_ttl_with_wide_margins() {
        let db = Database::open_in_memory().unwrap();
        db.kv_put("ns", "gone", b"x", Some(Duration::ZERO)).unwrap();
        db.kv_put("ns", "kept", b"x", Some(Duration::from_secs(3600)))
            .unwrap();
        assert_eq!(db.kv_get("ns", "gone").unwrap(), None);
        assert!(db.kv_get("ns", "kept").unwrap().is_some());
    }

    #[test]
    fn concurrent_first_open_migrates_once() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("shared.db");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || Database::open(&path).map(|d| d.schema_version()))
            })
            .collect();
        for h in handles {
            let version = h.join().unwrap().unwrap().unwrap();
            assert_eq!(version, MIGRATIONS.len() as u32);
        }
    }
}

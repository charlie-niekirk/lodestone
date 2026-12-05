//! Data directories, atomic writes, content-addressed store and SQLite cache.
//!
//! Everything here is synchronous and UI-free; async callers wrap the heavy
//! calls in `spawn_blocking` (see [`atomic_write_async`]).

mod atomic;
mod content;
mod db;
mod dirs;
mod hash;

pub use atomic::{atomic_write, atomic_write_async, atomic_write_with, unique_suffix};
pub use content::{ContentStore, MaterializeMethod, StoredObject};
pub use db::{Database, MIGRATIONS};
pub use dirs::{DATA_DIR_ENV, DataDirs, LOCATION_POINTER_FILE};
pub use hash::{MultiHasher, hash_file, verify_hashes};
pub use lodestone_types as types;
/// Re-exported so later PRs can add tables without a second SQLite dependency.
pub use rusqlite;

//! HTTP client and download manager (hash verification, retries, per-host limits).

mod client;
mod download;

pub use client::HttpClient;
pub use download::{Download, DownloadLimits, DownloadManager, DownloadReport};
pub use lodestone_types as types;

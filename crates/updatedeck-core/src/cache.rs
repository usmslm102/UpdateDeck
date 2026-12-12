//! Last-known inventory on disk, loaded before anything else so the window
//! shows real data immediately, without waiting on package managers.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{AppRow, SourceId, SourceStatus, UnixTime};

// 2: rows carry an `area` (Apps or Developer).
const FORMAT_VERSION: u32 = 2;

/// Summary of one source from the last scan (observations are not kept).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSummary {
    pub source: SourceId,
    pub status: SourceStatus,
    pub items: usize,
    pub duration_ms: u64,
    pub tool_version: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub format: u32,
    pub scanned_at: UnixTime,
    /// False when the scan was cancelled or is still running.
    pub complete: bool,
    pub sources: Vec<SourceSummary>,
    pub rows: Vec<AppRow>,
}

impl Snapshot {
    pub fn new(scanned_at: UnixTime, complete: bool, sources: Vec<SourceSummary>, rows: Vec<AppRow>) -> Self {
        Self {
            format: FORMAT_VERSION,
            scanned_at,
            complete,
            sources,
            rows,
        }
    }
}

/// `<data dir>/UpdateDeck/last-scan.json`, overridable with `UPDATEDECK_DATA_DIR`.
pub fn default_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("UPDATEDECK_DATA_DIR") {
        return Some(PathBuf::from(dir).join("last-scan.json"));
    }
    dirs::data_local_dir().map(|d| d.join("UpdateDeck").join("last-scan.json"))
}

/// A cache larger than this is damaged, not a real inventory.
const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;

pub fn load(path: &Path) -> Option<Snapshot> {
    let bytes = crate::files::read_limited(path, MAX_CACHE_BYTES).ok()?;
    let snap: Snapshot = serde_json::from_slice(&bytes).ok()?;
    (snap.format == FORMAT_VERSION).then_some(snap)
}

/// Write atomically and owner-only ([`crate::files::write_private`]).
pub fn save(path: &Path, snap: &Snapshot) -> std::io::Result<()> {
    crate::files::write_private(path, &serde_json::to_vec(snap).map_err(std::io::Error::other)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("updatedeck-cache-test-{}", std::process::id()));
        let path = dir.join("last-scan.json");
        let snap = Snapshot::new(42, true, vec![], fixture::rows(50, 42));
        save(&path, &snap).unwrap();
        assert_eq!(load(&path), Some(snap));
        let _ = std::fs::remove_dir_all(dir);
    }
}

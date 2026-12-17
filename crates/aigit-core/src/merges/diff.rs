//! Tree diffs, remembered like merges are (`diffs`).
use crate::error::Result;
use crate::git::{DiffEntry, DiffKind, is_id};
use crate::store::{Store, now, row};
use rusqlite::params;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;

impl Store {
    /// Structured diff between two trees, sharing the single in-memory `Arc`
    /// cache on `Git` and falling back to SQLite `diffs` before computing.
    pub(crate) fn diff(&self, a: &str, b: &str) -> Result<Arc<[DiffEntry]>> {
        if a == b || !(is_id(a) && is_id(b)) {
            return self.git.diff(a, b);
        }
        if let Some(cached) = self.git.cached_diff(a, b) {
            return Ok(cached);
        }
        #[cfg(feature = "native-store")]
        if let Some((paths, links, kinds)) = crate::merges::native::diff(&self.db, a, b)? {
            let paths: Vec<String> = serde_json::from_str(&paths)?;
            let links: HashSet<String> = serde_json::from_str(&links)?;
            if kinds.len() == paths.len() {
                let entries: Vec<DiffEntry> = paths
                    .into_iter()
                    .zip(kinds.bytes())
                    .map(|(path, k)| {
                        let kind = match k {
                            b'A' => DiffKind::Added,
                            b'D' => DiffKind::Deleted,
                            _ => DiffKind::Modified,
                        };
                        DiffEntry {
                            link: links.contains(&path),
                            path,
                            kind,
                        }
                    })
                    .collect();
                let shared: Arc<[DiffEntry]> = Arc::from(entries);
                self.git.remember_diff(a, b, shared.clone());
                return Ok(shared);
            }
        }
        #[cfg(not(feature = "native-store"))]
        let sql = "SELECT paths, links, kinds FROM diffs WHERE a=?1 AND b=?2";
        #[cfg(not(feature = "native-store"))]
        if let Some((paths, links, kinds)) = row::<(String, String, String)>(&self.db, sql, [a, b])?
        {
            let paths: Vec<String> = serde_json::from_str(&paths)?;
            let links: HashSet<String> = serde_json::from_str(&links)?;
            if kinds.len() == paths.len() {
                let entries: Vec<DiffEntry> = paths
                    .into_iter()
                    .zip(kinds.bytes())
                    .map(|(path, k)| {
                        let link = links.contains(&path);
                        let kind = match k {
                            b'A' => DiffKind::Added,
                            b'D' => DiffKind::Deleted,
                            _ => DiffKind::Modified,
                        };
                        DiffEntry { path, link, kind }
                    })
                    .collect();
                let shared: Arc<[DiffEntry]> = Arc::from(entries);
                self.git.remember_diff(a, b, shared.clone());
                return Ok(shared);
            }
        }
        let found = self.git.diff(a, b)?;
        let paths: Vec<&str> = found.iter().map(|e| e.path.as_str()).collect();
        let links: Vec<&str> = found
            .iter()
            .filter(|e| e.link)
            .map(|e| e.path.as_str())
            .collect();
        let kinds: String = found
            .iter()
            .map(|e| match e.kind {
                DiffKind::Added => 'A',
                DiffKind::Deleted => 'D',
                DiffKind::Modified => 'M',
            })
            .collect();
        let (paths, links) = (json!(paths).to_string(), json!(links).to_string());
        #[cfg(feature = "native-store")]
        self.write(|db| crate::merges::native::save_diff(db, a, b, (&paths, &links, &kinds)))?;
        #[cfg(not(feature = "native-store"))]
        self.db
            .prepare_cached(
                "INSERT OR IGNORE INTO diffs(a, b, paths, links, kinds, time)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![a, b, paths, links, kinds, now()])?;
        Ok(found)
    }

    /// What differs between two trees, remembered like merges are: each
    /// path, and whether it is a submodule pointer on either side.
    pub(crate) fn changed(&self, a: &str, b: &str) -> Result<Vec<(String, bool)>> {
        Ok(self
            .diff(a, b)?
            .iter()
            .map(|e| (e.path.clone(), e.link))
            .collect())
    }

    /// Paths that differ between two trees.
    pub(crate) fn changed_paths(&self, a: &str, b: &str) -> Result<Vec<String>> {
        Ok(self.diff(a, b)?.iter().map(|e| e.path.clone()).collect())
    }
}

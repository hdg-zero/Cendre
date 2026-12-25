//! Comparaison entre deux scans (ou deux agrégats de répertoires).

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

/// Entrée de différence entre deux états.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffEntry {
    pub path: String,
    pub old_allocated: u64,
    pub new_allocated: u64,
    pub delta_allocated: i64,
    pub old_apparent: u64,
    pub new_apparent: u64,
    pub delta_apparent: i64,
}

/// Résultat global d'un diff entre deux scans.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanDiff {
    pub total_old_allocated: u64,
    pub total_new_allocated: u64,
    pub total_delta_allocated: i64,
    pub entries: Vec<DiffEntry>,
}

/// Compare deux cartes `chemin -> (allocated, apparent)`.
pub fn diff_maps(
    old_map: &HashMap<String, (u64, u64)>,
    new_map: &HashMap<String, (u64, u64)>,
    total_old_allocated: u64,
    total_new_allocated: u64,
) -> ScanDiff {
    let keys: BTreeSet<&String> = old_map.keys().chain(new_map.keys()).collect();
    let mut entries = Vec::new();
    for key in keys {
        let (old_alloc, old_app) = old_map.get(key).copied().unwrap_or((0, 0));
        let (new_alloc, new_app) = new_map.get(key).copied().unwrap_or((0, 0));
        let delta_alloc = new_alloc as i64 - old_alloc as i64;
        let delta_app = new_app as i64 - old_app as i64;
        if delta_alloc != 0 || delta_app != 0 {
            entries.push(DiffEntry {
                path: key.clone(),
                old_allocated: old_alloc,
                new_allocated: new_alloc,
                delta_allocated: delta_alloc,
                old_apparent: old_app,
                new_apparent: new_app,
                delta_apparent: delta_app,
            });
        }
    }
    entries.sort_unstable_by(|a, b| {
        b.delta_allocated
            .abs()
            .cmp(&a.delta_allocated.abs())
            .then_with(|| a.path.cmp(&b.path))
    });
    ScanDiff {
        total_old_allocated,
        total_new_allocated,
        total_delta_allocated: total_new_allocated as i64 - total_old_allocated as i64,
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_detects_growth_shrink_and_removal() {
        let sizes = |entries: &[(&str, u64)]| -> HashMap<String, (u64, u64)> {
            entries
                .iter()
                .map(|&(path, size)| (path.to_string(), (size, size)))
                .collect()
        };
        let old = sizes(&[
            ("/data/cache", 4096),
            ("/data/old", 1024),
            ("/data/same", 1),
        ]);
        let new = sizes(&[("/data/cache", 12288), ("/data/same", 1)]);

        let diff = diff_maps(&old, &new, 5121, 12289);
        assert_eq!(diff.total_delta_allocated, 7168);
        let deltas: Vec<(&str, i64)> = diff
            .entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.delta_allocated))
            .collect();
        assert_eq!(deltas, [("/data/cache", 8192), ("/data/old", -1024)]);
    }
}

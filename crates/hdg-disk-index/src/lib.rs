//! Persistance de hdg-disk : instantanés compressés `zstd`, état système `/var/lib/hdg-disk` et historique `redb`.

pub mod history;
pub mod snapshot;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;
use hdg_disk_core::{ScanTree, xdg_dir};
use hdg_disk_sources::{AttributionReport, PacmanDb, pacman::DEFAULT_PACMAN_LOCAL_DIR};

pub use history::{
    GrowthSummary, HistoryStore, OwnerDiff, OwnerSeries, ScanRecord, TimeSeriesPoint,
};
pub use snapshot::{
    ObservedCreator, UNKNOWN_UID, load_attribution_cache, load_observed_creators_file,
    load_pacman_cache, load_snapshot, save_attribution_cache, save_observed_creators,
    save_pacman_cache, save_snapshot,
};

/// Répertoire d'état système partagé (écrit par root/hook/helper, lisible par tous).
pub const SYSTEM_STATE_DIR: &str = "/var/lib/hdg-disk";

/// Profondeur des dossiers comparés d'un scan à l'autre.
const HISTORY_DEPTH: usize = 4;

/// Emplacements standards des fichiers d'index hdg-disk.
#[derive(Debug, Clone)]
pub struct IndexPaths {
    pub base_dir: PathBuf,
    pub snapshots_dir: PathBuf,
    pub history_db_path: PathBuf,
    pub pacman_cache_path: PathBuf,
    pub system_pacman_cache_path: PathBuf,
    pub system_observed_path: PathBuf,
}

impl IndexPaths {
    pub fn default_user() -> Self {
        Self::from_base(xdg_dir("XDG_DATA_HOME", ".local/share").join("hdg-disk"))
    }

    pub fn from_base(base_dir: PathBuf) -> Self {
        let sys_dir = PathBuf::from(SYSTEM_STATE_DIR);
        Self {
            snapshots_dir: base_dir.join("snapshots"),
            history_db_path: base_dir.join("history.redb"),
            pacman_cache_path: base_dir.join("pacman-db.zst"),
            system_pacman_cache_path: sys_dir.join("pacman-db.zst"),
            system_observed_path: sys_dir.join("observed.zst"),
            base_dir,
        }
    }

    /// Chemin déterministe de l'instantané pour une racine scannée.
    pub fn snapshot_path_for(&self, root: &Path) -> PathBuf {
        let hash = fnv1a_64(root.to_string_lossy().as_bytes());
        self.snapshots_dir.join(format!("{hash:016x}.zst"))
    }

    /// Chemin du cache d'attribution pour une racine scannée.
    pub fn attribution_path_for(&self, root: &Path) -> PathBuf {
        let hash = fnv1a_64(root.to_string_lossy().as_bytes());
        self.snapshots_dir.join(format!("{hash:016x}.attr.zst"))
    }

    /// Enregistre un scan attribué : instantané, cache d'attribution et historique.
    pub fn save_scan(&self, tree: &ScanTree, report: &AttributionReport) -> Result<()> {
        save_snapshot(tree, &self.snapshot_path_for(&tree.root_path))?;
        save_attribution_cache(report, &self.attribution_path_for(&tree.root_path))?;
        HistoryStore::open(&self.history_db_path)?.record_scan(tree, report, HISTORY_DEPTH)?;
        Ok(())
    }
}

/// Charge la base pacman en préférant le cache système `/var/lib/hdg-disk/pacman-db.zst`
/// puis le cache utilisateur, tout en invalidant automatiquement tout cache plus ancien
/// que `/var/lib/pacman/local`.
pub fn load_pacman_db_smart(paths: &IndexPaths) -> PacmanDb {
    load_pacman_db_smart_from(
        Path::new(DEFAULT_PACMAN_LOCAL_DIR),
        &paths.system_pacman_cache_path,
        &paths.pacman_cache_path,
        unsafe { libc::geteuid() } == 0,
    )
}

pub fn load_pacman_db_smart_from(
    pacman_local_dir: &Path,
    system_cache: &Path,
    user_cache: &Path,
    is_root: bool,
) -> PacmanDb {
    let local_mtime = fs::metadata(pacman_local_dir)
        .and_then(|m| m.modified())
        .ok();

    if is_cache_fresh(system_cache, local_mtime)
        && let Ok(db) = load_pacman_cache(system_cache)
    {
        return db;
    }

    if is_cache_fresh(user_cache, local_mtime)
        && let Ok(db) = load_pacman_cache(user_cache)
    {
        return db;
    }

    let db = PacmanDb::load_from(pacman_local_dir);
    if !db.is_empty() {
        let target = if is_root { system_cache } else { user_cache };
        let _ = save_pacman_cache(&db, target);
    }
    db
}

fn is_cache_fresh(cache_path: &Path, source_mtime: Option<SystemTime>) -> bool {
    let Ok(cache_mtime) = fs::metadata(cache_path).and_then(|m| m.modified()) else {
        return false;
    };
    match source_mtime {
        Some(src) => cache_mtime >= src,
        None => true,
    }
}

/// Restreint les créateurs observés à ce que l'utilisateur `uid` peut consulter : ses propres
/// fichiers et ceux créés par root hors de `/home`. Root voit tout.
pub fn visible_creators(
    creators: HashMap<String, ObservedCreator>,
    uid: u32,
) -> HashMap<String, String> {
    creators
        .into_iter()
        .filter(|(path, entry)| {
            uid == 0 || entry.uid == uid || (entry.uid == 0 && !path.starts_with("/home/"))
        })
        .map(|(path, entry)| (path, entry.owner))
        .collect()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn stale_pacman_cache_is_invalidated_automatically() {
        let tmp = tempfile::tempdir().unwrap();
        let pacman_dir = tmp.path().join("pacman_local");
        let sys_cache = tmp.path().join("sys/pacman-db.zst");
        let user_cache = tmp.path().join("user/pacman-db.zst");

        fs::create_dir_all(pacman_dir.join("pkg1-1.0-1")).unwrap();
        fs::write(
            pacman_dir.join("pkg1-1.0-1/desc"),
            "%NAME%\npkg1\n%VERSION%\n1.0-1\n",
        )
        .unwrap();

        let db1 = load_pacman_db_smart_from(&pacman_dir, &sys_cache, &user_cache, false);
        assert_eq!(db1.packages.len(), 1);
        assert!(user_cache.exists());

        // Simuler une transaction pacman ultérieure mettant à jour le répertoire local.
        sleep(Duration::from_millis(50));
        fs::create_dir_all(pacman_dir.join("pkg2-1.0-1")).unwrap();
        fs::write(
            pacman_dir.join("pkg2-1.0-1/desc"),
            "%NAME%\npkg2\n%VERSION%\n1.0-1\n",
        )
        .unwrap();
        // Toucher le dossier parent pour mettre à jour son mtime de manière certaine
        let marker = pacman_dir.join(".touch");
        fs::write(&marker, b"").unwrap();
        fs::remove_file(&marker).unwrap();

        let db2 = load_pacman_db_smart_from(&pacman_dir, &sys_cache, &user_cache, false);
        assert_eq!(
            db2.packages.len(),
            2,
            "le cache obsolète aurait dû être invalidé"
        );
    }

    #[test]
    fn creators_of_other_users_are_hidden() {
        let entry = |uid, owner: &str| ObservedCreator {
            uid,
            owner: owner.into(),
        };
        let all = HashMap::from([
            ("/home/a/f".to_string(), entry(1000, "curl")),
            ("/home/b/f".to_string(), entry(1001, "wget")),
            ("/home/b/g".to_string(), entry(0, "sudo")),
            ("/home/b/h".to_string(), entry(UNKNOWN_UID, "pid:7")),
            ("/var/log/x".to_string(), entry(0, "systemd")),
        ]);

        let mut seen: Vec<String> = visible_creators(all.clone(), 1000).into_keys().collect();
        seen.sort();
        assert_eq!(seen, ["/home/a/f", "/var/log/x"]);
        assert_eq!(visible_creators(all, 0).len(), 5);
    }
}

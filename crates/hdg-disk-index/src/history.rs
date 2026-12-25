//! Base historique embarquée `redb` : scans, agrégats par répertoire et propriétaires.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use hdg_disk_core::{NodeId, ScanDiff, ScanTree, diff_maps};
use hdg_disk_sources::{AttributionReport, OwnerLayer};
use redb::{CompactionMode, Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

const SCANS_TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("scans");
const DIR_HISTORY_TABLE: TableDefinition<(u64, &str), (u64, u64)> =
    TableDefinition::new("dir_history");
/// Clé `(scan, couche, nom)` : deux couches peuvent porter le même nom.
const OWNER_HISTORY_TABLE: TableDefinition<(u64, u8, &str), (u64, u64)> =
    TableDefinition::new("owner_history");

const ORPHAN_NAME: &str = "Orphelin";
const DAY: i64 = 24 * 3600;
/// Scans récents toujours conservés, quel que soit leur âge.
const RECENT_SCANS: usize = 5;
/// Taille sous laquelle compacter la base ne vaut pas l'attente.
const COMPACT_MIN_BYTES: u64 = 16 * 1024 * 1024;

/// Propriétaire dans la base : couche encodée et nom.
type OwnerKey = (u8, String);
type OwnerSizes = HashMap<OwnerKey, (u64, u64)>;

/// Métadonnées d'un scan historisé.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanRecord {
    pub scan_id: u64,
    pub timestamp: i64,
    pub root_path: String,
    pub total_allocated: u64,
    pub total_apparent: u64,
    pub duration_ms: u64,
}

/// Évolution d'un programme/propriétaire entre deux scans.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerDiff {
    pub owner: String,
    pub layer: OwnerLayer,
    pub old_allocated: u64,
    pub new_allocated: u64,
    pub delta_allocated: i64,
}

/// Synthèse de croissance entre deux scans.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrowthSummary {
    pub dir_diff: ScanDiff,
    pub owner_diffs: Vec<OwnerDiff>,
}

/// Point horodaté `(timestamp_unix, allocated_bytes)`.
pub type TimeSeriesPoint = (i64, u64);

/// Série temporelle nommée pour un propriétaire.
pub type OwnerSeries = (String, Vec<TimeSeriesPoint>);

/// Store transactionnel `redb`.
pub struct HistoryStore {
    db: Database,
    path: PathBuf,
}

impl HistoryStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("création répertoire {}", parent.display()))?;
        }
        let db = Database::create(path)
            .with_context(|| format!("ouverture base redb {}", path.display()))?;
        // La base liste des chemins personnels, comme les instantanés.
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        if db.begin_read()?.open_table(OWNER_HISTORY_TABLE).is_err() {
            init_schema(&db)?;
        }
        Ok(Self {
            db,
            path: path.to_path_buf(),
        })
    }

    /// Enregistre un scan et son attribution, puis applique la rétention. Retourne `scan_id`.
    pub fn record_scan(
        &mut self,
        tree: &ScanTree,
        report: &AttributionReport,
        max_depth: usize,
    ) -> Result<u64> {
        let dir_summary = tree.summary_at_depth(max_depth);
        let root_node = tree.get(NodeId::ROOT).copied();
        let total_alloc = root_node.map(|n| n.allocated_bytes).unwrap_or(0);
        let total_app = root_node.map(|n| n.apparent_bytes).unwrap_or(0);

        let write_txn = self.db.begin_write()?;
        let scan_id = {
            let mut scans = write_txn.open_table(SCANS_TABLE)?;
            let next_id = scans.last()?.map(|(k, _)| k.value() + 1).unwrap_or(1);

            let record = ScanRecord {
                scan_id: next_id,
                timestamp: tree.scanned_at,
                root_path: tree.root_path.to_string_lossy().into_owned(),
                total_allocated: total_alloc,
                total_apparent: total_app,
                duration_ms: tree.scan_duration_ms,
            };
            let encoded = postcard::to_stdvec(&record)?;
            scans.insert(next_id, encoded.as_slice())?;

            let mut dirs = write_txn.open_table(DIR_HISTORY_TABLE)?;
            for (path, (alloc, app)) in &dir_summary {
                dirs.insert((next_id, path.as_str()), (*alloc, *app))?;
            }

            let mut owners = write_txn.open_table(OWNER_HISTORY_TABLE)?;
            for prog in &report.programs {
                owners.insert(
                    (next_id, layer_code(prog.layer), prog.name.as_str()),
                    (prog.allocated_bytes, prog.apparent_bytes),
                )?;
            }
            if report.orphan_bytes > 0 {
                owners.insert(
                    (next_id, layer_code(OwnerLayer::Orphan), ORPHAN_NAME),
                    (report.orphan_bytes, report.orphan_apparent_bytes),
                )?;
            }

            next_id
        };
        write_txn.commit()?;

        self.prune(&tree.root_path)?;
        self.compact_if_sparse()?;
        Ok(scan_id)
    }

    /// Liste les scans enregistrés (les plus récents en dernier).
    pub fn list_scans(&self, root_filter: Option<&Path>) -> Result<Vec<ScanRecord>> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(SCANS_TABLE)?;
        let filter_str = root_filter.map(|p| p.to_string_lossy().into_owned());
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let rec: ScanRecord = postcard::from_bytes(val.value())?;
            if let Some(ref f) = filter_str
                && &rec.root_path != f
            {
                continue;
            }
            out.push(rec);
        }
        Ok(out)
    }

    /// Calcule la croissance entre `old_scan_id` et `new_scan_id`.
    pub fn growth_between(&self, old_scan_id: u64, new_scan_id: u64) -> Result<GrowthSummary> {
        let read_txn = self.db.begin_read()?;
        let scans = read_txn.open_table(SCANS_TABLE)?;
        let old_rec: ScanRecord = scans
            .get(old_scan_id)?
            .map(|v| postcard::from_bytes(v.value()))
            .transpose()?
            .context("ancien scan introuvable")?;
        let new_rec: ScanRecord = scans
            .get(new_scan_id)?
            .map(|v| postcard::from_bytes(v.value()))
            .transpose()?
            .context("nouveau scan introuvable")?;

        let dir_table = read_txn.open_table(DIR_HISTORY_TABLE)?;
        let old_dirs = load_scan_map(&dir_table, old_scan_id)?;
        let new_dirs = load_scan_map(&dir_table, new_scan_id)?;
        let dir_diff = diff_maps(
            &old_dirs,
            &new_dirs,
            old_rec.total_allocated,
            new_rec.total_allocated,
        );

        let owner_table = read_txn.open_table(OWNER_HISTORY_TABLE)?;
        let old_owners = load_owners(&owner_table, old_scan_id)?;
        let new_owners = load_owners(&owner_table, new_scan_id)?;

        let keys: BTreeSet<&OwnerKey> = old_owners.keys().chain(new_owners.keys()).collect();
        let mut owner_diffs = Vec::new();
        for key in keys {
            let old_alloc = old_owners.get(key).map(|v| v.0).unwrap_or(0);
            let new_alloc = new_owners.get(key).map(|v| v.0).unwrap_or(0);
            let delta = new_alloc as i64 - old_alloc as i64;
            if delta != 0 {
                owner_diffs.push(OwnerDiff {
                    owner: key.1.clone(),
                    layer: layer_from_code(key.0)?,
                    old_allocated: old_alloc,
                    new_allocated: new_alloc,
                    delta_allocated: delta,
                });
            }
        }
        owner_diffs.sort_unstable_by_key(|d| std::cmp::Reverse(d.delta_allocated.abs()));

        Ok(GrowthSummary {
            dir_diff,
            owner_diffs,
        })
    }

    /// Compare le dernier scan avec l'avant-dernier pour `root`.
    pub fn growth_since_previous(
        &self,
        root: &Path,
    ) -> Result<Option<(ScanRecord, ScanRecord, GrowthSummary)>> {
        let scans = self.list_scans(Some(root))?;
        if scans.len() < 2 {
            return Ok(None);
        }
        let old = scans[scans.len() - 2].clone();
        let new = scans[scans.len() - 1].clone();
        let summary = self.growth_between(old.scan_id, new.scan_id)?;
        Ok(Some((old, new, summary)))
    }

    /// Séries temporelles des `limit` plus gros propriétaires actuels.
    ///
    /// Un nom porté par plusieurs couches est suivi du libellé de la sienne.
    pub fn top_owners_timeseries(
        &self,
        root: Option<&Path>,
        limit: usize,
    ) -> Result<Vec<OwnerSeries>> {
        let scans = self.list_scans(root)?;
        let Some(latest) = scans.last() else {
            return Ok(Vec::new());
        };
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(OWNER_HISTORY_TABLE)?;

        let mut ranked: Vec<(OwnerKey, u64)> = load_owners(&table, latest.scan_id)?
            .into_iter()
            .map(|(key, (alloc, _))| (key, alloc))
            .collect();
        ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let homonyms = homonyms(ranked.iter().map(|((_, name), _)| name.as_str()));
        ranked.truncate(limit);

        let mut series = Vec::with_capacity(ranked.len());
        for ((layer, name), _) in &ranked {
            let mut points = Vec::with_capacity(scans.len());
            for scan in &scans {
                let bytes = table
                    .get((scan.scan_id, *layer, name.as_str()))?
                    .map_or(0, |sizes| sizes.value().0);
                points.push((scan.timestamp, bytes));
            }
            let label = if homonyms.contains(name) {
                format!("{name} ({})", layer_from_code(*layer)?.label_fr())
            } else {
                name.clone()
            };
            series.push((label, points));
        }
        Ok(series)
    }

    /// Supprime les scans de `root` que la rétention ne garde pas.
    fn prune(&self, root: &Path) -> Result<()> {
        let scans = self.list_scans(Some(root))?;
        let timestamps: Vec<i64> = scans.iter().map(|scan| scan.timestamp).collect();
        let expired: Vec<u64> = scans
            .iter()
            .zip(retained_scans(&timestamps))
            .filter(|(_, keep)| !keep)
            .map(|(scan, _)| scan.scan_id)
            .collect();
        if expired.is_empty() {
            return Ok(());
        }

        let write_txn = self.db.begin_write()?;
        {
            let mut scan_tbl = write_txn.open_table(SCANS_TABLE)?;
            let mut dir_tbl = write_txn.open_table(DIR_HISTORY_TABLE)?;
            let mut owner_tbl = write_txn.open_table(OWNER_HISTORY_TABLE)?;
            for &id in &expired {
                scan_tbl.remove(id)?;
                dir_tbl.retain_in((id, "")..(id + 1, ""), |_, _| false)?;
                owner_tbl.retain_in((id, 0, "")..(id + 1, 0, ""), |_, _| false)?;
            }
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Rend au système l'espace d'une base majoritairement vide.
    ///
    /// `redb` réutilise les pages libérées : en régime établi, compacter à chaque scan est inutile.
    fn compact_if_sparse(&mut self) -> Result<()> {
        let write_txn = self.db.begin_write()?;
        let stats = write_txn.stats()?;
        write_txn.abort()?;
        let used_bytes = stats.allocated_pages() * stats.page_size() as u64;
        let file_bytes = fs::metadata(&self.path)?.len();
        if file_bytes > COMPACT_MIN_BYTES && file_bytes > 2 * used_bytes {
            self.db.compact(CompactionMode::Balanced)?;
        }
        Ok(())
    }
}

fn init_schema(db: &Database) -> Result<()> {
    let write_txn = db.begin_write()?;
    write_txn.open_table(SCANS_TABLE)?;
    write_txn.open_table(DIR_HISTORY_TABLE)?;
    write_txn.open_table(OWNER_HISTORY_TABLE)?;
    write_txn.commit()?;
    Ok(())
}

/// Code stable d'une couche en base : ne jamais réattribuer une valeur.
fn layer_code(layer: OwnerLayer) -> u8 {
    match layer {
        OwnerLayer::Pacman => 1,
        OwnerLayer::KnownSource => 2,
        OwnerLayer::ProjectMarker => 3,
        OwnerLayer::Xdg => 4,
        OwnerLayer::Observed => 5,
        OwnerLayer::Orphan => 6,
    }
}

fn layer_from_code(code: u8) -> Result<OwnerLayer> {
    [
        OwnerLayer::Pacman,
        OwnerLayer::KnownSource,
        OwnerLayer::ProjectMarker,
        OwnerLayer::Xdg,
        OwnerLayer::Observed,
        OwnerLayer::Orphan,
    ]
    .into_iter()
    .find(|&layer| layer_code(layer) == code)
    .with_context(|| format!("couche inconnue en base : {code}"))
}

/// Scans à garder parmi ceux d'une racine, du plus ancien au plus récent.
///
/// Les `RECENT_SCANS` derniers, puis le plus récent de chaque jour sur une semaine, de chaque
/// semaine sur huit et de chaque mois sur un an : une trentaine au plus.
fn retained_scans(timestamps: &[i64]) -> Vec<bool> {
    let Some(&latest) = timestamps.last() else {
        return Vec::new();
    };
    let mut periods = HashSet::new();
    let mut keep: Vec<bool> = timestamps
        .iter()
        .rev()
        .enumerate()
        .map(|(rank, &timestamp)| {
            let is_recent = rank < RECENT_SCANS;
            let period = match latest - timestamp {
                age if age < 7 * DAY => DAY,
                age if age < 56 * DAY => 7 * DAY,
                age if age < 365 * DAY => 30 * DAY,
                _ => return is_recent,
            };
            periods.insert((period, timestamp.div_euclid(period))) || is_recent
        })
        .collect();
    keep.reverse();
    keep
}

fn load_owners(
    table: &impl ReadableTable<(u64, u8, &'static str), (u64, u64)>,
    scan_id: u64,
) -> Result<OwnerSizes> {
    let mut owners = HashMap::new();
    for entry in table.range((scan_id, 0, "")..(scan_id + 1, 0, ""))? {
        let (key, sizes) = entry?;
        let (_, layer, name) = key.value();
        owners.insert((layer, name.to_string()), sizes.value());
    }
    Ok(owners)
}

/// Noms présents plusieurs fois.
fn homonyms<'a>(names: impl Iterator<Item = &'a str>) -> HashSet<String> {
    let mut seen = HashSet::new();
    names
        .filter(|name| !seen.insert(*name))
        .map(str::to_owned)
        .collect()
}

fn load_scan_map<T>(table: &T, scan_id: u64) -> Result<HashMap<String, (u64, u64)>>
where
    T: ReadableTable<(u64, &'static str), (u64, u64)>,
{
    let mut map = HashMap::new();
    let start = (scan_id, "");
    let end = (scan_id + 1, "");
    for entry in table.range(start..end)? {
        let (k, v) = entry?;
        let (_, path) = k.value();
        map.insert(path.to_string(), v.value());
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hdg_disk_core::{Confidence, FileKind};
    use hdg_disk_sources::ProgramUsage;

    fn tree(root: &str, timestamp: i64, size: u64) -> ScanTree {
        let mut tree = ScanTree::new(PathBuf::from(root));
        tree.scanned_at = timestamp;
        let root = tree.add_root(0, 0, timestamp);
        let dir = tree.add_child(root, b"target", FileKind::Directory, 0, 0, timestamp);
        tree.add_child(dir, b"a.rlib", FileKind::File, size, size, timestamp);
        tree.aggregate_bottom_up();
        tree
    }

    fn report(programs: &[(&str, OwnerLayer, u64)]) -> AttributionReport {
        AttributionReport {
            programs: programs
                .iter()
                .map(|&(name, layer, size)| ProgramUsage {
                    owner_id: 0,
                    name: name.to_string(),
                    layer,
                    confidence: Confidence::Certain,
                    allocated_bytes: size,
                    apparent_bytes: size,
                    entry_count: 1,
                    top_paths: vec![],
                })
                .collect(),
            total_allocated_bytes: programs.iter().map(|(_, _, size)| size).sum(),
            ..Default::default()
        }
    }

    #[test]
    fn records_scans_and_computes_growth() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = HistoryStore::open(&tmp.path().join("history.redb")).unwrap();
        for (timestamp, size) in [(1000, 4096), (2000, 20480)] {
            let cargo = report(&[("cargo", OwnerLayer::KnownSource, size)]);
            store
                .record_scan(&tree("/data", timestamp, size), &cargo, 3)
                .unwrap();
        }

        let (_, _, growth) = store
            .growth_since_previous(Path::new("/data"))
            .unwrap()
            .unwrap();
        assert_eq!(growth.dir_diff.total_delta_allocated, 16384);
        assert_eq!(growth.owner_diffs[0].owner, "cargo");
        assert_eq!(growth.owner_diffs[0].delta_allocated, 16384);

        let series = store
            .top_owners_timeseries(Some(Path::new("/data")), 1)
            .unwrap();
        assert_eq!(
            series,
            [("cargo".to_string(), vec![(1000, 4096), (2000, 20480)])]
        );
    }

    #[test]
    fn homonyms_of_different_layers_are_kept_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = HistoryStore::open(&tmp.path().join("history.redb")).unwrap();
        for (timestamp, xdg) in [(1000, 100), (2000, 150)] {
            let firefox = report(&[
                ("firefox", OwnerLayer::Pacman, 200),
                ("firefox", OwnerLayer::Xdg, xdg),
            ]);
            store
                .record_scan(&tree("/", timestamp, 1), &firefox, 3)
                .unwrap();
        }

        let diffs = store.growth_between(1, 2).unwrap().owner_diffs;
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].layer, OwnerLayer::Xdg);
        assert_eq!(diffs[0].delta_allocated, 50);

        let series = store.top_owners_timeseries(None, 6).unwrap();
        assert_eq!(series[0].0, "firefox (Paquet pacman)");
        assert_eq!(series[1].1, [(1000, 100), (2000, 150)]);
    }

    #[test]
    fn retention_thins_out_old_scans() {
        // Quatre scans par jour pendant 400 jours.
        let timestamps: Vec<i64> = (0..1600).map(|i| i * DAY / 4).collect();
        let keep = retained_scans(&timestamps);
        let kept: Vec<i64> = timestamps
            .iter()
            .zip(&keep)
            .filter(|(_, keep)| **keep)
            .map(|(timestamp, _)| *timestamp)
            .collect();

        assert!(keep[1595..].iter().all(|keep| *keep));
        assert!((20..=35).contains(&kept.len()), "{} scans", kept.len());
        assert!(timestamps[1599] - kept[0] > 300 * DAY);
        // Appliquer la rétention à son propre résultat ne supprime rien de plus.
        assert!(retained_scans(&kept).iter().all(|keep| *keep));
    }

    #[test]
    fn retention_is_applied_per_root() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = HistoryStore::open(&tmp.path().join("history.redb")).unwrap();
        let empty = report(&[]);
        store.record_scan(&tree("/a", 0, 1), &empty, 3).unwrap();
        for i in 0..12 {
            store
                .record_scan(&tree("/b", 100 + i, 1), &empty, 3)
                .unwrap();
        }
        assert_eq!(store.list_scans(Some(Path::new("/a"))).unwrap().len(), 1);
        assert_eq!(store.list_scans(Some(Path::new("/b"))).unwrap().len(), 5);
    }
}

//! Sérialisation binaire (`postcard`) compressée `zstd` avec en-tête versionné et `fsync`.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, Result, bail};
use hdg_disk_core::ScanTree;
use hdg_disk_sources::{AttributionReport, PacmanDb};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const ZSTD_LEVEL: i32 = 3;
const MAGIC: &[u8; 4] = b"HDGD";
/// Versions de format, indépendantes par type de fichier : incrémenter celle dont la structure change.
const SNAPSHOT_VERSION: u32 = 1;
const ATTRIBUTION_VERSION: u32 = 1;
const PACMAN_CACHE_VERSION: u32 = 2;
const OBSERVED_VERSION: u32 = 1;

/// Lisible par tous : état système partagé sans donnée personnelle.
const MODE_PUBLIC: u32 = 0o644;
/// Réservé au propriétaire : contient des chemins de fichiers utilisateur.
const MODE_PRIVATE: u32 = 0o600;

/// UID enregistré quand le processus auteur s'est terminé avant d'être identifié.
pub const UNKNOWN_UID: u32 = u32::MAX;

/// Créateur observé par fanotify (stocké dans `/var/lib/hdg-disk/observed.zst`, réservé à root).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedCreator {
    pub uid: u32,
    pub owner: String,
}

fn save_compressed<T: Serialize>(value: &T, path: &Path, version: u32, mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("création répertoire {}", parent.display()))?;
    }
    let encoded = postcard::to_stdvec(value).context("sérialisation postcard")?;
    let compressed =
        zstd::stream::encode_all(encoded.as_slice(), ZSTD_LEVEL).context("compression zstd")?;

    let tmp_path = path.with_extension("tmp");
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp_path)
            .with_context(|| format!("écriture temporaire {}", tmp_path.display()))?;
        // `mode` ne s'applique qu'à la création et subit l'umask : fixer les droits avant d'écrire.
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.write_all(MAGIC)?;
        f.write_all(&version.to_le_bytes())?;
        f.write_all(&compressed)?;
        f.sync_all()
            .with_context(|| format!("fsync {}", tmp_path.display()))?;
    }

    fs::rename(&tmp_path, path)
        .with_context(|| format!("remplacement atomique {}", path.display()))?;
    if let Some(parent) = path.parent()
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn load_compressed<T: DeserializeOwned>(path: &Path, expected_version: u32) -> Result<T> {
    let raw = fs::read(path).with_context(|| format!("lecture {}", path.display()))?;
    if raw.len() < 8 || &raw[0..4] != MAGIC {
        bail!("en-tête hdg-disk invalide dans {}", path.display());
    }
    let version = u32::from_le_bytes(raw[4..8].try_into().expect("4 octets"));
    if version != expected_version {
        bail!(
            "version de format non supportée ({version} != {expected_version}) dans {}",
            path.display()
        );
    }
    let decoded = zstd::stream::decode_all(&raw[8..]).context("décompression zstd")?;
    postcard::from_bytes(&decoded).context("désérialisation postcard")
}

pub fn save_snapshot(tree: &ScanTree, path: &Path) -> Result<()> {
    save_compressed(tree, path, SNAPSHOT_VERSION, MODE_PRIVATE)
}

pub fn load_snapshot(path: &Path) -> Result<ScanTree> {
    load_compressed(path, SNAPSHOT_VERSION)
}

pub fn save_attribution_cache(report: &AttributionReport, path: &Path) -> Result<()> {
    save_compressed(report, path, ATTRIBUTION_VERSION, MODE_PRIVATE)
}

pub fn load_attribution_cache(path: &Path) -> Result<AttributionReport> {
    load_compressed(path, ATTRIBUTION_VERSION)
}

pub fn save_pacman_cache(db: &PacmanDb, path: &Path) -> Result<()> {
    save_compressed(db, path, PACMAN_CACHE_VERSION, MODE_PUBLIC)
}

pub fn load_pacman_cache(path: &Path) -> Result<PacmanDb> {
    load_compressed(path, PACMAN_CACHE_VERSION)
}

pub fn save_observed_creators(
    creators: &HashMap<String, ObservedCreator>,
    path: &Path,
) -> Result<()> {
    save_compressed(creators, path, OBSERVED_VERSION, MODE_PRIVATE)
}

pub fn load_observed_creators_file(path: &Path) -> Result<HashMap<String, ObservedCreator>> {
    load_compressed(path, OBSERVED_VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hdg_disk_core::{FileKind, NodeId};
    use std::path::PathBuf;
    use std::time::Instant;

    #[test]
    fn snapshot_roundtrip_is_fast_and_lossless() {
        let tmp = tempfile::tempdir().unwrap();
        let snap_path = tmp.path().join("snapshots/root.hdg-disk.zst");

        let mut tree = ScanTree::new(PathBuf::from("/"));
        let root = tree.add_root(4096, 4096, 100);
        for i in 0..5000u64 {
            let name = format!("file_{i:04}.bin");
            tree.add_child(root, name.as_bytes(), FileKind::File, 4096, 4096, 100);
        }
        tree.aggregate_bottom_up();

        save_snapshot(&tree, &snap_path).unwrap();

        let t0 = Instant::now();
        let loaded = load_snapshot(&snap_path).unwrap();
        let elapsed_ms = t0.elapsed().as_millis();

        assert_eq!(loaded.nodes.len(), tree.nodes.len());
        assert_eq!(
            loaded.get(NodeId::ROOT).unwrap().allocated_bytes,
            tree.get(NodeId::ROOT).unwrap().allocated_bytes
        );
        assert!(elapsed_ms < 300, "rechargement trop lent : {elapsed_ms} ms");
    }

    #[test]
    fn observed_creators_are_private_even_when_replacing_a_public_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("observed.zst");
        for file in [path.clone(), path.with_extension("tmp")] {
            fs::write(&file, b"ancien").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        }

        save_observed_creators(&HashMap::new(), &path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn rejects_invalid_header_or_version() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_magic = tmp.path().join("bad_magic.zst");
        fs::write(&bad_magic, b"NOPE\x01\x00\x00\x00payload").unwrap();
        assert!(load_snapshot(&bad_magic).is_err());

        let bad_ver = tmp.path().join("bad_ver.zst");
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&99u32.to_le_bytes());
        bytes.extend_from_slice(b"payload");
        fs::write(&bad_ver, bytes).unwrap();
        assert!(load_snapshot(&bad_ver).is_err());
    }
}

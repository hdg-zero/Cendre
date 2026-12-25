//! Détection des fichiers supprimés encore ouverts (équivalent `lsof +L1` via `/proc/*/fd`).

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Descripteur pointant vers un fichier supprimé toujours tenu par un processus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenDeletedFile {
    pub pid: u32,
    pub comm: String,
    pub exe: Option<PathBuf>,
    pub path: String,
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
    pub inode: u64,
    pub dev: u64,
}

/// Rapport des fichiers supprimés encore ouverts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenDeletedReport {
    pub files: Vec<OpenDeletedFile>,
    pub total_allocated_bytes: u64,
    pub unreadable_pids: usize,
}

/// Un fichier de tmpfs (memfd, `/dev/shm`) occupe la mémoire, pas le disque.
fn is_in_memory(path: &Path) -> bool {
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    rustix::fs::statfs(path).is_ok_and(|stats| stats.f_type as u64 == TMPFS_MAGIC)
}

/// Scanne `/proc/*/fd` pour recenser les fichiers supprimés encore ouverts.
pub fn scan_open_deleted() -> OpenDeletedReport {
    let mut report = OpenDeletedReport::default();
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();

    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return report;
    };

    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name_str.parse::<u32>() else {
            continue;
        };

        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            report.unreadable_pids += 1;
            continue;
        };

        let comm = fs::read_to_string(entry.path().join("comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| format!("pid:{pid}"));
        let exe = fs::read_link(entry.path().join("exe")).ok();

        for fd_entry in fds.flatten() {
            let fd_path = fd_entry.path();
            let Ok(target) = fs::read_link(&fd_path) else {
                continue;
            };
            let target_str = target.to_string_lossy();
            let Some(path) = target_str.strip_suffix(" (deleted)") else {
                continue;
            };
            let Ok(meta) = fs::metadata(&fd_path) else {
                continue;
            };
            // `nlink` écarte un fichier bien présent dont le nom se termine par « (deleted) ».
            if !meta.is_file() || meta.nlink() != 0 || is_in_memory(&fd_path) {
                continue;
            }
            let dev = meta.dev();
            let ino = meta.ino();
            if !seen_inodes.insert((dev, ino)) {
                continue;
            }

            let allocated = meta.blocks().saturating_mul(512);
            let apparent = meta.len();
            report.total_allocated_bytes = report.total_allocated_bytes.saturating_add(allocated);
            report.files.push(OpenDeletedFile {
                pid,
                comm: comm.clone(),
                exe: exe.clone(),
                path: path.to_string(),
                allocated_bytes: allocated,
                apparent_bytes: apparent,
                inode: ino,
                dev,
            });
        }
    }

    report
        .files
        .sort_unstable_by_key(|a| std::cmp::Reverse(a.allocated_bytes));
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn detects_unlinked_open_file() {
        // `/var/tmp` est sur disque, contrairement à `/tmp` sur Arch.
        let dir = tempfile::tempdir_in("/var/tmp").unwrap();
        let kept = dir.path().join("present (deleted)");
        let _kept_open = fs::File::create(&kept).unwrap();
        let file_path = dir.path().join("ghost.bin");
        let mut f = fs::File::create(&file_path).unwrap();
        let data = vec![b'x'; 64 * 1024];
        f.write_all(&data).unwrap();
        f.sync_all().unwrap();
        fs::remove_file(&file_path).unwrap();

        let report = scan_open_deleted();
        let found = report
            .files
            .iter()
            .find(|entry| entry.path == file_path.to_string_lossy());
        assert!(
            found.is_some(),
            "le fichier supprimé ouvert doit être détecté"
        );
        assert!(found.unwrap().allocated_bytes >= 64 * 1024);
        assert!(!report.files.iter().any(|f| f.path.ends_with("/present")));
        drop(f);
    }
}

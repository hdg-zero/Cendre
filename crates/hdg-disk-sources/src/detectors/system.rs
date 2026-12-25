//! Détecteurs système : journald, coredump, snapshots btrfs (qgroups), fichiers ouverts supprimés.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use hdg_disk_core::{Confidence, parse_size, scan_open_deleted};

use super::{DetectorContext, SourceCategory, SourceDetailItem, SourceDetector, SourceFinding};

/// 6. Journal systemd (`/var/log/journal`).
pub struct SystemdJournalDetector;

impl SourceDetector for SystemdJournalDetector {
    fn id(&self) -> &'static str {
        "systemd_journal"
    }

    fn detect(&self, ctx: &DetectorContext<'_>) -> Option<SourceFinding> {
        let journal_dir = ctx.sys_path("/var/log/journal");
        let (mut alloc, mut app, denied) = if journal_dir.exists() {
            ctx.measure_path(&journal_dir)
        } else {
            (0, 0, false)
        };

        let mut query_issue = None;
        match ctx.query("journalctl", &["--disk-usage"]) {
            Ok(out) => {
                if let Some(parsed) = parse_journalctl_disk_usage(&out.stdout)
                    && parsed > alloc
                {
                    alloc = parsed;
                    app = parsed;
                }
            }
            Err(issue) => query_issue = issue,
        }

        if alloc == 0 && !denied {
            return None;
        }

        Some(SourceFinding {
            id: self.id().to_string(),
            name: "Journal systemd".to_string(),
            program: "systemd-journald".to_string(),
            category: SourceCategory::System,
            allocated_bytes: alloc,
            apparent_bytes: app,
            paths: if journal_dir.exists() {
                vec![journal_dir.clone()]
            } else {
                Vec::new()
            },
            items: vec![SourceDetailItem {
                label: "/var/log/journal".to_string(),
                path: Some(journal_dir),
                allocated_bytes: alloc,
                apparent_bytes: app,
            }],
            recommended_action: Some("journalctl --vacuum-size=500M".to_string()),
            action_id: Some("journal_vacuum".to_string()),
            confidence: Confidence::Certain,
            requires_root: true,
            notes: Some(query_issue.unwrap_or_else(|| {
                "Plafond durable via SystemMaxUse= dans /etc/systemd/journald.conf".to_string()
            })),
        })
    }
}

/// Parse `"Archived and active journals take up 1.4G in the file system."`
pub fn parse_journalctl_disk_usage(output: &str) -> Option<u64> {
    let idx = output.find("take up ")?;
    let rest = &output[idx + "take up ".len()..];
    let token = rest.split_whitespace().next()?;
    parse_size(token)
}

/// 7. Coredumps systemd (`/var/lib/systemd/coredump`), regroupés par binaire fautif.
pub struct SystemdCoredumpDetector;

impl SourceDetector for SystemdCoredumpDetector {
    fn id(&self) -> &'static str {
        "systemd_coredump"
    }

    fn detect(&self, ctx: &DetectorContext<'_>) -> Option<SourceFinding> {
        let dir = ctx.sys_path("/var/lib/systemd/coredump");
        if !dir.exists() {
            return None;
        }
        let entries = fs::read_dir(&dir).ok()?;
        let mut by_binary: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut total_alloc = 0u64;
        let mut total_app = 0u64;

        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            use std::os::unix::fs::MetadataExt;
            let alloc = meta.blocks().saturating_mul(512);
            let app = meta.len();
            let fname = entry.file_name().to_string_lossy().into_owned();
            let comm = fname
                .strip_prefix("core.")
                .and_then(|s| s.split('.').next())
                .unwrap_or("inconnu")
                .to_string();

            let slot = by_binary.entry(comm).or_insert((0, 0));
            slot.0 = slot.0.saturating_add(alloc);
            slot.1 = slot.1.saturating_add(app);
            total_alloc = total_alloc.saturating_add(alloc);
            total_app = total_app.saturating_add(app);
        }

        if total_alloc == 0 && total_app == 0 {
            return None;
        }

        let mut items: Vec<SourceDetailItem> = by_binary
            .into_iter()
            .map(|(comm, (alloc, app))| SourceDetailItem {
                label: comm,
                path: Some(dir.clone()),
                allocated_bytes: alloc,
                apparent_bytes: app,
            })
            .collect();
        items.sort_unstable_by_key(|i| std::cmp::Reverse(i.allocated_bytes));

        Some(SourceFinding {
            id: self.id().to_string(),
            name: "Coredumps systemd".to_string(),
            program: "systemd-coredump".to_string(),
            category: SourceCategory::System,
            allocated_bytes: total_alloc,
            apparent_bytes: total_app,
            paths: vec![dir],
            items,
            recommended_action: Some("Purge des coredumps > 7 jours".to_string()),
            action_id: Some("coredump_clean".to_string()),
            confidence: Confidence::Certain,
            requires_root: true,
            notes: Some("Regroupés par binaire fautif".to_string()),
        })
    }
}

/// 12. Snapshots btrfs (`/.snapshots`, `/timeshift-btrfs`), mesurés via qgroups exclusifs.
pub struct BtrfsSnapshotsDetector;

/// Tailles d'un sous-volume, lues dans son qgroup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SubvolumeSize {
    referenced: u64,
    exclusive: u64,
}

/// Parse `btrfs qgroup show --raw` : taille par identifiant de sous-volume (qgroups `0/<id>`).
fn parse_qgroups(output: &str) -> HashMap<u64, SubvolumeSize> {
    output
        .lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            let id = columns.next()?.strip_prefix("0/")?.parse().ok()?;
            let referenced = columns.next()?.parse().ok()?;
            let exclusive = columns.next()?.parse().ok()?;
            Some((
                id,
                SubvolumeSize {
                    referenced,
                    exclusive,
                },
            ))
        })
        .collect()
}

/// Parse `btrfs subvolume list -s` : identifiant et chemin de chaque instantané.
fn parse_snapshots(output: &str) -> Vec<(u64, String)> {
    output
        .lines()
        .filter_map(|line| {
            let id = line.strip_prefix("ID ")?.split_whitespace().next()?;
            let (_, path) = line.split_once(" path ")?;
            Some((id.parse().ok()?, path.to_string()))
        })
        .collect()
}

/// Instantanés et leur taille exclusive : celle que leur suppression libérerait au moins.
///
/// Le système courant a lui aussi un qgroup : seuls les sous-volumes marqués comme instantanés
/// comptent.
fn measure_snapshots(ctx: &DetectorContext<'_>) -> Result<Vec<SourceDetailItem>, Option<String>> {
    let root = ctx.root.to_string_lossy();
    let sizes = parse_qgroups(
        &ctx.query("btrfs", &["qgroup", "show", "--raw", &root])?
            .stdout,
    );
    let snapshots = parse_snapshots(
        &ctx.query("btrfs", &["subvolume", "list", "-s", &root])?
            .stdout,
    );
    let mut items: Vec<SourceDetailItem> = snapshots
        .into_iter()
        .filter_map(|(id, path)| {
            let size = sizes.get(&id)?;
            Some(SourceDetailItem {
                label: path,
                path: None,
                allocated_bytes: size.exclusive,
                apparent_bytes: size.referenced,
            })
        })
        .collect();
    items.sort_unstable_by_key(|item| std::cmp::Reverse(item.allocated_bytes));
    Ok(items)
}

impl SourceDetector for BtrfsSnapshotsDetector {
    fn id(&self) -> &'static str {
        "btrfs_snapshots"
    }

    fn detect(&self, ctx: &DetectorContext<'_>) -> Option<SourceFinding> {
        let candidates = [
            ("snapper", ctx.sys_path("/.snapshots")),
            ("timeshift-btrfs", ctx.sys_path("/timeshift-btrfs")),
        ];

        let mut existing_paths: Vec<(&str, PathBuf)> = Vec::new();
        for (label, p) in candidates {
            if p.exists() {
                existing_paths.push((label, p));
            }
        }
        if existing_paths.is_empty() {
            return None;
        }

        let (mut items, query_issue) = match measure_snapshots(ctx) {
            Ok(items) => (items, None),
            Err(issue) => (Vec::new(), issue),
        };
        let measured_by_qgroups = !items.is_empty();

        let paths: Vec<PathBuf> = existing_paths.iter().map(|(_, p)| p.clone()).collect();
        if items.is_empty() {
            for (label, p) in &existing_paths {
                let (alloc, app, _) = ctx.measure_path(p);
                items.push(SourceDetailItem {
                    label: (*label).to_string(),
                    path: Some(p.clone()),
                    allocated_bytes: alloc,
                    apparent_bytes: app,
                });
            }
        }
        let total = |size: fn(&SourceDetailItem) -> u64| items.iter().map(size).sum::<u64>();

        Some(SourceFinding {
            id: self.id().to_string(),
            name: "Snapshots btrfs".to_string(),
            program: "snapper / timeshift".to_string(),
            category: SourceCategory::System,
            allocated_bytes: total(|item| item.allocated_bytes),
            apparent_bytes: total(|item| item.apparent_bytes),
            paths,
            items,
            recommended_action: Some("snapper cleanup number".to_string()),
            action_id: Some("snapper_delete_old".to_string()),
            confidence: Confidence::Certain,
            requires_root: true,
            notes: Some(if measured_by_qgroups {
                "Taille exclusive : l'espace que leur suppression libérerait au moins".to_string()
            } else {
                let reason = query_issue.map_or(String::new(), |issue| format!(" ({issue})"));
                format!(
                    "Taille exclusive indisponible{reason} : droits root et `btrfs quota enable` nécessaires, ou `btrfs filesystem du`"
                )
            }),
        })
    }
}

/// 16. Fichiers supprimés encore ouverts (`lsof +L1` via `/proc/*/fd`).
pub struct OpenDeletedDetector;

impl SourceDetector for OpenDeletedDetector {
    fn id(&self) -> &'static str {
        "open_deleted"
    }

    fn detect(&self, ctx: &DetectorContext<'_>) -> Option<SourceFinding> {
        if !ctx.include_open_deleted {
            return None;
        }
        let report = scan_open_deleted();
        if report.files.is_empty() {
            return None;
        }

        let items = report
            .files
            .iter()
            .take(50)
            .map(|f| SourceDetailItem {
                label: format!("{} (PID {}) — {}", f.comm, f.pid, f.path),
                path: Some(PathBuf::from(&f.path)),
                allocated_bytes: f.allocated_bytes,
                apparent_bytes: f.apparent_bytes,
            })
            .collect();

        Some(SourceFinding {
            id: self.id().to_string(),
            name: "Fichiers supprimés encore ouverts".to_string(),
            program: "processus actifs".to_string(),
            category: SourceCategory::System,
            allocated_bytes: report.total_allocated_bytes,
            apparent_bytes: report
                .files
                .iter()
                .map(|f| f.apparent_bytes)
                .fold(0u64, u64::saturating_add),
            paths: Vec::new(),
            items,
            recommended_action: Some("Redémarrer le processus détenteur".to_string()),
            action_id: Some("restart_process_info".to_string()),
            confidence: Confidence::Certain,
            requires_root: false,
            notes: Some(format!(
                "{} PIDs non lisibles sans root",
                report.unreadable_pids
            )),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{CommandError, CommandOutput, CommandRunner};

    struct MockRunner;
    impl CommandRunner for MockRunner {
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, CommandError> {
            match program {
                "journalctl" => Ok(CommandOutput {
                    status_code: 0,
                    stdout: "Archived and active journals take up 1.5G in the file system.\n"
                        .to_string(),
                    stderr: String::new(),
                }),
                "btrfs" if args[0] == "subvolume" => Ok(CommandOutput {
                    status_code: 0,
                    stdout: "ID 260 gen 90 cgen 80 top level 256 otime 2024-12-01 10:00:00 path .snapshots/1/snapshot\n"
                        .to_string(),
                    stderr: String::new(),
                }),
                "btrfs" => Ok(CommandOutput {
                    status_code: 0,
                    stdout: "\
qgroupid         rfer         excl
--------         ----         ----
0/5       10000000000   1000000000
0/260     12000000000   2500000000
"
                    .to_string(),
                    stderr: String::new(),
                }),
                _ => Err(CommandError::NotFound),
            }
        }
    }

    #[test]
    fn parses_journal_coredump_and_btrfs_qgroups() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let coredump_dir = root.join("var/lib/systemd/coredump");
        fs::create_dir_all(&coredump_dir).unwrap();
        fs::write(
            coredump_dir.join("core.firefox.1000.abc.1234.zst"),
            vec![1u8; 32 * 1024],
        )
        .unwrap();
        fs::create_dir_all(root.join(".snapshots")).unwrap();

        let db = crate::pacman::PacmanDb::default();
        let runner = MockRunner;
        let ctx = DetectorContext {
            root,
            home: tmp.path().join("home"),
            pacman: &db,
            tree: None,
            runner: &runner,
            include_open_deleted: false,
        };

        let journal = SystemdJournalDetector.detect(&ctx).unwrap();
        assert!(journal.allocated_bytes > 1_000_000_000);

        let cd = SystemdCoredumpDetector.detect(&ctx).unwrap();
        assert_eq!(cd.items[0].label, "firefox");

        let btrfs = BtrfsSnapshotsDetector.detect(&ctx).unwrap();
        assert_eq!(btrfs.allocated_bytes, 2_500_000_000, "sans le système");
        assert_eq!(btrfs.items[0].label, ".snapshots/1/snapshot");
    }
}

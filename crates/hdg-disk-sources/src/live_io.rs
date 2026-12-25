//! Mesure d'I/O disque en direct par application via `cgroups v2` (`io.stat`) et `/proc/<pid>/io`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Débit et cumul d'I/O d'un cgroup v2 applicatif ou service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CgroupIoRate {
    pub name: String,
    pub raw_cgroup: String,
    pub read_bytes_total: u64,
    pub write_bytes_total: u64,
    pub read_bytes_per_sec: u64,
    pub write_bytes_per_sec: u64,
}

/// Débit et cumul d'I/O d'un processus individuel (`/proc/<pid>/io`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcIoRate {
    pub pid: u32,
    pub comm: String,
    pub read_bytes_total: u64,
    pub write_bytes_total: u64,
    pub read_bytes_per_sec: u64,
    pub write_bytes_per_sec: u64,
}

/// Instantané complet des écritures/lectures en direct.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveIoSnapshot {
    pub cgroups: Vec<CgroupIoRate>,
    pub procs: Vec<ProcIoRate>,
    pub unreadable_procs: usize,
}

/// Échantillonneur différentiel d'I/O en direct.
#[derive(Debug)]
pub struct LiveIoMonitor {
    last_sample: Option<Instant>,
    prev_cgroups: HashMap<String, (u64, u64)>,
    prev_procs: HashMap<u32, (u64, u64)>,
}

impl Default for LiveIoMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveIoMonitor {
    pub fn new() -> Self {
        Self {
            last_sample: None,
            prev_cgroups: HashMap::new(),
            prev_procs: HashMap::new(),
        }
    }

    /// Prend un relevé sur `/sys/fs/cgroup` et `/proc` et calcule les débits depuis le relevé précédent.
    pub fn sample(&mut self) -> LiveIoSnapshot {
        self.sample_from(Path::new("/sys/fs/cgroup"), Path::new("/proc"))
    }

    pub fn sample_from(&mut self, cgroup_root: &Path, proc_root: &Path) -> LiveIoSnapshot {
        let now = Instant::now();
        let dt_secs = self
            .last_sample
            .map(|prev| now.duration_since(prev).as_secs_f64().max(0.05))
            .unwrap_or(0.0);

        let mut cur_cgroups: HashMap<String, (u64, u64)> = HashMap::new();
        if cgroup_root.is_dir() {
            collect_cgroup_io(cgroup_root, cgroup_root, &mut cur_cgroups);
        }

        let mut cgroups = Vec::new();
        for (raw, &(r_tot, w_tot)) in &cur_cgroups {
            let (r_rate, w_rate) = if dt_secs > 0.0
                && let Some(&(prev_r, prev_w)) = self.prev_cgroups.get(raw)
            {
                (
                    ((r_tot.saturating_sub(prev_r)) as f64 / dt_secs) as u64,
                    ((w_tot.saturating_sub(prev_w)) as f64 / dt_secs) as u64,
                )
            } else {
                (0, 0)
            };
            if r_tot > 0 || w_tot > 0 {
                cgroups.push(CgroupIoRate {
                    name: normalize_cgroup_app_name(raw),
                    raw_cgroup: raw.clone(),
                    read_bytes_total: r_tot,
                    write_bytes_total: w_tot,
                    read_bytes_per_sec: r_rate,
                    write_bytes_per_sec: w_rate,
                });
            }
        }
        cgroups.sort_unstable_by_key(|c| {
            std::cmp::Reverse((c.write_bytes_per_sec, c.write_bytes_total))
        });

        let mut cur_procs: HashMap<u32, (u64, u64)> = HashMap::new();
        let mut procs = Vec::new();
        let mut unreadable_procs = 0usize;

        if let Ok(entries) = fs::read_dir(proc_root) {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let Some(pid_str) = fname.to_str() else {
                    continue;
                };
                let Ok(pid) = pid_str.parse::<u32>() else {
                    continue;
                };
                let io_path = entry.path().join("io");
                let Ok(io_content) = fs::read_to_string(&io_path) else {
                    unreadable_procs += 1;
                    continue;
                };
                let (r_tot, w_tot) = parse_proc_io(&io_content);
                cur_procs.insert(pid, (r_tot, w_tot));

                let (r_rate, w_rate) = if dt_secs > 0.0
                    && let Some(&(prev_r, prev_w)) = self.prev_procs.get(&pid)
                {
                    (
                        ((r_tot.saturating_sub(prev_r)) as f64 / dt_secs) as u64,
                        ((w_tot.saturating_sub(prev_w)) as f64 / dt_secs) as u64,
                    )
                } else {
                    (0, 0)
                };

                if r_tot > 0 || w_tot > 0 {
                    let comm = fs::read_to_string(entry.path().join("comm"))
                        .map(|s| s.trim().to_string())
                        .unwrap_or_else(|_| format!("pid:{pid}"));
                    procs.push(ProcIoRate {
                        pid,
                        comm,
                        read_bytes_total: r_tot,
                        write_bytes_total: w_tot,
                        read_bytes_per_sec: r_rate,
                        write_bytes_per_sec: w_rate,
                    });
                }
            }
        }
        procs.sort_unstable_by_key(|p| {
            std::cmp::Reverse((p.write_bytes_per_sec, p.write_bytes_total))
        });

        self.last_sample = Some(now);
        self.prev_cgroups = cur_cgroups;
        self.prev_procs = cur_procs;

        LiveIoSnapshot {
            cgroups,
            procs,
            unreadable_procs,
        }
    }
}

fn collect_cgroup_io(root: &Path, dir: &Path, out: &mut HashMap<String, (u64, u64)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            subdirs.push(entry.path());
        }
    }

    // On privilégie les feuilles (`app-*.scope`, `*.service`) pour éviter de sommer les slices parents.
    if dir != root
        && let Some(name) = dir.file_name().and_then(|n| n.to_str())
        && (name.ends_with(".scope") || (name.ends_with(".service") && subdirs.is_empty()))
        && let Ok(stat_str) = fs::read_to_string(dir.join("io.stat"))
        && let Ok(rel) = dir.strip_prefix(root)
    {
        out.insert(
            rel.to_string_lossy().into_owned(),
            parse_cgroup_io_stat(&stat_str),
        );
    }

    for sub in subdirs {
        collect_cgroup_io(root, &sub, out);
    }
}

/// Parse `/sys/fs/cgroup/.../io.stat` et somme `(rbytes, wbytes)` sur tous les périphériques.
pub fn parse_cgroup_io_stat(content: &str) -> (u64, u64) {
    let mut rbytes = 0u64;
    let mut wbytes = 0u64;
    for line in content.lines() {
        for field in line.split_whitespace() {
            if let Some(val) = field.strip_prefix("rbytes=")
                && let Ok(n) = val.parse::<u64>()
            {
                rbytes = rbytes.saturating_add(n);
            } else if let Some(val) = field.strip_prefix("wbytes=")
                && let Ok(n) = val.parse::<u64>()
            {
                wbytes = wbytes.saturating_add(n);
            }
        }
    }
    (rbytes, wbytes)
}

/// Parse `/proc/<pid>/io` et extrait `(read_bytes, write_bytes)`.
pub fn parse_proc_io(content: &str) -> (u64, u64) {
    let mut read_bytes = 0u64;
    let mut write_bytes = 0u64;
    for line in content.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let val = v.trim().parse::<u64>().unwrap_or(0);
            match k.trim() {
                "read_bytes" => read_bytes = val,
                "write_bytes" => write_bytes = val,
                _ => {}
            }
        }
    }
    (read_bytes, write_bytes)
}

/// Extrait un nom d'application lisible d'un cgroup systemd ou uwsm.
///
/// `user.slice/…/app-hyprland-firefox-1234.scope` et `app-Hyprland-firefox@1a2b.service` donnent
/// `firefox`.
pub fn normalize_cgroup_app_name(rel_path: &str) -> String {
    let leaf = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let unit = leaf
        .strip_suffix(".scope")
        .or_else(|| leaf.strip_suffix(".service"))
        .unwrap_or(leaf);
    let Some(app) = unit.strip_prefix("app-") else {
        return unescape_unit(unit);
    };
    let app = app.split('@').next().unwrap_or(app);
    let is_id = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    let name = app
        .rsplit('-')
        .find(|part| !part.is_empty() && !is_id(part))
        .unwrap_or(app);
    unescape_unit(name)
}

/// systemd écrit `\x2d` un tiret qui n'est pas un séparateur.
fn unescape_unit(name: &str) -> String {
    name.replace("\\x2d", "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cgroup_io_stat_and_proc_io() {
        let cg = "259:0 rbytes=1048576 wbytes=2097152 rios=10 wios=20 dbytes=0 dios=0\n\
                  8:0 rbytes=512 wbytes=1024 rios=1 wios=1 dbytes=0 dios=0\n";
        assert_eq!(parse_cgroup_io_stat(cg), (1049088, 2098176));

        let proc_io = "rchar: 123\nwchar: 456\nread_bytes: 4096\nwrite_bytes: 8192\n";
        assert_eq!(parse_proc_io(proc_io), (4096, 8192));

        assert_eq!(
            normalize_cgroup_app_name(
                "user.slice/user-1000.slice/user@1000.service/app.slice/app-hyprland-firefox-9421.scope"
            ),
            "firefox"
        );
        for (cgroup, name) in [
            ("system.slice/docker.service", "docker"),
            ("app.slice/app-Hyprland-kitty@1a2b3c.service", "kitty"),
            (
                "app.slice/app-gnome-visual\\x2dstudio-77.scope",
                "visual-studio",
            ),
            ("session-2.scope", "session-2"),
        ] {
            assert_eq!(normalize_cgroup_app_name(cgroup), name);
        }
    }

    #[test]
    fn computes_rate_deltas_across_samples() {
        let tmp = tempfile::tempdir().unwrap();
        let cg_root = tmp.path().join("cgroup");
        let scope = cg_root.join("user.slice/app-uwsm-cargo-42.scope");
        fs::create_dir_all(&scope).unwrap();
        fs::write(scope.join("io.stat"), "259:0 rbytes=1000 wbytes=2000\n").unwrap();

        let proc_root = tmp.path().join("proc");
        let p42 = proc_root.join("42");
        fs::create_dir_all(&p42).unwrap();
        fs::write(p42.join("comm"), "cargo\n").unwrap();
        fs::write(p42.join("io"), "read_bytes: 500\nwrite_bytes: 1000\n").unwrap();

        let mut mon = LiveIoMonitor::new();
        let s1 = mon.sample_from(&cg_root, &proc_root);
        assert_eq!(s1.cgroups[0].name, "cargo");
        assert_eq!(s1.cgroups[0].write_bytes_per_sec, 0);

        std::thread::sleep(std::time::Duration::from_millis(60));
        fs::write(scope.join("io.stat"), "259:0 rbytes=1000 wbytes=102000\n").unwrap();
        fs::write(p42.join("io"), "read_bytes: 500\nwrite_bytes: 51000\n").unwrap();

        let s2 = mon.sample_from(&cg_root, &proc_root);
        assert!(s2.cgroups[0].write_bytes_per_sec > 0);
        assert!(s2.procs[0].write_bytes_per_sec > 0);
    }
}

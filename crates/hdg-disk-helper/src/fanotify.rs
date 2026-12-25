//! Démon `fanotify` optionnel (`FAN_MARK_FILESYSTEM` + `FAN_REPORT_DFID_NAME`).

use std::collections::HashMap;
use std::ffi::CString;
use std::fs::{self, File};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use hdg_disk_index::{
    IndexPaths, ObservedCreator, UNKNOWN_UID, load_observed_creators_file, save_observed_creators,
};
use hdg_disk_sources::PacmanDb;

use crate::dbus_service::{FanotifyEventDto, FanotifyEventLog};

const FAN_CLASS_NOTIF: libc::c_uint = 0x0000_0000;
const FAN_CLOEXEC: libc::c_uint = 0x0000_0001;
const FAN_NONBLOCK: libc::c_uint = 0x0000_0002;
const FAN_REPORT_DIR_FID: libc::c_uint = 0x0000_0400;
const FAN_REPORT_NAME: libc::c_uint = 0x0000_0800;
const FAN_REPORT_DFID_NAME: libc::c_uint = FAN_REPORT_DIR_FID | FAN_REPORT_NAME;

const FAN_MARK_ADD: libc::c_uint = 0x0000_0001;
const FAN_MARK_FILESYSTEM: libc::c_uint = 0x0000_0100;

pub const FAN_MODIFY: u64 = 0x0000_0002;
pub const FAN_CLOSE_WRITE: u64 = 0x0000_0008;
pub const FAN_MOVED_FROM: u64 = 0x0000_0040;
pub const FAN_MOVED_TO: u64 = 0x0000_0080;
pub const FAN_CREATE: u64 = 0x0000_0100;
pub const FAN_DELETE: u64 = 0x0000_0200;
pub const FAN_Q_OVERFLOW: u64 = 0x0000_4000;

const FAN_EVENT_INFO_TYPE_DFID_NAME: u8 = 2;
const MAX_OBSERVED_ENTRIES: usize = 200_000;
/// Chaque écriture réécrit tout l'index : l'espacer ménage le disque, et l'arrêt l'enregistre.
const FLUSH_INTERVAL: Duration = Duration::from_secs(60);

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FanotifyEventMetadata {
    pub event_len: u32,
    pub vers: u8,
    pub reserved: u8,
    pub metadata_len: u16,
    pub mask: u64,
    pub fd: i32,
    pub pid: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct FanotifyEventInfoHeader {
    info_type: u8,
    pad: u8,
    len: u16,
}

/// Événement brut extrait d'un tampon `fanotify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFanotifyRecord {
    pub mask: u64,
    pub pid: i32,
    pub overflow: bool,
    pub handle_bytes: Vec<u8>,
    pub handle_type: i32,
    pub file_name: Option<String>,
}

/// Met à jour la table des créateurs observés selon un événement fanotify (création/suppression).
pub fn apply_observed_delta(
    observed: &mut HashMap<String, ObservedCreator>,
    path: String,
    mask: u64,
    uid: u32,
    owner: String,
) -> bool {
    if (mask & (FAN_DELETE | FAN_MOVED_FROM)) != 0 {
        return observed.remove(&path).is_some();
    }
    if (mask & (FAN_CREATE | FAN_CLOSE_WRITE | FAN_MOVED_TO)) != 0 {
        if observed.len() >= MAX_OBSERVED_ENTRIES && !observed.contains_key(&path) {
            // Éviction simple pour borner la mémoire et le fichier persisté.
            let to_drop: Vec<String> = observed
                .keys()
                .take(MAX_OBSERVED_ENTRIES / 10)
                .cloned()
                .collect();
            for k in to_drop {
                observed.remove(&k);
            }
        }
        observed.insert(path, ObservedCreator { uid, owner });
        return true;
    }
    false
}

/// Boucle d'observation `fanotify` sobre (`poll`, index enregistré par minute).
pub struct FanotifyWatcher {
    watch_path: PathBuf,
    event_log: Arc<Mutex<FanotifyEventLog>>,
    stop_flag: Arc<AtomicBool>,
}

impl FanotifyWatcher {
    pub fn new(
        watch_path: PathBuf,
        event_log: Arc<Mutex<FanotifyEventLog>>,
        stop_flag: Arc<AtomicBool>,
    ) -> Self {
        Self {
            watch_path,
            event_log,
            stop_flag,
        }
    }

    /// Démarre la surveillance bloquante (nécessite `CAP_SYS_ADMIN` / root).
    pub fn run(&self) -> Result<()> {
        let flags = FAN_CLASS_NOTIF | FAN_REPORT_DFID_NAME | FAN_CLOEXEC | FAN_NONBLOCK;
        let fan_fd_raw = unsafe { libc::fanotify_init(flags, libc::O_RDONLY as u32) };
        if fan_fd_raw < 0 {
            let err = std::io::Error::last_os_error();
            bail!("fanotify_init échoué (CAP_SYS_ADMIN requis) : {err}");
        }
        let fan_fd = unsafe { OwnedFd::from_raw_fd(fan_fd_raw) };

        let c_path = CString::new(self.watch_path.to_string_lossy().as_bytes())
            .context("chemin watch invalide")?;
        // Sans FAN_MODIFY pour éviter de saturer pendant les écritures séquentielles.
        let mask = FAN_CREATE | FAN_CLOSE_WRITE | FAN_DELETE | FAN_MOVED_TO | FAN_MOVED_FROM;
        let mark_rc = unsafe {
            libc::fanotify_mark(
                fan_fd.as_raw_fd(),
                FAN_MARK_ADD | FAN_MARK_FILESYSTEM,
                mask,
                libc::AT_FDCWD,
                c_path.as_ptr(),
            )
        };
        if mark_rc < 0 {
            let err = std::io::Error::last_os_error();
            bail!(
                "fanotify_mark sur {} échoué : {err}",
                self.watch_path.display()
            );
        }

        let mount_file = File::open(&self.watch_path)
            .with_context(|| format!("ouverture de {}", self.watch_path.display()))?;
        let mount_fd = mount_file.as_raw_fd();

        let self_pid = std::process::id() as i32;
        let pacman = PacmanDb::load_default();
        let idx_paths = IndexPaths::default_user();
        let observed_path = idx_paths.system_observed_path.clone();
        let mut observed = load_observed_creators_file(&observed_path).unwrap_or_default();
        let mut dirty = false;
        let mut last_flush = Instant::now();

        let mut buf = vec![0u8; 64 * 1024];
        tracing::info!("Démon fanotify actif sur {}", self.watch_path.display());

        while !self.stop_flag.load(Ordering::Relaxed) {
            if dirty && last_flush.elapsed() >= FLUSH_INTERVAL {
                if let Err(err) = save_observed_creators(&observed, &observed_path) {
                    tracing::warn!("échec flush observed.zst : {err}");
                } else {
                    dirty = false;
                    last_flush = Instant::now();
                }
            }

            let mut pfd = libc::pollfd {
                fd: fan_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_rc = unsafe { libc::poll(&mut pfd, 1, 500) };
            if poll_rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                bail!("poll fanotify échoué : {err}");
            }
            if poll_rc == 0 {
                continue;
            }

            let n = unsafe { libc::read(fan_fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EAGAIN)
                    || err.raw_os_error() == Some(libc::EINTR)
                {
                    continue;
                }
                bail!("lecture fanotify échouée : {err}");
            }
            if n == 0 {
                continue;
            }

            let records = parse_fanotify_buffer(&buf[..n as usize]);
            for rec in records {
                if rec.pid == self_pid {
                    continue;
                }
                if rec.overflow {
                    tracing::warn!(
                        "FAN_Q_OVERFLOW détecté sur {} — un rescan complet est recommandé",
                        self.watch_path.display()
                    );
                    let mut guard = self.event_log.lock().expect("fanotify log");
                    guard.overflow_count += 1;
                    guard.push(FanotifyEventDto {
                        seq: 0,
                        timestamp: jiff::Timestamp::now().as_second(),
                        uid: 0,
                        pid: 0,
                        comm: "kernel".into(),
                        owner: "fanotify-overflow".into(),
                        path: self.watch_path.to_string_lossy().into_owned(),
                        kind: "OVERFLOW_RESCAN_NEEDED".into(),
                    });
                    continue;
                }

                let resolved_path = resolve_dfid_name_path(
                    mount_fd,
                    rec.handle_type,
                    &rec.handle_bytes,
                    rec.file_name.as_deref(),
                );
                let Some(path_str) = resolved_path else {
                    continue;
                };

                let pid = rec.pid.max(0) as u32;
                let (uid, comm, owner) = resolve_pid_owner_and_uid(pid, &pacman);
                let kind = mask_to_kind(rec.mask).to_string();

                if apply_observed_delta(
                    &mut observed,
                    path_str.clone(),
                    rec.mask,
                    uid,
                    owner.clone(),
                ) {
                    dirty = true;
                }

                let mut guard = self.event_log.lock().expect("fanotify log");
                guard.push(FanotifyEventDto {
                    seq: 0,
                    timestamp: jiff::Timestamp::now().as_second(),
                    uid,
                    pid,
                    comm,
                    owner,
                    path: path_str,
                    kind,
                });
            }
        }

        if dirty {
            let _ = save_observed_creators(&observed, &observed_path);
        }
        Ok(())
    }
}

/// Parse un tampon brut retourné par `read(fan_fd, ...)`.
pub fn parse_fanotify_buffer(buf: &[u8]) -> Vec<RawFanotifyRecord> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    let meta_size = std::mem::size_of::<FanotifyEventMetadata>();

    while offset + meta_size <= buf.len() {
        let meta = unsafe {
            std::ptr::read_unaligned(buf[offset..].as_ptr().cast::<FanotifyEventMetadata>())
        };
        let event_len = meta.event_len as usize;
        if event_len < meta_size || offset + event_len > buf.len() {
            break;
        }

        if (meta.mask & FAN_Q_OVERFLOW) != 0 {
            out.push(RawFanotifyRecord {
                mask: meta.mask,
                pid: meta.pid,
                overflow: true,
                handle_bytes: Vec::new(),
                handle_type: 0,
                file_name: None,
            });
            offset += event_len;
            continue;
        }

        let mut handle_bytes = Vec::new();
        let mut handle_type = 0i32;
        let mut file_name = None;

        let mut info_off = offset + (meta.metadata_len as usize).max(meta_size);
        let hdr_size = std::mem::size_of::<FanotifyEventInfoHeader>();
        while info_off + hdr_size <= offset + event_len {
            let hdr = unsafe {
                std::ptr::read_unaligned(buf[info_off..].as_ptr().cast::<FanotifyEventInfoHeader>())
            };
            let info_len = hdr.len as usize;
            if info_len < hdr_size || info_off + info_len > offset + event_len {
                break;
            }
            if hdr.info_type == FAN_EVENT_INFO_TYPE_DFID_NAME {
                let fid_base = info_off + hdr_size + 8;
                if fid_base + 8 <= info_off + info_len {
                    let h_bytes_len = u32::from_ne_bytes(
                        buf[fid_base..fid_base + 4].try_into().unwrap_or([0; 4]),
                    ) as usize;
                    handle_type = i32::from_ne_bytes(
                        buf[fid_base + 4..fid_base + 8].try_into().unwrap_or([0; 4]),
                    );
                    let handle_start = fid_base + 8;
                    let handle_end = handle_start.saturating_add(h_bytes_len);
                    if handle_end <= info_off + info_len {
                        handle_bytes = buf[handle_start..handle_end].to_vec();
                        let name_slice = &buf[handle_end..info_off + info_len];
                        if let Some(nul) = name_slice.iter().position(|&b| b == 0)
                            && nul > 0
                        {
                            file_name =
                                Some(String::from_utf8_lossy(&name_slice[..nul]).into_owned());
                        }
                    }
                }
            }
            info_off += info_len;
        }

        out.push(RawFanotifyRecord {
            mask: meta.mask,
            pid: meta.pid,
            overflow: false,
            handle_bytes,
            handle_type,
            file_name,
        });

        offset += event_len;
    }

    out
}

fn resolve_dfid_name_path(
    mount_fd: libc::c_int,
    handle_type: i32,
    handle_bytes: &[u8],
    file_name: Option<&str>,
) -> Option<String> {
    if handle_bytes.is_empty() || handle_bytes.len() > 128 {
        return None;
    }
    let mut raw_handle = Vec::with_capacity(8 + handle_bytes.len());
    raw_handle.extend_from_slice(&(handle_bytes.len() as u32).to_ne_bytes());
    raw_handle.extend_from_slice(&handle_type.to_ne_bytes());
    raw_handle.extend_from_slice(handle_bytes);

    let dir_fd = unsafe {
        libc::syscall(
            libc::SYS_open_by_handle_at,
            mount_fd,
            raw_handle.as_ptr(),
            libc::O_PATH | libc::O_CLOEXEC,
        )
    } as libc::c_int;
    if dir_fd < 0 {
        return None;
    }
    let owned = unsafe { OwnedFd::from_raw_fd(dir_fd) };
    let proc_link = format!("/proc/self/fd/{}", owned.as_raw_fd());
    let dir_path = fs::read_link(proc_link).ok()?;
    let full = match file_name {
        Some(name) => dir_path.join(name),
        None => dir_path,
    };
    Some(full.to_string_lossy().into_owned())
}

/// Identifie le processus auteur. Un processus déjà terminé donne `UNKNOWN_UID`, jamais root,
/// pour ne pas exposer ses chemins aux autres utilisateurs.
fn resolve_pid_owner_and_uid(pid: u32, pacman: &PacmanDb) -> (u32, String, String) {
    let uid = fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|st| {
            st.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u32>().ok())
        })
        .unwrap_or(UNKNOWN_UID);
    let comm = fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| format!("pid:{pid}"));
    let exe = fs::read_link(format!("/proc/{pid}/exe")).ok();
    let owner = exe
        .as_deref()
        .and_then(|p| pacman.owner_of(p))
        .map(|pkg| pkg.name.clone())
        .unwrap_or_else(|| comm.clone());
    (uid, comm, owner)
}

pub fn mask_to_kind(mask: u64) -> &'static str {
    if (mask & FAN_Q_OVERFLOW) != 0 {
        "OVERFLOW"
    } else if (mask & FAN_CREATE) != 0 {
        "CREATE"
    } else if (mask & FAN_DELETE) != 0 {
        "DELETE"
    } else if (mask & FAN_MOVED_TO) != 0 {
        "MOVED_TO"
    } else if (mask & FAN_MOVED_FROM) != 0 {
        "MOVED_FROM"
    } else if (mask & FAN_CLOSE_WRITE) != 0 {
        "CLOSE_WRITE"
    } else if (mask & FAN_MODIFY) != 0 {
        "MODIFY"
    } else {
        "EVENT"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dfid_name_and_overflow_events() {
        let mut buf = Vec::new();

        let handle = [0xAAu8, 0xBB, 0xCC, 0xDD];
        let name = b"build.o\0";
        let info_len = (4 + 8 + 4 + 4 + handle.len() + name.len()) as u16;
        let meta_len = std::mem::size_of::<FanotifyEventMetadata>() as u16;
        let event1_len = (meta_len as usize + info_len as usize) as u32;

        let meta1 = FanotifyEventMetadata {
            event_len: event1_len,
            vers: 3,
            reserved: 0,
            metadata_len: meta_len,
            mask: FAN_CREATE,
            fd: -1,
            pid: 4242,
        };
        let meta1_bytes = unsafe {
            std::slice::from_raw_parts(
                (&meta1 as *const FanotifyEventMetadata).cast::<u8>(),
                meta_len as usize,
            )
        };
        buf.extend_from_slice(meta1_bytes);
        buf.extend_from_slice(&[FAN_EVENT_INFO_TYPE_DFID_NAME, 0]);
        buf.extend_from_slice(&info_len.to_ne_bytes());
        buf.extend_from_slice(&[0u8; 8]);
        buf.extend_from_slice(&(handle.len() as u32).to_ne_bytes());
        buf.extend_from_slice(&1i32.to_ne_bytes());
        buf.extend_from_slice(&handle);
        buf.extend_from_slice(name);

        let meta2 = FanotifyEventMetadata {
            event_len: meta_len as u32,
            vers: 3,
            reserved: 0,
            metadata_len: meta_len,
            mask: FAN_Q_OVERFLOW,
            fd: -1,
            pid: 0,
        };
        let meta2_bytes = unsafe {
            std::slice::from_raw_parts(
                (&meta2 as *const FanotifyEventMetadata).cast::<u8>(),
                meta_len as usize,
            )
        };
        buf.extend_from_slice(meta2_bytes);

        let parsed = parse_fanotify_buffer(&buf);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pid, 4242);
        assert_eq!(parsed[0].file_name.as_deref(), Some("build.o"));
        assert_eq!(parsed[0].handle_bytes, handle);
        assert!(parsed[1].overflow);
    }

    #[test]
    fn event_log_ring_buffer_caps_size() {
        let mut log = FanotifyEventLog::default();
        for i in 0..300 {
            log.push(FanotifyEventDto {
                seq: 0,
                timestamp: i,
                uid: 1000,
                pid: 1,
                comm: "cargo".into(),
                owner: "cargo".into(),
                path: format!("/tmp/{i}"),
                kind: "CREATE".into(),
            });
        }
        assert_eq!(log.events.len(), 256);
        assert_eq!(log.since(295).len(), 5);
    }

    #[test]
    fn observed_delta_inserts_and_prunes_on_delete() {
        let mut map = HashMap::new();
        assert!(apply_observed_delta(
            &mut map,
            "/tmp/a.iso".into(),
            FAN_CREATE,
            1000,
            "curl".into()
        ));
        assert_eq!(map.get("/tmp/a.iso").unwrap().owner, "curl");

        assert!(apply_observed_delta(
            &mut map,
            "/tmp/a.iso".into(),
            FAN_DELETE,
            1000,
            "curl".into()
        ));
        assert!(!map.contains_key("/tmp/a.iso"));
    }

    #[test]
    fn exited_process_has_unknown_uid() {
        let (uid, comm, _) = resolve_pid_owner_and_uid(u32::MAX, &PacmanDb::default());
        assert_eq!(uid, UNKNOWN_UID);
        assert_eq!(comm, format!("pid:{}", u32::MAX));
    }
}

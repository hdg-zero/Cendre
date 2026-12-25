//! Scanner disque parallèle (`statx` + `getdents64`, repli `jwalk`, `io_uring` expérimental).

use std::collections::HashSet;
use std::ffi::{CStr, OsStr};
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossbeam_deque::{Injector, Steal, Worker};
use rustix::fd::AsFd;
use rustix::fs::{AtFlags, CWD, Mode, OFlags, RawDir, StatxFlags, openat, statx};

use crate::mounts::{MountEntry, MountTable};
use crate::tree::{FileKind, NodeId, ScanError, ScanTree};

/// Backend de parcours disque.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScannerBackend {
    /// Parcours parallèle natif `openat` + `getdents64` (`RawDir`) + `statx`.
    #[default]
    Statx,
    /// Parcours de repli basé sur `jwalk`.
    Jwalk,
    /// Backend expérimental `io_uring` (compilation `--features io-uring`).
    #[cfg(feature = "io-uring")]
    IoUring,
}

/// Options de configuration d'un scan.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub root: PathBuf,
    pub one_file_system: bool,
    pub threads: usize,
    pub backend: ScannerBackend,
    pub exclude_paths: Vec<PathBuf>,
}

impl ScanOptions {
    pub fn new(root: PathBuf) -> Self {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self {
            root,
            one_file_system: true,
            threads,
            backend: ScannerBackend::Statx,
            exclude_paths: Vec::new(),
        }
    }
}

/// Compteurs atomiques de progression lisibles en direct (ex: par la GUI).
#[derive(Debug, Default)]
pub struct ScanProgress {
    pub files_scanned: AtomicU64,
    pub dirs_scanned: AtomicU64,
    pub allocated_bytes: AtomicU64,
    pub errors: AtomicU64,
    pub cancel: AtomicBool,
}

impl ScanProgress {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

struct HardlinkTable {
    shards: Vec<Mutex<HashSet<(u64, u64)>>>,
}

impl HardlinkTable {
    fn new(shard_count: usize) -> Self {
        let shards = (0..shard_count)
            .map(|_| Mutex::new(HashSet::new()))
            .collect();
        Self { shards }
    }

    /// Retourne `true` si cet inode est vu pour la première fois.
    fn mark_if_new(&self, dev: u64, ino: u64) -> bool {
        let idx = (ino as usize) % self.shards.len();
        let mut guard = self.shards[idx].lock().expect("hardlink shard mutex");
        guard.insert((dev, ino))
    }
}

struct EntryStat {
    name: Vec<u8>,
    kind: FileKind,
    allocated: u64,
    apparent: u64,
    mtime: i64,
    dev_pair: (u32, u32),
    ino: u64,
    nlink: u32,
}

/// Lance un scan disque selon `options` et alimente `progress`.
///
/// Un scan annulé est une erreur : un arbre partiel fausserait les tailles et l'historique.
pub fn scan(options: &ScanOptions, progress: Option<&Arc<ScanProgress>>) -> Result<ScanTree> {
    let start = Instant::now();
    let canonical_root = std::fs::canonicalize(&options.root)
        .with_context(|| format!("impossible d'accéder à {}", options.root.display()))?;

    let mut tree = match options.backend {
        ScannerBackend::Statx => scan_statx(&canonical_root, options, progress)?,
        ScannerBackend::Jwalk => scan_jwalk(&canonical_root, options, progress)?,
        #[cfg(feature = "io-uring")]
        ScannerBackend::IoUring => scan_io_uring(&canonical_root, options, progress)?,
    };

    if progress.is_some_and(|p| p.is_cancelled()) {
        bail!("scan interrompu");
    }
    tree.aggregate_bottom_up();
    tree.scan_duration_ms = start.elapsed().as_millis() as u64;
    Ok(tree)
}

fn file_kind_from_mode(mode: u16) -> FileKind {
    match (mode as u32) & libc::S_IFMT {
        libc::S_IFREG => FileKind::File,
        libc::S_IFDIR => FileKind::Directory,
        libc::S_IFLNK => FileKind::Symlink,
        _ => FileKind::Other,
    }
}

#[inline]
fn pack_dev(major: u32, minor: u32) -> u64 {
    ((major as u64) << 32) | (minor as u64)
}

/// Sans suivre les liens, sans attendre un serveur distant ni déclencher un montage automatique.
fn statx_flags() -> AtFlags {
    AtFlags::STATX_DONT_SYNC | AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT
}

fn statx_mask() -> StatxFlags {
    StatxFlags::BLOCKS
        | StatxFlags::SIZE
        | StatxFlags::INO
        | StatxFlags::NLINK
        | StatxFlags::MTIME
        | StatxFlags::TYPE
}

fn scan_statx(
    root: &Path,
    options: &ScanOptions,
    progress: Option<&Arc<ScanProgress>>,
) -> Result<ScanTree> {
    let mounts = MountTable::load();
    let root_mount = mounts.mount_for_path(root).cloned();

    let root_st = statx(CWD, root, statx_flags(), statx_mask())
        .with_context(|| format!("statx impossible sur {}", root.display()))?;

    let mut initial_tree = ScanTree::new(root.to_path_buf());
    let root_id = initial_tree.add_root(
        root_st.stx_blocks.saturating_mul(512),
        root_st.stx_size,
        root_st.stx_mtime.tv_sec,
    );
    initial_tree.total_inodes = 1;
    if let Some(p) = progress {
        p.dirs_scanned.fetch_add(1, Ordering::Relaxed);
        p.allocated_bytes
            .fetch_add(root_st.stx_blocks.saturating_mul(512), Ordering::Relaxed);
    }

    let tree_mutex = Mutex::new(initial_tree);
    let hardlinks = HardlinkTable::new(64);
    let injector: Injector<(NodeId, PathBuf)> = Injector::new();
    let active_tasks = AtomicUsize::new(1);
    injector.push((root_id, root.to_path_buf()));

    let num_threads = options.threads.max(1);
    let workers: Vec<Worker<(NodeId, PathBuf)>> =
        (0..num_threads).map(|_| Worker::new_lifo()).collect();
    let stealers: Vec<_> = workers.iter().map(|w| w.stealer()).collect();

    std::thread::scope(|scope| {
        for (worker_idx, local) in workers.into_iter().enumerate() {
            let injector = &injector;
            let stealers = &stealers;
            let active_tasks = &active_tasks;
            let tree_mutex = &tree_mutex;
            let hardlinks = &hardlinks;
            let mounts = &mounts;
            let root_mount = root_mount.as_ref();

            scope.spawn(move || {
                let mut dir_buf = [MaybeUninit::<u8>::uninit(); 32 * 1024];
                loop {
                    if progress.is_some_and(|p| p.is_cancelled()) {
                        break;
                    }

                    let task = local.pop().or_else(|| {
                        std::iter::repeat_with(|| {
                            injector.steal_batch_and_pop(&local).or_else(|| {
                                stealers
                                    .iter()
                                    .enumerate()
                                    .filter(|&(i, _)| i != worker_idx)
                                    .map(|(_, s)| s.steal())
                                    .find(|res| !res.is_retry())
                                    .unwrap_or(Steal::Empty)
                            })
                        })
                        .find(|s| !s.is_retry())
                        .and_then(Steal::success)
                    });

                    let Some((dir_id, dir_path)) = task else {
                        if active_tasks.load(Ordering::Acquire) == 0 {
                            break;
                        }
                        std::thread::sleep(Duration::from_micros(50));
                        continue;
                    };

                    process_dir_statx(
                        dir_id,
                        &dir_path,
                        &mut dir_buf,
                        options,
                        mounts,
                        root_mount,
                        hardlinks,
                        tree_mutex,
                        &local,
                        injector,
                        active_tasks,
                        progress,
                    );

                    active_tasks.fetch_sub(1, Ordering::AcqRel);
                }
            });
        }
    });

    Ok(tree_mutex.into_inner().expect("tree mutex"))
}

#[allow(clippy::too_many_arguments)]
fn process_dir_statx(
    dir_id: NodeId,
    dir_path: &Path,
    dir_buf: &mut [MaybeUninit<u8>; 32 * 1024],
    options: &ScanOptions,
    mounts: &MountTable,
    root_mount: Option<&MountEntry>,
    hardlinks: &HardlinkTable,
    tree_mutex: &Mutex<ScanTree>,
    local: &Worker<(NodeId, PathBuf)>,
    injector: &Injector<(NodeId, PathBuf)>,
    active_tasks: &AtomicUsize,
    progress: Option<&Arc<ScanProgress>>,
) {
    let open_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let fd = match openat(CWD, dir_path, open_flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(err) => {
            record_error(
                tree_mutex,
                dir_path.to_path_buf(),
                err.to_string(),
                progress,
            );
            return;
        }
    };

    let mut entries: Vec<EntryStat> = Vec::with_capacity(64);
    let mut raw_dir = RawDir::new(fd.as_fd(), dir_buf);
    let s_flags = statx_flags();
    let s_mask = statx_mask();

    while let Some(entry_res) = raw_dir.next() {
        let entry = match entry_res {
            Ok(e) => e,
            Err(err) => {
                record_error(
                    tree_mutex,
                    dir_path.to_path_buf(),
                    err.to_string(),
                    progress,
                );
                break;
            }
        };

        let name_cstr: &CStr = entry.file_name();
        let name_bytes = name_cstr.to_bytes();
        if name_bytes == b"." || name_bytes == b".." {
            continue;
        }

        let st = match statx(fd.as_fd(), name_cstr, s_flags, s_mask) {
            Ok(s) => s,
            Err(err) => {
                let child_path = dir_path.join(OsStr::from_bytes(name_bytes));
                record_error(tree_mutex, child_path, err.to_string(), progress);
                continue;
            }
        };

        let kind = file_kind_from_mode(st.stx_mode);
        entries.push(EntryStat {
            name: name_bytes.to_vec(),
            kind,
            allocated: st.stx_blocks.saturating_mul(512),
            apparent: st.stx_size,
            mtime: st.stx_mtime.tv_sec,
            dev_pair: (st.stx_dev_major, st.stx_dev_minor),
            ino: st.stx_ino,
            nlink: st.stx_nlink,
        });
    }

    commit_entries(
        dir_id,
        dir_path,
        entries,
        options,
        mounts,
        root_mount,
        hardlinks,
        tree_mutex,
        local,
        injector,
        active_tasks,
        progress,
    );
}

#[allow(clippy::too_many_arguments)]
fn commit_entries(
    dir_id: NodeId,
    dir_path: &Path,
    entries: Vec<EntryStat>,
    options: &ScanOptions,
    mounts: &MountTable,
    root_mount: Option<&MountEntry>,
    hardlinks: &HardlinkTable,
    tree_mutex: &Mutex<ScanTree>,
    local: &Worker<(NodeId, PathBuf)>,
    injector: &Injector<(NodeId, PathBuf)>,
    active_tasks: &AtomicUsize,
    progress: Option<&Arc<ScanProgress>>,
) {
    let mut subdirs: Vec<(NodeId, PathBuf)> = Vec::new();
    let mut batch_alloc = 0u64;
    let mut batch_files = 0u64;
    let mut batch_dirs = 0u64;
    let mut batch_hardlinks = 0u64;
    let mut batch_inodes = 0u64;

    // Préparer la déduplication des liens durs hors verrou de l'arbre.
    let mut prepared: Vec<(EntryStat, bool, Option<PathBuf>)> = Vec::with_capacity(entries.len());
    for mut item in entries {
        let mut child_path_opt = None;
        if item.kind == FileKind::Directory {
            let child_path = dir_path.join(OsStr::from_bytes(&item.name));
            if options
                .exclude_paths
                .iter()
                .any(|ex| child_path.starts_with(ex))
                || mounts.should_skip_dir(
                    &child_path,
                    root_mount,
                    options.one_file_system,
                    Some(item.dev_pair),
                )
            {
                continue;
            }
            batch_dirs += 1;
            child_path_opt = Some(child_path);
        } else {
            batch_files += 1;
            if item.nlink > 1 {
                let dev = pack_dev(item.dev_pair.0, item.dev_pair.1);
                if !hardlinks.mark_if_new(dev, item.ino) {
                    item.allocated = 0;
                    item.apparent = 0;
                    batch_hardlinks += 1;
                }
            }
        }
        batch_inodes += 1;
        batch_alloc = batch_alloc.saturating_add(item.allocated);
        let is_dir = item.kind == FileKind::Directory;
        prepared.push((item, is_dir, child_path_opt));
    }

    {
        let mut tree = tree_mutex.lock().expect("tree mutex");
        tree.hardlinks_deduped += batch_hardlinks;
        tree.total_inodes += batch_inodes;
        for (item, is_dir, child_path_opt) in prepared {
            let child_id = tree.add_child(
                dir_id,
                &item.name,
                item.kind,
                item.allocated,
                item.apparent,
                item.mtime,
            );
            if is_dir && let Some(p) = child_path_opt {
                subdirs.push((child_id, p));
            }
        }
    }

    if let Some(p) = progress {
        p.files_scanned.fetch_add(batch_files, Ordering::Relaxed);
        p.dirs_scanned.fetch_add(batch_dirs, Ordering::Relaxed);
        p.allocated_bytes.fetch_add(batch_alloc, Ordering::Relaxed);
    }

    let count = subdirs.len();
    if count > 0 {
        active_tasks.fetch_add(count, Ordering::AcqRel);
        for (idx, sub) in subdirs.into_iter().enumerate() {
            // Partager quelques sous-répertoires sur l'injecteur global pour l'équilibrage.
            if idx % 4 == 1 {
                injector.push(sub);
            } else {
                local.push(sub);
            }
        }
    }
}

fn record_error(
    tree_mutex: &Mutex<ScanTree>,
    path: PathBuf,
    message: String,
    progress: Option<&Arc<ScanProgress>>,
) {
    if let Some(p) = progress {
        p.errors.fetch_add(1, Ordering::Relaxed);
    }
    let mut tree = tree_mutex.lock().expect("tree mutex");
    tree.errors.push(ScanError { path, message });
}

fn scan_jwalk(
    root: &Path,
    options: &ScanOptions,
    progress: Option<&Arc<ScanProgress>>,
) -> Result<ScanTree> {
    let mounts = MountTable::load();
    let root_mount = mounts.mount_for_path(root).cloned();
    let root_meta = std::fs::symlink_metadata(root)
        .with_context(|| format!("métadonnées impossibles sur {}", root.display()))?;

    let mut tree = ScanTree::new(root.to_path_buf());
    tree.add_root(
        root_meta.blocks().saturating_mul(512),
        root_meta.len(),
        root_meta.mtime(),
    );
    tree.total_inodes = 1;

    let mut dir_map: std::collections::HashMap<PathBuf, NodeId> = std::collections::HashMap::new();
    dir_map.insert(root.to_path_buf(), NodeId::ROOT);
    let mut seen_hardlinks: HashSet<(u64, u64)> = HashSet::new();

    let walker = jwalk::WalkDir::new(root)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(jwalk::Parallelism::RayonNewPool(options.threads.max(1)))
        .process_read_dir({
            let mounts = mounts.clone();
            let root_mount = root_mount.clone();
            let excludes = options.exclude_paths.clone();
            let one_fs = options.one_file_system;
            move |_depth, _path, _state, children| {
                children.retain(|res| match res {
                    Ok(entry) => {
                        let p = entry.path();
                        if excludes.iter().any(|ex| p.starts_with(ex)) {
                            return false;
                        }
                        if entry.file_type().is_dir() {
                            let dev = entry.metadata().ok().map(|m| {
                                let d = m.dev();
                                (libc::major(d) as u32, libc::minor(d) as u32)
                            });
                            return !mounts.should_skip_dir(&p, root_mount.as_ref(), one_fs, dev);
                        }
                        true
                    }
                    Err(_) => true,
                });
            }
        });

    for entry_res in walker {
        if progress.is_some_and(|p| p.is_cancelled()) {
            break;
        }
        let entry = match entry_res {
            Ok(e) => e,
            Err(err) => {
                tree.errors.push(ScanError {
                    path: err.path().map(Path::to_path_buf).unwrap_or_default(),
                    message: err.to_string(),
                });
                if let Some(p) = progress {
                    p.errors.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
        };

        let path = entry.path();
        if path == root {
            continue;
        }
        let Some(parent_path) = path.parent() else {
            continue;
        };
        let Some(&parent_id) = dir_map.get(parent_path) else {
            continue;
        };

        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(err) => {
                tree.errors.push(ScanError {
                    path,
                    message: err.to_string(),
                });
                continue;
            }
        };

        let kind = if meta.is_dir() {
            FileKind::Directory
        } else if meta.is_symlink() {
            FileKind::Symlink
        } else if meta.is_file() {
            FileKind::File
        } else {
            FileKind::Other
        };

        let mut alloc = meta.blocks().saturating_mul(512);
        let mut apparent = meta.len();
        if kind != FileKind::Directory
            && meta.nlink() > 1
            && !seen_hardlinks.insert((meta.dev(), meta.ino()))
        {
            alloc = 0;
            apparent = 0;
            tree.hardlinks_deduped += 1;
        }
        tree.total_inodes += 1;

        let name = entry.file_name().as_encoded_bytes();
        let node_id = tree.add_child(parent_id, name, kind, alloc, apparent, meta.mtime());
        if kind == FileKind::Directory {
            dir_map.insert(path, node_id);
            if let Some(p) = progress {
                p.dirs_scanned.fetch_add(1, Ordering::Relaxed);
            }
        } else if let Some(p) = progress {
            p.files_scanned.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(p) = progress {
            p.allocated_bytes.fetch_add(alloc, Ordering::Relaxed);
        }
    }

    Ok(tree)
}

#[cfg(feature = "io-uring")]
fn scan_io_uring(
    root: &Path,
    options: &ScanOptions,
    progress: Option<&Arc<ScanProgress>>,
) -> Result<ScanTree> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;

    let mounts = MountTable::load();
    let root_mount = mounts.mount_for_path(root).cloned();
    let root_st = statx(CWD, root, statx_flags(), statx_mask())?;

    let mut tree = ScanTree::new(root.to_path_buf());
    let root_id = tree.add_root(
        root_st.stx_blocks.saturating_mul(512),
        root_st.stx_size,
        root_st.stx_mtime.tv_sec,
    );
    tree.total_inodes = 1;

    let mut ring = io_uring::IoUring::new(256).context("initialisation io_uring")?;
    let mut queue = vec![(root_id, root.to_path_buf())];
    let mut seen_hardlinks: HashSet<(u64, u64)> = HashSet::new();
    let mut dir_buf = [MaybeUninit::<u8>::uninit(); 32 * 1024];

    while let Some((dir_id, dir_path)) = queue.pop() {
        if progress.is_some_and(|p| p.is_cancelled()) {
            break;
        }
        let open_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let Ok(fd) = openat(CWD, &dir_path, open_flags, Mode::empty()) else {
            continue;
        };

        let mut names: Vec<CString> = Vec::new();
        let mut raw_dir = RawDir::new(fd.as_fd(), &mut dir_buf);
        while let Some(Ok(entry)) = raw_dir.next() {
            let b = entry.file_name().to_bytes();
            if b != b"." && b != b".." {
                names.push(entry.file_name().to_owned());
            }
        }

        const BATCH: usize = 64;
        for chunk in names.chunks(BATCH) {
            let mut statx_bufs: Vec<libc::statx> = vec![unsafe { std::mem::zeroed() }; chunk.len()];
            let mut pushed = 0usize;
            {
                let mut sq = ring.submission();
                for (i, name) in chunk.iter().enumerate() {
                    let entry = io_uring::opcode::Statx::new(
                        io_uring::types::Fd(fd.as_raw_fd()),
                        name.as_ptr(),
                        (&mut statx_bufs[i] as *mut libc::statx).cast(),
                    )
                    .flags(statx_flags().bits() as i32)
                    .mask(statx_mask().bits())
                    .build()
                    .user_data(i as u64);
                    if unsafe { sq.push(&entry) }.is_ok() {
                        pushed += 1;
                    } else {
                        break;
                    }
                }
            }
            if pushed == 0 {
                continue;
            }
            ring.submit_and_wait(pushed)?;

            let mut results = vec![-1i32; chunk.len()];
            for cqe in ring.completion() {
                results[cqe.user_data() as usize] = cqe.result();
            }

            for (i, name) in chunk.iter().take(pushed).enumerate() {
                if results[i] < 0 {
                    continue;
                }
                let st = &statx_bufs[i];
                let kind = file_kind_from_mode(st.stx_mode);
                let mut alloc = st.stx_blocks.saturating_mul(512);
                let mut apparent = st.stx_size;
                let name_bytes = name.as_bytes();
                let child_path = dir_path.join(OsStr::from_bytes(name_bytes));

                if kind == FileKind::Directory {
                    if options
                        .exclude_paths
                        .iter()
                        .any(|ex| child_path.starts_with(ex))
                        || mounts.should_skip_dir(
                            &child_path,
                            root_mount.as_ref(),
                            options.one_file_system,
                            Some((st.stx_dev_major, st.stx_dev_minor)),
                        )
                    {
                        continue;
                    }
                } else if st.stx_nlink > 1 {
                    let dev = pack_dev(st.stx_dev_major, st.stx_dev_minor);
                    if !seen_hardlinks.insert((dev, st.stx_ino)) {
                        alloc = 0;
                        apparent = 0;
                        tree.hardlinks_deduped += 1;
                    }
                }
                tree.total_inodes += 1;

                let cid = tree.add_child(
                    dir_id,
                    name_bytes,
                    kind,
                    alloc,
                    apparent,
                    st.stx_mtime.tv_sec,
                );
                if kind == FileKind::Directory {
                    queue.push((cid, child_path));
                }
            }
        }
    }

    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    #[test]
    fn scan_dedups_hardlinks_and_measures_sparse_files() {
        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("a.bin");
        let f2 = dir.path().join("b_hardlink.bin");
        {
            let mut file = std::fs::File::create(&f1).unwrap();
            file.write_all(&vec![42u8; 32 * 1024]).unwrap();
            file.sync_all().unwrap();
        }
        std::fs::hard_link(&f1, &f2).unwrap();

        // Fichier creux : taille apparente 10 Mio, allocation réelle faible.
        let sparse = dir.path().join("sparse.qcow2");
        {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o644)
                .open(&sparse)
                .unwrap();
            file.set_len(10 * 1024 * 1024).unwrap();
        }

        for backend in [ScannerBackend::Statx, ScannerBackend::Jwalk] {
            let mut opts = ScanOptions::new(dir.path().to_path_buf());
            opts.backend = backend;
            let tree = scan(&opts, None).unwrap();
            let root_node = tree.get(NodeId::ROOT).unwrap();

            assert_eq!(
                tree.hardlinks_deduped, 1,
                "lien dur compté une fois ({backend:?})"
            );
            assert!(
                root_node.allocated_bytes < root_node.apparent_bytes,
                "fichier creux : alloué ({}) < apparent ({})",
                root_node.allocated_bytes,
                root_node.apparent_bytes
            );
            assert!(
                root_node.allocated_bytes >= 32 * 1024 && root_node.allocated_bytes < 512 * 1024,
                "allocation réaliste : {}",
                root_node.allocated_bytes
            );
        }
    }

    #[test]
    fn a_cancelled_scan_is_an_error_not_a_partial_tree() {
        let dir = tempfile::tempdir().unwrap();
        let progress = Arc::new(ScanProgress::default());
        progress.cancel();
        for backend in [ScannerBackend::Statx, ScannerBackend::Jwalk] {
            let mut opts = ScanOptions::new(dir.path().to_path_buf());
            opts.backend = backend;
            assert!(scan(&opts, Some(&progress)).is_err());
        }
    }

    #[test]
    fn matches_du_xs_within_one_percent() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        for i in 0..20 {
            let p = sub.join(format!("file_{i}.dat"));
            let mut f = std::fs::File::create(p).unwrap();
            f.write_all(&vec![i as u8; 16 * 1024 + i * 500]).unwrap();
        }

        let du_out = std::process::Command::new("du")
            .args(["-xs", "--block-size=1"])
            .arg(dir.path())
            .output()
            .unwrap();
        let du_str = String::from_utf8_lossy(&du_out.stdout);
        let du_bytes: u64 = du_str.split_whitespace().next().unwrap().parse().unwrap();

        let opts = ScanOptions::new(dir.path().to_path_buf());
        let tree = scan(&opts, None).unwrap();
        let tree_bytes = tree.get(NodeId::ROOT).unwrap().allocated_bytes;

        let diff = tree_bytes.abs_diff(du_bytes) as f64;
        let ratio = diff / du_bytes.max(1) as f64;
        assert!(
            ratio <= 0.01,
            "écart avec du -xs trop grand : hdg-disk={tree_bytes} vs du={du_bytes}"
        );
    }

    #[test]
    fn scans_non_utf8_directory_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let weird_name = OsStr::from_bytes(b"non_utf8_\xff\xfe");
        let weird_dir = dir.path().join(weird_name);
        std::fs::create_dir_all(&weird_dir).unwrap();
        let weird_file = weird_dir.join(OsStr::from_bytes(b"data_\x80\x81.bin"));
        {
            let mut f = std::fs::File::create(&weird_file).unwrap();
            f.write_all(&vec![7u8; 64 * 1024]).unwrap();
        }

        let du_out = std::process::Command::new("du")
            .args(["-xs", "--block-size=1"])
            .arg(dir.path())
            .output()
            .unwrap();
        let du_bytes: u64 = String::from_utf8_lossy(&du_out.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();

        let tree = scan(&ScanOptions::new(dir.path().to_path_buf()), None).unwrap();
        assert!(
            tree.errors.is_empty(),
            "aucune erreur attendue : {:?}",
            tree.errors
        );
        let root_alloc = tree.get(NodeId::ROOT).unwrap().allocated_bytes;
        assert_eq!(root_alloc, du_bytes);
        assert!(tree.find_path(&weird_file).is_some());
    }
}

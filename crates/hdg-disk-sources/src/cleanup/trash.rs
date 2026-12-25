//! Corbeille FreeDesktop : <https://specifications.freedesktop.org/trash-spec/latest/>.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, FileTimes, Metadata, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use hdg_disk_core::MountTable;
use hdg_disk_core::xdg_dir;

use super::protect::is_plain_absolute;

const STICKY_BIT: u32 = 0o1000;

/// Déplace un fichier, lien symbolique ou dossier vers la corbeille.
///
/// Un élément situé sur un autre volume va dans la corbeille de ce volume (`.Trash-$uid`). Si elle
/// est inutilisable, il est copié dans la corbeille personnelle puis supprimé.
///
/// Le dernier composant n'est jamais suivi : un lien symbolique est déplacé en tant que lien.
pub fn move_to_xdg_trash(path: &Path) -> Result<PathBuf> {
    let source = Source::resolve(path)?;
    let home = TrashDir::home()?;

    if home.device()? != source.meta.dev() {
        // Une corbeille de volume absente ou refusée n'est pas une erreur : la copie prend le relais.
        if let Ok(volume) = TrashDir::for_volume(&source) {
            match volume.store(&source, Transfer::Rename) {
                Err(err) if is_cross_device(&err) => {}
                result => return result,
            }
        }
        return home.store(&source, Transfer::Copy);
    }

    match home.store(&source, Transfer::Rename) {
        Err(err) if is_cross_device(&err) => home.store(&source, Transfer::Copy),
        result => result,
    }
}

/// Corbeille personnelle (`$XDG_DATA_HOME/Trash`).
pub(super) fn home_trash_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("Trash")
}

/// Vide définitivement une corbeille.
pub(super) fn empty_trash(trash: &Path) -> Result<()> {
    for sub in ["files", "info"] {
        let entries = match fs::read_dir(trash.join(sub)) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("lecture de {sub}/")),
        };
        for entry in entries {
            remove_any(&entry?.path())?;
        }
    }
    Ok(())
}

/// Supprime un fichier, un lien (sans toucher à sa cible) ou un répertoire complet.
pub(super) fn remove_any(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
    .with_context(|| format!("suppression de {}", path.display()))
}

/// Élément à déplacer : parent résolu, dernier composant intact.
struct Source {
    path: PathBuf,
    name: OsString,
    meta: Metadata,
}

impl Source {
    fn resolve(path: &Path) -> Result<Self> {
        if !is_plain_absolute(path) {
            bail!("chemin relatif, `.` ou `..` refusé : {}", path.display());
        }
        let meta = fs::symlink_metadata(path)
            .with_context(|| format!("chemin inexistant : {}", path.display()))?;
        let parent = path
            .parent()
            .context("racine impossible à mettre à la corbeille")?;
        let name = path.file_name().context("nom de fichier manquant")?;
        let parent = fs::canonicalize(parent)
            .with_context(|| format!("parent inaccessible : {}", parent.display()))?;
        Ok(Self {
            path: parent.join(name),
            name: name.to_os_string(),
            meta,
        })
    }
}

#[derive(Clone, Copy)]
enum Transfer {
    Rename,
    Copy,
}

struct TrashDir {
    root: PathBuf,
    /// Racine du volume pour une corbeille de volume : `Path=` y est relatif.
    topdir: Option<PathBuf>,
}

impl TrashDir {
    fn home() -> Result<Self> {
        Ok(Self {
            root: home_trash_dir(),
            topdir: None,
        })
    }

    /// Corbeille du volume : `.Trash/$uid` si l'administrateur l'a préparée, sinon `.Trash-$uid`.
    fn for_volume(source: &Source) -> Result<Self> {
        let mounts = MountTable::load();
        let topdir = mounts
            .mount_for_path(&source.path)
            .context("point de montage introuvable")?
            .mount_point
            .clone();
        let uid = unsafe { libc::geteuid() };

        let shared = topdir.join(".Trash");
        let root = match fs::symlink_metadata(&shared) {
            Ok(meta) if meta.is_dir() && meta.mode() & STICKY_BIT != 0 => {
                shared.join(uid.to_string())
            }
            _ => topdir.join(format!(".Trash-{uid}")),
        };

        create_private_dir(&root)?;
        let meta = fs::symlink_metadata(&root)?;
        if !meta.is_dir() || meta.uid() != uid {
            bail!("corbeille de volume non fiable : {}", root.display());
        }
        Ok(Self {
            root,
            topdir: Some(topdir),
        })
    }

    /// Périphérique de la corbeille, ou de son plus proche ancêtre si elle n'existe pas encore.
    fn device(&self) -> Result<u64> {
        self.root
            .ancestors()
            .find_map(|dir| fs::metadata(dir).ok())
            .map(|meta| meta.dev())
            .context("corbeille inaccessible")
    }

    /// Déplace `source` ; en cas d'échec, la source est intacte et la corbeille inchangée.
    fn store(&self, source: &Source, transfer: Transfer) -> Result<PathBuf> {
        let files = self.root.join("files");
        let info = self.root.join("info");
        create_private_dir(&files)?;
        create_private_dir(&info)?;

        let (dest, info_path) = self.reserve(source, &files, &info)?;
        let stored = match transfer {
            Transfer::Rename => fs::rename(&source.path, &dest).map_err(anyhow::Error::from),
            Transfer::Copy => copy_tree(&source.path, &dest, source.meta.dev()).inspect_err(|_| {
                let _ = remove_any(&dest);
            }),
        };
        if let Err(err) = stored {
            let _ = fs::remove_file(&info_path);
            return Err(err.context(format!(
                "mise à la corbeille de {} impossible",
                source.path.display()
            )));
        }

        if matches!(transfer, Transfer::Copy) {
            remove_any(&source.path).with_context(|| {
                format!(
                    "copié dans {}, mais l'original n'a pas pu être supprimé entièrement",
                    dest.display()
                )
            })?;
        }
        Ok(dest)
    }

    /// Réserve un nom libre en créant son `.trashinfo` de façon exclusive.
    fn reserve(&self, source: &Source, files: &Path, info: &Path) -> Result<(PathBuf, PathBuf)> {
        let recorded_path = match &self.topdir {
            Some(topdir) => source.path.strip_prefix(topdir)?,
            None => &source.path,
        };
        let content = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encode(recorded_path),
            jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S")
        );

        let mut counter = 0u32;
        loop {
            let mut name = source.name.clone();
            if counter > 0 {
                name.push(format!(".{counter}"));
            }
            counter += 1;

            let dest = files.join(&name);
            if fs::symlink_metadata(&dest).is_ok() {
                continue;
            }
            name.push(".trashinfo");
            let info_path = info.join(&name);
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&info_path)
            {
                Ok(file) => file,
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err).context("création du .trashinfo"),
            };
            if let Err(err) = file.write_all(content.as_bytes()) {
                let _ = fs::remove_file(&info_path);
                return Err(err).context("écriture du .trashinfo");
            }
            return Ok((dest, info_path));
        }
    }
}

fn is_cross_device(err: &anyhow::Error) -> bool {
    err.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == ErrorKind::CrossesDevices)
}

fn create_private_dir(dir: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("création de {}", dir.display()))
}

/// Copie fidèle : liens symboliques conservés, droits et dates repris.
///
/// Refuse les fichiers spéciaux et les montages imbriqués plutôt que de les perdre.
fn copy_tree(src: &Path, dst: &Path, device: u64) -> Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.dev() != device {
        bail!("{} est un autre volume monté", src.display());
    }
    let kind = meta.file_type();
    if kind.is_symlink() {
        return Ok(std::os::unix::fs::symlink(fs::read_link(src)?, dst)?);
    }
    if kind.is_dir() {
        create_private_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()), device)?;
        }
    } else if kind.is_file() {
        fs::copy(src, dst).with_context(|| format!("copie de {}", src.display()))?;
    } else {
        bail!("{} est un fichier spécial", src.display());
    }

    let times = FileTimes::new()
        .set_accessed(meta.accessed()?)
        .set_modified(meta.modified()?);
    // Les dates d'abord : un fichier sans droit de lecture ne pourrait plus être ouvert ensuite.
    fs::set_permissions(dst, fs::Permissions::from_mode(0o700))?;
    File::open(dst)?.set_times(times)?;
    fs::set_permissions(dst, meta.permissions())?;
    Ok(())
}

fn percent_encode(path: &Path) -> String {
    let bytes = OsStr::as_bytes(path.as_os_str());
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' => {
                out.push(b as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::time::{Duration, SystemTime};

    use super::*;

    fn trash_in(dir: &Path) -> TrashDir {
        TrashDir {
            root: dir.join("Trash"),
            topdir: None,
        }
    }

    #[test]
    fn creates_trashinfo_and_never_overwrites() {
        let tmp = tempfile::tempdir().unwrap();
        let trash = trash_in(tmp.path());
        let file = tmp.path().join("old cache.bin");

        for expected in ["old cache.bin", "old cache.bin.1"] {
            fs::write(&file, expected).unwrap();
            let source = Source::resolve(&file).unwrap();
            let dest = trash.store(&source, Transfer::Rename).unwrap();
            assert!(!file.exists());
            assert_eq!(dest, trash.root.join("files").join(expected));
            assert_eq!(fs::read_to_string(&dest).unwrap(), expected);
        }

        let info = fs::read_to_string(trash.root.join("info/old cache.bin.trashinfo")).unwrap();
        assert!(info.starts_with("[Trash Info]\nPath=/"));
        assert!(info.contains("old%20cache.bin\n"));
    }

    #[test]
    fn volume_trash_records_relative_path() {
        let tmp = tempfile::tempdir().unwrap();
        let top = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir(top.join("data")).unwrap();
        fs::write(top.join("data/f"), b"x").unwrap();
        let trash = TrashDir {
            root: top.join(".Trash-1000"),
            topdir: Some(top.clone()),
        };

        let source = Source::resolve(&top.join("data/f")).unwrap();
        trash.store(&source, Transfer::Rename).unwrap();
        let info = fs::read_to_string(trash.root.join("info/f.trashinfo")).unwrap();
        assert!(info.contains("\nPath=data/f\n"));
    }

    #[test]
    fn moves_symlink_without_touching_target() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("Cargo.toml");
        fs::write(&target, b"[package]").unwrap();
        let link = tmp.path().join("cache_link");

        for transfer in [Transfer::Rename, Transfer::Copy] {
            symlink(&target, &link).unwrap();
            let source = Source::resolve(&link).unwrap();
            let dest = trash_in(tmp.path()).store(&source, transfer).unwrap();
            assert!(fs::symlink_metadata(&link).is_err());
            assert_eq!(fs::read_link(&dest).unwrap(), target);
            assert!(target.exists());
        }
    }

    #[test]
    fn copy_preserves_links_modes_and_dates() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        fs::create_dir(&dir).unwrap();
        let file = dir.join("secret");
        fs::write(&file, b"x").unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        File::open(&file)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old))
            .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        symlink("/absent", dir.join("dead")).unwrap();
        symlink("..", dir.join("loop")).unwrap();

        let source = Source::resolve(&dir).unwrap();
        let dest = trash_in(tmp.path()).store(&source, Transfer::Copy).unwrap();

        assert!(!dir.exists());
        let meta = fs::metadata(dest.join("secret")).unwrap();
        assert_eq!(meta.modified().unwrap(), old);
        assert_eq!(meta.mode() & 0o777, 0o400);
        assert_eq!(
            fs::read_link(dest.join("dead")).unwrap(),
            Path::new("/absent")
        );
        assert_eq!(fs::read_link(dest.join("loop")).unwrap(), Path::new(".."));
    }

    #[test]
    fn failed_copy_leaves_source_and_trash_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let trash = trash_in(tmp.path());
        let dir = tmp.path().join("cache");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a"), b"x").unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(dir.join("sock")).unwrap();

        let source = Source::resolve(&dir).unwrap();
        let err = trash.store(&source, Transfer::Copy).unwrap_err();

        assert!(format!("{err:#}").contains("fichier spécial"));
        assert!(dir.join("a").exists());
        for sub in ["files", "info"] {
            assert_eq!(fs::read_dir(trash.root.join(sub)).unwrap().count(), 0);
        }
    }

    #[test]
    fn empty_trash_removes_links_but_not_their_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("projet");
        fs::create_dir(&target).unwrap();
        let trash = trash_in(tmp.path());
        let link = tmp.path().join("lien");
        symlink(&target, &link).unwrap();
        trash
            .store(&Source::resolve(&link).unwrap(), Transfer::Rename)
            .unwrap();

        empty_trash(&trash.root).unwrap();

        assert!(target.exists());
        assert_eq!(fs::read_dir(trash.root.join("files")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(trash.root.join("info")).unwrap().count(), 0);
    }
}

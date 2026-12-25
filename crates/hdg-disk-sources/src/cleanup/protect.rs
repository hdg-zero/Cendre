//! Garde-fous : chemins protégés et processus actifs.

use std::path::{Component, Path, PathBuf};
use std::{fs, io};

use crate::pacman::PacmanDb;

/// Zones système jamais supprimées directement.
const PROTECTED_PREFIXES: &[&str] = &[
    "/usr",
    "/etc",
    "/opt",
    "/boot",
    "/root",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/proc",
    "/sys",
    "/dev",
    "/run",
    "/var/lib",
    "/.snapshots",
    "/timeshift-btrfs",
];

/// Secrets de l'utilisateur, relatifs à son dossier personnel.
const SENSITIVE_HOME_DIRS: &[&str] =
    &[".ssh", ".gnupg", ".password-store", ".local/share/keyrings"];

/// Identité de l'appelant, injectable pour les tests.
struct Caller {
    home: Option<PathBuf>,
    is_root: bool,
}

impl Caller {
    fn current() -> Self {
        Self {
            home: std::env::var_os("HOME").map(PathBuf::from),
            is_root: unsafe { libc::geteuid() } == 0,
        }
    }
}

/// Vérifie qu'un chemin n'est pas protégé contre la suppression directe.
///
/// Refuse systématiquement :
/// - tout chemin relatif ou contenant `.` / `..`
/// - `/`, les zones de `PROTECTED_PREFIXES` et leurs ancêtres
/// - le dossier personnel, ses secrets (`SENSITIVE_HOME_DIRS`) et leurs ancêtres
/// - `/home` et le dossier d'un autre utilisateur (ou tout `/home` en tant que root)
/// - tout fichier d'un paquet pacman et tout répertoire qui en contient
///
/// La vérification porte aussi sur le chemin dont le parent est résolu, sans jamais suivre le
/// dernier composant.
pub fn is_protected_path(path: &Path, pacman: &PacmanDb) -> bool {
    is_protected_for(path, pacman, &Caller::current())
}

fn is_protected_for(path: &Path, pacman: &PacmanDb, caller: &Caller) -> bool {
    if !is_plain_absolute(path) || is_protected_lexical(path, pacman, caller) {
        return true;
    }
    match resolve_parent(path) {
        Ok(resolved) => resolved != path && is_protected_lexical(&resolved, pacman, caller),
        Err(_) => true,
    }
}

/// Chemin absolu sans composant `.` ni `..`.
pub(super) fn is_plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

/// Résout l'ancêtre existant le plus proche, sans canonicaliser le dernier composant.
fn resolve_parent(path: &Path) -> io::Result<PathBuf> {
    for ancestor in path.ancestors().skip(1) {
        if fs::symlink_metadata(ancestor).is_ok() {
            let suffix = path.strip_prefix(ancestor).unwrap_or(path);
            return Ok(fs::canonicalize(ancestor)?.join(suffix));
        }
    }
    Ok(path.to_path_buf())
}

/// Vrai si supprimer `path` toucherait `zone` : l'un contient l'autre.
fn overlaps(path: &Path, zone: &Path) -> bool {
    path.starts_with(zone) || zone.starts_with(path)
}

fn is_protected_lexical(path: &Path, pacman: &PacmanDb, caller: &Caller) -> bool {
    if PROTECTED_PREFIXES
        .iter()
        .any(|zone| overlaps(path, Path::new(zone)))
    {
        return true;
    }

    if let Some(home) = &caller.home
        && (home.starts_with(path)
            || SENSITIVE_HOME_DIRS
                .iter()
                .any(|dir| overlaps(path, &home.join(dir))))
    {
        return true;
    }

    if path.starts_with("/home") {
        let in_own_home = caller
            .home
            .as_ref()
            .is_some_and(|home| home.starts_with("/home") && path.starts_with(home));
        if caller.is_root || !in_own_home {
            return true;
        }
    }

    pacman.owner_of(path).is_some() || pacman.owns_files_under(path)
}

/// Vérifie si l'un des processus donnés tourne actuellement via `/proc/*/comm`.
pub fn is_process_running(names: &[&str]) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(pid_str) = fname.to_str() else {
            continue;
        };
        if !pid_str.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
            let trimmed = comm.trim();
            if names.iter().any(|n| trimmed.eq_ignore_ascii_case(n)) {
                return true;
            }
        }
    }
    false
}

/// Programme dont les données ne doivent pas être supprimées pendant qu'il tourne.
struct RunningApp {
    label: &'static str,
    /// Noms exacts de ses répertoires de cache ou de configuration.
    dirs: &'static [&'static str],
    processes: &'static [&'static str],
}

const GUARDED_APPS: &[RunningApp] = &[
    RunningApp {
        label: "Firefox",
        dirs: &["mozilla", ".mozilla", "firefox"],
        processes: &["firefox", "firefox-esr", "firefox-bin"],
    },
    RunningApp {
        label: "Chromium/Chrome",
        dirs: &["chromium", "google-chrome"],
        processes: &["chromium", "chrome", "google-chrome"],
    },
    RunningApp {
        label: "Brave",
        dirs: &["BraveSoftware"],
        processes: &["brave", "brave-browser"],
    },
    RunningApp {
        label: "VS Code/Codium",
        dirs: &["Code", "Code - OSS", "VSCodium", ".vscode", ".vscode-oss"],
        processes: &["code", "code-oss", "codium"],
    },
];

/// Avertit si un programme dont `path` contient les données est en cours d'exécution.
pub(super) fn active_warning_for_path(path: &Path) -> Option<String> {
    guarded_apps(path)
        .find(|app| is_process_running(app.processes))
        .map(|app| format!("Attention : {} est actuellement ouvert.", app.label))
}

/// Programmes dont `path` est, ou contient directement, un répertoire de données.
///
/// Des composants entiers sont comparés : `~/code/projet` n'appartient pas à VS Code.
fn guarded_apps(path: &Path) -> impl Iterator<Item = &'static RunningApp> {
    GUARDED_APPS.iter().filter(move |app| {
        app.dirs.iter().any(|dir| {
            path.components().any(|part| part.as_os_str() == *dir) || path.join(dir).is_dir()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let pacman_dir = tmp.path().join("pacman");
        fs::create_dir_all(pacman_dir.join("bash-5.2-1")).unwrap();
        fs::write(
            pacman_dir.join("bash-5.2-1/desc"),
            "%NAME%\nbash\n%VERSION%\n5.2-1\n",
        )
        .unwrap();
        let pkg_file = tmp.path().join("owned_by_pkg");
        fs::write(&pkg_file, b"bin").unwrap();
        let rel_pkg = pkg_file
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string();
        fs::write(
            pacman_dir.join("bash-5.2-1/files"),
            format!("%FILES%\n{rel_pkg}\n"),
        )
        .unwrap();
        let db = PacmanDb::load_from(&pacman_dir);

        assert!(is_protected_path(Path::new("/"), &db));
        assert!(is_protected_path(Path::new("/usr/bin/ls"), &db));
        assert!(is_protected_path(Path::new("/etc/fstab"), &db));
        assert!(is_protected_path(Path::new("/boot/vmlinuz-linux"), &db));
        assert!(is_protected_path(Path::new("/root/.bashrc"), &db));
        assert!(is_protected_path(Path::new("/var/lib/pacman/local"), &db));
        assert!(is_protected_path(
            Path::new("/.snapshots/1/snapshot/etc"),
            &db
        ));
        // Contournement via .. et chemins relatifs
        assert!(is_protected_path(
            Path::new("/home/x/../../etc/shadow"),
            &db
        ));
        assert!(is_protected_path(Path::new("relative/path"), &db));
        assert!(is_protected_path(
            Path::new("/home/autre_utilisateur/secret"),
            &db
        ));
        // Ancêtre lien symbolique pointant vers /etc
        let sym_etc = tmp.path().join("sym_etc");
        std::os::unix::fs::symlink("/etc", &sym_etc).unwrap();
        assert!(is_protected_path(&sym_etc.join("shadow"), &db));
        // Fichier possédé par un paquet pacman
        assert!(is_protected_path(&pkg_file, &db));
        // Chemin légitime sous /tmp autorisé
        let ok_cache = tmp.path().join("user_cache/mesa");
        fs::create_dir_all(&ok_cache).unwrap();
        assert!(!is_protected_path(&ok_cache, &db));
    }

    #[test]
    fn home_secrets_and_their_ancestors_are_protected() {
        let db = PacmanDb::default();
        let user = Caller {
            home: Some("/home/jean".into()),
            is_root: false,
        };
        let protected = |p: &str| is_protected_for(Path::new(p), &db, &user);

        for path in [
            "/home/jean",
            "/home/jean/.ssh",
            "/home/jean/.ssh/id_ed25519",
            "/home/jean/.gnupg",
            "/home/jean/.local/share",
            "/home/autre/.cache",
            "/var",
        ] {
            assert!(protected(path), "{path} doit être protégé");
        }
        for path in ["/home/jean/.cache/mesa", "/home/jean/.local/share/Trash"] {
            assert!(!protected(path), "{path} doit être autorisé");
        }

        let root = Caller {
            home: Some("/root".into()),
            is_root: true,
        };
        assert!(is_protected_for(
            Path::new("/home/jean/.cache/mesa"),
            &db,
            &root
        ));
    }

    #[test]
    fn directory_holding_packaged_files_is_protected() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("site-1.0-1");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(pkg.join("desc"), "%NAME%\nsite\n").unwrap();
        fs::write(pkg.join("files"), "%FILES%\nsrv/http/index.html\n").unwrap();
        let db = PacmanDb::load_from(tmp.path());

        assert!(is_protected_path(Path::new("/srv/http"), &db));
        assert!(!is_protected_path(Path::new("/srv/media"), &db));
    }

    #[test]
    fn running_apps_are_matched_by_whole_component() {
        let label = |p: &str| guarded_apps(Path::new(p)).next().map(|app| app.label);
        assert_eq!(label("/home/a/.cache/mozilla/firefox"), Some("Firefox"));
        assert_eq!(label("/home/a/.config/Code/Cache"), Some("VS Code/Codium"));
        assert_eq!(label("/home/a/code/target"), None);
        assert_eq!(label("/home/a/chrome-extension"), None);

        let cache = tempfile::tempdir().unwrap();
        fs::create_dir(cache.path().join("mozilla")).unwrap();
        assert_eq!(label(&cache.path().to_string_lossy()), Some("Firefox"));
    }
}

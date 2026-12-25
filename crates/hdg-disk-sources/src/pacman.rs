//! Lecture directe de la base locale pacman (`/var/lib/pacman/local/*/desc` et `files`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Chemin standard de la base locale pacman sur Arch Linux.
pub const DEFAULT_PACMAN_LOCAL_DIR: &str = "/var/lib/pacman/local";

/// Métadonnées d'un paquet pacman installé.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub installed_size: u64,
    /// `0` = installé explicitement, `1` = installé comme dépendance.
    pub reason: u8,
    pub depends: Vec<String>,
    /// Dépendances optionnelles brutes, au format `nom: description`.
    pub optdepends: Vec<String>,
    pub provides: Vec<String>,
}

/// Index en mémoire de la base locale pacman.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PacmanDb {
    pub packages: Vec<PackageInfo>,
    pub name_to_idx: HashMap<String, usize>,
    /// Chemin normalisé (sans `/` initial, ex: `"usr/bin/ls"`) -> index dans `packages`.
    pub path_to_pkg: HashMap<String, usize>,
}

impl PacmanDb {
    /// Charge `/var/lib/pacman/local` (retourne une base vide si absent, ex: hors Arch).
    pub fn load_default() -> Self {
        Self::load_from(Path::new(DEFAULT_PACMAN_LOCAL_DIR))
    }

    /// Charge une base pacman depuis `local_dir` (injectable pour les tests).
    pub fn load_from(local_dir: &Path) -> Self {
        let mut db = Self::default();
        let Ok(entries) = fs::read_dir(local_dir) else {
            return db;
        };

        for entry in entries.flatten() {
            let pkg_dir = entry.path();
            if !pkg_dir.is_dir() {
                continue;
            }
            let desc_path = pkg_dir.join("desc");
            let Ok(desc_str) = fs::read_to_string(&desc_path) else {
                continue;
            };
            let Some(info) = parse_desc(&desc_str) else {
                continue;
            };

            let idx = db.packages.len();
            db.name_to_idx.insert(info.name.clone(), idx);
            if let Ok(files) = fs::read_to_string(pkg_dir.join("files")) {
                db.path_to_pkg
                    .extend(parse_files(&files).map(|path| (path.to_string(), idx)));
            }
            db.packages.push(info);
        }

        db
    }

    /// Retourne le paquet propriétaire exact d'un chemin absolu ou relatif.
    pub fn owner_of(&self, path: &Path) -> Option<&PackageInfo> {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim_start_matches('/');
        self.path_to_pkg
            .get(trimmed)
            .and_then(|&idx| self.packages.get(idx))
    }

    /// Retourne un paquet installé par son nom exact.
    pub fn package_by_name(&self, name: &str) -> Option<&PackageInfo> {
        self.name_to_idx
            .get(name)
            .and_then(|&idx| self.packages.get(idx))
    }

    /// Indique si un paquet possède au moins un fichier sous le répertoire `dir`.
    pub fn owns_files_under(&self, dir: &Path) -> bool {
        let raw = dir.to_string_lossy();
        let prefix = format!("{}/", raw.trim_matches('/'));
        self.path_to_pkg.keys().any(|p| p.starts_with(&prefix))
    }

    /// Retourne les paquets installés comme dépendances (`reason == 1`) qui ne sont plus
    /// requis, même optionnellement, par un paquet installé (équivalent `pacman -Qdtq`).
    pub fn find_orphans(&self) -> Vec<&PackageInfo> {
        let mut required: HashSet<&str> = HashSet::new();
        for pkg in &self.packages {
            for dep in pkg.depends.iter().chain(&pkg.optdepends) {
                required.insert(dependency_name(dep));
            }
        }

        let mut orphans: Vec<&PackageInfo> = self
            .packages
            .iter()
            .filter(|pkg| {
                if pkg.reason != 1 {
                    return false;
                }
                if required.contains(pkg.name.as_str()) {
                    return false;
                }
                !pkg.provides
                    .iter()
                    .any(|p| required.contains(dependency_name(p)))
            })
            .collect();

        orphans.sort_unstable_by_key(|p| std::cmp::Reverse(p.installed_size));
        orphans
    }

    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
    }
}

/// Extrait le nom d'une dépendance `nom>=version` ou `nom: description`.
fn dependency_name(dep: &str) -> &str {
    dep.split(['>', '<', '=', ':']).next().unwrap_or(dep).trim()
}

fn parse_desc(content: &str) -> Option<PackageInfo> {
    let mut name = String::new();
    let mut version = String::new();
    let mut installed_size = 0u64;
    let mut reason = 0u8;
    let mut depends = Vec::new();
    let mut optdepends = Vec::new();
    let mut provides = Vec::new();

    let mut section = "";
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            section = "";
            continue;
        }
        if line.starts_with('%') && line.ends_with('%') {
            section = line;
            continue;
        }
        match section {
            "%NAME%" => name = line.to_string(),
            "%VERSION%" => version = line.to_string(),
            "%SIZE%" => installed_size = line.parse().unwrap_or(0),
            "%REASON%" => reason = line.parse().unwrap_or(0),
            "%DEPENDS%" => depends.push(line.to_string()),
            "%OPTDEPENDS%" => optdepends.push(line.to_string()),
            "%PROVIDES%" => provides.push(line.to_string()),
            _ => {}
        }
    }

    if name.is_empty() {
        return None;
    }

    Some(PackageInfo {
        name,
        version,
        installed_size,
        reason,
        depends,
        optdepends,
        provides,
    })
}

/// Fichiers de la section `%FILES%`.
///
/// Les répertoires, terminés par `/`, sont écartés : `filesystem` s'approprierait tout `/usr`.
fn parse_files(content: &str) -> impl Iterator<Item = &str> {
    content
        .lines()
        .skip_while(|line| *line != "%FILES%")
        .skip(1)
        .take_while(|line| !line.is_empty() && !line.starts_with('%'))
        .filter(|line| !line.ends_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_pkg(dir: &Path, full_id: &str, desc: &str, files: &str) {
        let p = dir.join(full_id);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("desc"), desc).unwrap();
        fs::write(p.join("files"), files).unwrap();
    }

    #[test]
    fn parses_packages_owners_and_orphans() {
        let tmp = tempfile::tempdir().unwrap();
        write_pkg(
            tmp.path(),
            "ripgrep-14.1.0-1",
            "%NAME%\nripgrep\n\n%VERSION%\n14.1.0-1\n\n%SIZE%\n5000000\n\n%DEPENDS%\npcre2>=10.0\n",
            "%FILES%\nusr/\nusr/bin/\nusr/bin/rg\n",
        );
        write_pkg(
            tmp.path(),
            "pcre2-10.44-1",
            "%NAME%\npcre2\n\n%VERSION%\n10.44-1\n\n%SIZE%\n2000000\n\n%REASON%\n1\n",
            "%FILES%\nusr/lib/libpcre2-8.so\n",
        );
        write_pkg(
            tmp.path(),
            "unused-lib-1.0-1",
            "%NAME%\nunused-lib\n\n%VERSION%\n1.0-1\n\n%SIZE%\n8000000\n\n%REASON%\n1\n",
            "%FILES%\nusr/lib/libunused.so\n",
        );

        let db = PacmanDb::load_from(tmp.path());
        assert_eq!(db.packages.len(), 3);
        let owner = db.owner_of(Path::new("/usr/bin/rg")).unwrap();
        assert_eq!(owner.name, "ripgrep");
        assert!(db.owner_of(Path::new("/usr/bin")).is_none());

        let orphans = db.find_orphans();
        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0].name, "unused-lib");
    }

    #[test]
    fn optional_dependencies_are_not_orphans() {
        let tmp = tempfile::tempdir().unwrap();
        write_pkg(
            tmp.path(),
            "player-1.0-1",
            "%NAME%\nplayer\n\n%VERSION%\n1.0-1\n\n%OPTDEPENDS%\ncodec: lecture vidéo\nplugin>=2: extensions\n",
            "%FILES%\n",
        );
        for name in ["codec", "plugin", "unused"] {
            write_pkg(
                tmp.path(),
                &format!("{name}-2.0-1"),
                &format!("%NAME%\n{name}\n\n%VERSION%\n2.0-1\n\n%REASON%\n1\n"),
                "%FILES%\n",
            );
        }

        let db = PacmanDb::load_from(tmp.path());
        let names: Vec<&str> = db.find_orphans().iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["unused"]);
    }

    #[test]
    fn detects_packaged_files_under_directory() {
        let tmp = tempfile::tempdir().unwrap();
        write_pkg(
            tmp.path(),
            "site-1.0-1",
            "%NAME%\nsite\n\n%VERSION%\n1.0-1\n",
            "%FILES%\nsrv/\nsrv/http/\nsrv/http/index.html\n",
        );

        let db = PacmanDb::load_from(tmp.path());
        assert!(db.owns_files_under(Path::new("/srv")));
        assert!(db.owns_files_under(Path::new("/srv/http")));
        assert!(!db.owns_files_under(Path::new("/srv/ht")));
    }
}

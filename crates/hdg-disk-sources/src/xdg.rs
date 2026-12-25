//! Résolution des chemins XDG utilisateur (Couche 4 : confiance Moyenne).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use hdg_disk_core::Confidence;
use serde::{Deserialize, Serialize};

use crate::pacman::PacmanDb;

/// Table d'alias configurable (intégrée + `~/.config/hdg-disk/aliases.toml`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AliasTable {
    #[serde(default)]
    pub aliases: HashMap<String, String>,
}

impl AliasTable {
    pub fn with_builtins() -> Self {
        let mut aliases = HashMap::new();
        let defaults = [
            (".mozilla", "firefox"),
            ("mozilla", "firefox"),
            ("thumbnails", "miniatures-session"),
            ("mesa_shader_cache", "mesa"),
            ("mesa_shader_cache_db", "mesa"),
            ("radv_builtin_shaders", "mesa"),
            ("fontconfig", "fontconfig"),
            ("pip", "python-pip"),
            ("uv", "uv"),
            ("sccache", "sccache"),
            ("go-build", "go"),
            ("paru", "paru"),
            ("yay", "yay"),
            ("chromium", "chromium"),
            ("google-chrome", "google-chrome"),
            ("bravesoftware", "brave"),
            ("vivaldi", "vivaldi"),
            ("code", "vscode"),
            ("codium", "vscodium"),
            ("zen", "zen-browser"),
            ("blender", "blender"),
            ("godot", "godot"),
            ("lutris", "lutris"),
            ("heroic", "heroic"),
            ("steam", "steam"),
            ("flatpak", "flatpak"),
            ("containers", "podman"),
            ("libvirt", "libvirt"),
            ("trash", "corbeille"),
            ("hdg-disk", "hdg-disk"),
        ];
        for (k, v) in defaults {
            aliases.insert(k.to_string(), v.to_string());
        }
        Self { aliases }
    }

    pub fn load_with_file(path: &Path) -> Self {
        let mut table = Self::with_builtins();
        if let Ok(content) = fs::read_to_string(path)
            && let Ok(user_table) = toml::from_str::<AliasTable>(&content)
        {
            for (k, v) in user_table.aliases {
                table.aliases.insert(k.to_lowercase(), v);
            }
        }
        table
    }
}

/// Ajoute un alias au fichier de l'utilisateur, sans y recopier la table intégrée.
pub fn save_user_alias(path: &Path, key: &str, owner: &str) -> Result<()> {
    let mut table: AliasTable = match fs::read_to_string(path) {
        Ok(content) => toml::from_str(&content)
            .with_context(|| format!("{} est invalide : corrigez-le d'abord", path.display()))?,
        Err(err) if err.kind() == ErrorKind::NotFound => AliasTable::default(),
        Err(err) => return Err(err).with_context(|| format!("lecture de {}", path.display())),
    };
    table.aliases.insert(key.to_lowercase(), owner.to_string());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, toml::to_string_pretty(&table)?)
        .with_context(|| format!("écriture de {}", path.display()))
}

/// Fichier d'alias de l'utilisateur (`~/.config/hdg-disk/aliases.toml`).
pub fn user_alias_path(home: &Path) -> PathBuf {
    home.join(".config/hdg-disk/aliases.toml")
}

/// Entrée extraite d'un fichier `.desktop`.
#[derive(Debug, Clone)]
pub struct DesktopEntry {
    pub name: String,
    pub exec_bin: Option<String>,
    pub startup_wm_class: Option<String>,
    pub desktop_id: String,
}

enum AppKey<'a> {
    /// Nom de dossier, à rapprocher d'une application.
    Name(&'a OsStr),
    /// Identifiant d'application Flatpak, qui se suffit à lui-même.
    Flatpak(&'a OsStr),
}

/// Résultat d'une résolution XDG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdgResolution {
    pub owner: String,
    pub confidence: Confidence,
    pub detail: String,
}

/// Résolveur de chemins XDG (`~/.cache/<x>`, `~/.config/<x>`, `~/.local/share/<x>`, `~/.var/app/<id>`).
#[derive(Debug, Clone)]
pub struct XdgResolver {
    home: PathBuf,
    aliases: AliasTable,
    desktop_entries: Vec<DesktopEntry>,
    bin_dirs: Vec<PathBuf>,
    package_names: HashMap<String, String>,
    bin_to_pkg: HashMap<String, String>,
}

impl XdgResolver {
    pub fn load(home: &Path, pacman: &PacmanDb) -> Self {
        let alias_path = user_alias_path(home);
        let app_dirs = vec![
            PathBuf::from("/usr/share/applications"),
            home.join(".local/share/applications"),
        ];
        let bin_dirs = vec![PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")];
        Self::load_with_dirs(home, &app_dirs, &bin_dirs, &alias_path, pacman)
    }

    pub fn load_with_dirs(
        home: &Path,
        app_dirs: &[PathBuf],
        bin_dirs: &[PathBuf],
        alias_path: &Path,
        pacman: &PacmanDb,
    ) -> Self {
        let aliases = AliasTable::load_with_file(alias_path);
        let mut desktop_entries = Vec::new();
        for dir in app_dirs {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("desktop")
                        && let Some(de) = parse_desktop_file(&p)
                    {
                        desktop_entries.push(de);
                    }
                }
            }
        }

        let mut package_names = HashMap::new();
        let mut bin_to_pkg = HashMap::new();
        for pkg in &pacman.packages {
            package_names.insert(pkg.name.to_lowercase(), pkg.name.clone());
        }
        for (path, &idx) in &pacman.path_to_pkg {
            if let Some(bin) = path.strip_prefix("usr/bin/")
                && !bin.contains('/')
            {
                bin_to_pkg.insert(bin.to_lowercase(), pacman.packages[idx].name.clone());
            }
        }

        Self {
            home: home.to_path_buf(),
            aliases,
            desktop_entries,
            bin_dirs: bin_dirs.to_vec(),
            package_names,
            bin_to_pkg,
        }
    }

    /// Résout un chemin utilisateur vers un propriétaire probable (couche 4).
    pub fn resolve_path(&self, path: &Path) -> Option<XdgResolution> {
        let (key, _) = self.app_key(path)?;
        match key {
            AppKey::Flatpak(app_id) => Some(XdgResolution {
                owner: format!("flatpak:{}", app_id.to_string_lossy()),
                confidence: Confidence::Medium,
                detail: "Identifiant Flatpak (~/.var/app)".to_string(),
            }),
            AppKey::Name(name) => self.resolve_key(&name.to_string_lossy()),
        }
    }

    /// Indique si `path` est la racine des données d'une application (`~/.cache/<x>`).
    ///
    /// Tout ce qu'elle contient se résout de la même façon.
    pub fn is_app_root(&self, path: &Path) -> bool {
        self.app_key(path).is_some_and(|(_, is_root)| is_root)
    }

    /// Application que désigne la position de `path` dans le répertoire personnel, et si `path`
    /// en est la racine.
    fn app_key<'p>(&self, path: &'p Path) -> Option<(AppKey<'p>, bool)> {
        let mut parts = path
            .strip_prefix(&self.home)
            .ok()?
            .components()
            .map(|part| part.as_os_str());
        let first = parts.next()?;
        let key = match first.to_str() {
            Some(".cache" | ".config") => AppKey::Name(parts.next()?),
            Some(".local") => match parts.next()?.to_str()? {
                "share" | "state" => AppKey::Name(parts.next()?),
                _ => return None,
            },
            Some(".var") => match parts.next()?.to_str()? {
                "app" => AppKey::Flatpak(parts.next()?),
                _ => return None,
            },
            _ if first.as_encoded_bytes().starts_with(b".") => AppKey::Name(first),
            _ => return None,
        };
        Some((key, parts.next().is_none()))
    }

    /// Résout un identifiant XDG `<x>` selon l'ordre du dossier :
    /// 1) Table d'alias, 2) `.desktop` (`StartupWMClass`/`Exec`), 3) binaire `/usr/bin/<x>`, 4) paquet pacman.
    pub fn resolve_key(&self, raw_key: &str) -> Option<XdgResolution> {
        let lower = raw_key.to_lowercase();
        let stripped = lower.trim_start_matches('.').to_string();

        if let Some(alias) = self
            .aliases
            .aliases
            .get(&lower)
            .or_else(|| self.aliases.aliases.get(&stripped))
        {
            return Some(XdgResolution {
                owner: alias.clone(),
                confidence: Confidence::Medium,
                detail: format!("Alias XDG ({raw_key})"),
            });
        }

        for de in &self.desktop_entries {
            let wm_match = de
                .startup_wm_class
                .as_ref()
                .is_some_and(|w| w.eq_ignore_ascii_case(&stripped));
            let exec_match = de
                .exec_bin
                .as_ref()
                .is_some_and(|e| e.eq_ignore_ascii_case(&stripped));
            let id_match = de.desktop_id.eq_ignore_ascii_case(&stripped);
            if wm_match || exec_match || id_match {
                let owner = de
                    .exec_bin
                    .as_ref()
                    .and_then(|bin| self.bin_to_pkg.get(&bin.to_lowercase()))
                    .cloned()
                    .unwrap_or_else(|| {
                        de.exec_bin
                            .clone()
                            .unwrap_or_else(|| de.name.to_lowercase())
                    });
                return Some(XdgResolution {
                    owner,
                    confidence: Confidence::Medium,
                    detail: format!("Fichier .desktop ({})", de.desktop_id),
                });
            }
        }

        if let Some(pkg) = self.bin_to_pkg.get(&stripped) {
            return Some(XdgResolution {
                owner: pkg.clone(),
                confidence: Confidence::Medium,
                detail: format!("Binaire /usr/bin/{stripped} → paquet {pkg}"),
            });
        }

        for bin_dir in &self.bin_dirs {
            if bin_dir.join(&stripped).exists() {
                return Some(XdgResolution {
                    owner: stripped,
                    confidence: Confidence::Medium,
                    detail: format!("Binaire dans {}", bin_dir.display()),
                });
            }
        }

        if let Some(pkg) = self.package_names.get(&stripped) {
            return Some(XdgResolution {
                owner: pkg.clone(),
                confidence: Confidence::Medium,
                detail: format!("Nom de paquet pacman ({pkg})"),
            });
        }

        None
    }
}

fn parse_desktop_file(path: &Path) -> Option<DesktopEntry> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut exec_bin = None;
    let mut startup_wm_class = None;

    for raw in content.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "Name" if name.is_none() => name = Some(v.trim().to_string()),
                "Exec" if exec_bin.is_none() => {
                    let cmd = v
                        .split_whitespace()
                        .find(|tok| !tok.contains('=') && !matches!(*tok, "env" | "/usr/bin/env"))
                        .unwrap_or("")
                        .trim_matches('"');
                    let bin = Path::new(cmd)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned());
                    exec_bin = bin;
                }
                "StartupWMClass" => startup_wm_class = Some(v.trim().to_string()),
                _ => {}
            }
        }
    }

    let desktop_id = path.file_stem()?.to_string_lossy().into_owned();
    Some(DesktopEntry {
        name: name.unwrap_or_else(|| desktop_id.clone()),
        exec_bin,
        startup_wm_class,
        desktop_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_aliases_flatpak_and_desktop() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let apps = tmp.path().join("apps");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&apps).unwrap();

        fs::write(
            apps.join("org.example.Editor.desktop"),
            "[Desktop Entry]\nName=SuperEdit\nExec=env GDK_BACKEND=x11 /usr/bin/superedit %F\nStartupWMClass=SuperEditClass\n",
        )
        .unwrap();

        let pacman_dir = tmp.path().join("pacman");
        fs::create_dir_all(pacman_dir.join("superedit-pkg-1.0-1")).unwrap();
        fs::write(
            pacman_dir.join("superedit-pkg-1.0-1/desc"),
            "%NAME%\nsuperedit-pkg\n%VERSION%\n1.0-1\n",
        )
        .unwrap();
        fs::write(
            pacman_dir.join("superedit-pkg-1.0-1/files"),
            "%FILES%\nusr/bin/superedit\n",
        )
        .unwrap();

        let db = PacmanDb::load_from(&pacman_dir);
        let resolver =
            XdgResolver::load_with_dirs(&home, &[apps], &[], &tmp.path().join("aliases.toml"), &db);

        let moz = resolver
            .resolve_path(&home.join(".mozilla/firefox"))
            .unwrap();
        assert_eq!(moz.owner, "firefox");

        let fp = resolver
            .resolve_path(&home.join(".var/app/org.blender.Blender/cache"))
            .unwrap();
        assert_eq!(fp.owner, "flatpak:org.blender.Blender");

        let de = resolver
            .resolve_path(&home.join(".cache/SuperEditClass"))
            .unwrap();
        assert_eq!(de.owner, "superedit-pkg");

        for (path, is_root) in [
            (".mozilla", true),
            (".mozilla/firefox", false),
            (".cache", false),
            (".cache/uv", true),
            (".local/share/uv", true),
            (".local/bin", false),
            (".var/app/org.blender.Blender", true),
            ("Documents", false),
        ] {
            assert_eq!(resolver.is_app_root(&home.join(path)), is_root, "{path}");
        }
    }

    #[test]
    fn user_aliases_are_added_without_losing_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = user_alias_path(tmp.path());
        save_user_alias(&path, "Outil", "mon-outil").unwrap();
        save_user_alias(&path, "autre", "autre-paquet").unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(!written.contains("firefox"), "table intégrée recopiée");
        let table = AliasTable::load_with_file(&path);
        assert_eq!(table.aliases["outil"], "mon-outil");
        assert_eq!(table.aliases["autre"], "autre-paquet");
        assert_eq!(table.aliases["mozilla"], "firefox");

        fs::write(&path, "[aliases").unwrap();
        assert!(save_user_alias(&path, "x", "y").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "[aliases");
    }
}

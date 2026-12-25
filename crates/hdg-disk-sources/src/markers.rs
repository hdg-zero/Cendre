//! Détection des marqueurs de projet (couche 3 : confiance forte).

use std::fs;
use std::path::Path;

use hdg_disk_core::{FileKind, NodeId, ScanTree};

/// Projet ou cache reconnu à un fichier marqueur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMarker {
    pub owner_label: String,
    /// Le contenu entier est régénérable : inutile d'y chercher d'autres projets.
    pub is_artifact_dir: bool,
}

/// Arborescences du système, dont les sources installées ne sont pas des projets.
const SYSTEM_DIRS: [&str; 4] = ["/usr", "/etc", "/opt", "/var"];

/// Projets reconnus à un fichier de leur racine, par ordre de priorité.
const PROJECT_FILES: [(&str, &str); 7] = [
    ("Cargo.toml", "projet cargo"),
    ("package.json", "projet node"),
    ("project.godot", "projet godot"),
    ("go.mod", "projet go"),
    ("pyproject.toml", "projet python"),
    ("CMakeLists.txt", "projet cmake"),
    (".git", "dépôt git"),
];

/// Reconnaît le répertoire `id`, de chemin `path`, aux noms présents dans l'arbre scanné.
///
/// Seul le manifeste d'un projet reconnu est lu sur disque.
pub fn detect_project_marker(tree: &ScanTree, id: NodeId, path: &Path) -> Option<ProjectMarker> {
    if SYSTEM_DIRS.iter().any(|dir| path.starts_with(dir)) {
        return None;
    }
    let name = path.file_name()?.to_string_lossy();
    if let Some(artifact) = detect_artifact_dir(tree, id, path, &name) {
        return Some(artifact);
    }

    let rank = tree
        .children(id)
        .filter_map(|child| {
            let child_name = tree.node_name_bytes(child);
            PROJECT_FILES
                .iter()
                .position(|(file, _)| file.as_bytes() == child_name)
        })
        .min()?;
    let (file, label) = PROJECT_FILES[rank];
    let project = manifest_name(&path.join(file)).unwrap_or_else(|| name.into_owned());
    Some(ProjectMarker {
        owner_label: format!("{label}: {project}"),
        is_artifact_dir: false,
    })
}

/// Dossiers régénérables : artefacts du projet parent ou répertoire portant `CACHEDIR.TAG`.
fn detect_artifact_dir(
    tree: &ScanTree,
    id: NodeId,
    path: &Path,
    name: &str,
) -> Option<ProjectMarker> {
    let (tool, manifests): (&str, &[&str]) = match name {
        "target" => ("cargo", &["Cargo.toml"]),
        "node_modules" => ("npm", &["package.json"]),
        ".venv" | "venv" => ("python", &["pyproject.toml", "requirements.txt"]),
        _ => ("", &[]),
    };
    let artifact = |owner_label| {
        Some(ProjectMarker {
            owner_label,
            is_artifact_dir: true,
        })
    };

    let parent = tree.get(id).map(|node| NodeId(node.parent))?;
    if let Some(parent_path) = path.parent()
        && let Some(manifest) = manifests.iter().find(|file| has_file(tree, parent, file))
    {
        let project = manifest_name(&parent_path.join(manifest))
            .or_else(|| file_name(parent_path))
            .unwrap_or_else(|| "inconnu".to_string());
        return artifact(format!("{tool} ({project})"));
    }
    if !has_file(tree, id, "CACHEDIR.TAG") {
        return None;
    }
    match path.parent().and_then(file_name) {
        Some(project) if tool == "cargo" => artifact(format!("cargo ({project})")),
        _ => artifact(format!("cache ({name})")),
    }
}

fn has_file(tree: &ScanTree, dir: NodeId, name: &str) -> bool {
    tree.children(dir).any(|child| {
        tree.node_name_bytes(child) == name.as_bytes()
            && tree
                .get(child)
                .is_some_and(|node| node.kind == FileKind::File)
    })
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// Nom déclaré par un `Cargo.toml` ou un `package.json`.
fn manifest_name(path: &Path) -> Option<String> {
    match path.file_name()?.to_str()? {
        "Cargo.toml" => parse_cargo_package_name(path),
        "package.json" => parse_package_json_name(path),
        _ => None,
    }
}

/// Extrait le nom de paquet d'un `Cargo.toml` ; absent d'un workspace virtuel.
pub fn parse_cargo_package_name(path: &Path) -> Option<String> {
    let manifest: toml::Value = toml::from_str(&fs::read_to_string(path).ok()?).ok()?;
    let name = manifest.get("package")?.get("name")?.as_str()?;
    Some(name.to_owned())
}

/// Extrait le champ `"name"` d'un `package.json`.
fn parse_package_json_name(path: &Path) -> Option<String> {
    let manifest: serde_json::Value = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    let name = manifest.get("name")?.as_str()?;
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hdg_disk_core::{ScanOptions, scan};

    fn label(tree: &ScanTree, path: &Path) -> Option<String> {
        let id = tree.find_path(path).unwrap();
        detect_project_marker(tree, id, path).map(|marker| marker.owner_label)
    }

    #[test]
    fn projects_and_their_artifacts_are_recognised() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        for dir in [
            "braise/target",
            "webapp/node_modules",
            "script/.venv",
            "divers/target",
            "depot/.git",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (file, content) in [
            ("braise/Cargo.toml", "[package]\nname = \"braise-engine\"\n"),
            ("webapp/package.json", r#"{"name":"my-app"}"#),
            ("script/requirements.txt", ""),
            ("divers/target/CACHEDIR.TAG", ""),
        ] {
            fs::write(root.join(file), content).unwrap();
        }
        let tree = scan(&ScanOptions::new(root.clone()), None).unwrap();

        for (dir, expected) in [
            ("braise", Some("projet cargo: braise-engine")),
            ("braise/target", Some("cargo (braise-engine)")),
            ("webapp/node_modules", Some("npm (my-app)")),
            ("script/.venv", Some("python (script)")),
            ("script", None),
            ("divers/target", Some("cargo (divers)")),
            ("depot", Some("dépôt git: depot")),
        ] {
            assert_eq!(label(&tree, &root.join(dir)).as_deref(), expected, "{dir}");
        }
        assert!(detect_project_marker(&tree, NodeId::ROOT, Path::new("/usr/src/go")).is_none());
    }
}

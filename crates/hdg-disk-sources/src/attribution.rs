//! Moteur d'attribution par programme en 5 couches.

use std::collections::HashMap;
use std::path::PathBuf;

use hdg_disk_core::{Confidence, FileKind, NodeId, ScanTree};
use serde::{Deserialize, Serialize};

use crate::command::SystemCommandRunner;
use crate::detectors::{DetectorContext, SourceFinding, run_all_detectors};
use crate::markers::detect_project_marker;
use crate::pacman::PacmanDb;
use crate::xdg::XdgResolver;

/// Couche d'attribution ayant reconnu un chemin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OwnerLayer {
    Pacman,
    KnownSource,
    ProjectMarker,
    Xdg,
    Observed,
    Orphan,
}

impl OwnerLayer {
    pub fn label_fr(self) -> &'static str {
        match self {
            Self::Pacman => "Paquet pacman",
            Self::KnownSource => "Source connue",
            Self::ProjectMarker => "Projet",
            Self::Xdg => "Application",
            Self::Observed => "Observé (fanotify)",
            Self::Orphan => "Orphelin",
        }
    }
}

/// Agrégat d'espace disque rattaché à un programme / propriétaire.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramUsage {
    pub owner_id: u32,
    pub name: String,
    pub layer: OwnerLayer,
    pub confidence: Confidence,
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
    pub entry_count: u64,
    pub top_paths: Vec<(String, u64)>,
}

/// Rapport complet d'attribution sur un `ScanTree`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AttributionReport {
    pub programs: Vec<ProgramUsage>,
    pub orphan_bytes: u64,
    pub orphan_apparent_bytes: u64,
    pub total_allocated_bytes: u64,
    pub owner_names: Vec<String>,
    pub owner_layers: Vec<OwnerLayer>,
}

impl AttributionReport {
    pub fn owner_name(&self, owner_id: u32) -> &str {
        if owner_id == u32::MAX {
            "Orphelin"
        } else {
            self.owner_names
                .get(owner_id as usize)
                .map(String::as_str)
                .unwrap_or("Orphelin")
        }
    }
}

struct OwnerRegistry {
    key_to_id: HashMap<(String, OwnerLayer), u32>,
    names: Vec<String>,
    layers: Vec<OwnerLayer>,
    confidences: Vec<Confidence>,
}

impl OwnerRegistry {
    fn new() -> Self {
        Self {
            key_to_id: HashMap::new(),
            names: Vec::new(),
            layers: Vec::new(),
            confidences: Vec::new(),
        }
    }

    fn intern(&mut self, name: String, layer: OwnerLayer, conf: Confidence) -> u32 {
        let key = (name.clone(), layer);
        if let Some(&id) = self.key_to_id.get(&key) {
            return id;
        }
        let id = self.names.len() as u32;
        self.key_to_id.insert(key, id);
        self.names.push(name);
        self.layers.push(layer);
        self.confidences.push(conf);
        id
    }
}

/// Recherche les sources connues dans `tree`, puis attribue chacun de ses nœuds.
pub fn analyze_tree(
    tree: &mut ScanTree,
    pacman: &PacmanDb,
    observed_creators: &HashMap<String, String>,
) -> (Vec<SourceFinding>, AttributionReport) {
    let runner = SystemCommandRunner::default();
    let ctx = DetectorContext::system(tree.root_path.clone(), pacman, Some(tree), &runner);
    let findings = run_all_detectors(&ctx);
    let xdg = XdgResolver::load(&ctx.home, pacman);
    let report = attribute_tree(tree, pacman, &findings, &xdg, observed_creators);
    (findings, report)
}

/// Attribue chaque nœud de `tree` selon les 5 couches du dossier de conception.
pub fn attribute_tree(
    tree: &mut ScanTree,
    pacman: &PacmanDb,
    findings: &[SourceFinding],
    xdg: &XdgResolver,
    observed_creators: &HashMap<String, String>,
) -> AttributionReport {
    if tree.nodes.is_empty() {
        return AttributionReport::default();
    }

    let mut source_paths: HashMap<PathBuf, String> = HashMap::new();
    for f in findings {
        for p in &f.paths {
            source_paths.insert(p.clone(), f.program.clone());
        }
    }

    let mut registry = OwnerRegistry::new();
    let n = tree.nodes.len();
    // Stocker uniquement les chemins des répertoires pour garder une empreinte RAM réduite (M5),
    // et réutiliser un unique buffer `scratch_path` pour les fichiers.
    let mut dir_paths: HashMap<u32, PathBuf> = HashMap::new();
    let mut scratch_path = PathBuf::new();
    let mut node_layers: Vec<OwnerLayer> = vec![OwnerLayer::Orphan; n];
    // Contenu d'une source connue ou d'un dossier régénérable : chaque paquet de `node_modules`
    // porte un manifeste sans être pour autant un projet.
    let mut is_artifact: Vec<bool> = vec![false; n];
    let has_observed = !observed_creators.is_empty();

    for idx in 0..n {
        let id = NodeId(idx as u32);
        let node = tree.nodes[idx];
        let is_dir = node.kind == FileKind::Directory;
        let path: &PathBuf = if idx == 0 {
            dir_paths.insert(0, tree.root_path.clone());
            dir_paths.get(&0).expect("racine insérée")
        } else {
            let parent_path = dir_paths
                .get(&node.parent)
                .expect("répertoire parent déjà indexé");
            scratch_path.clear();
            scratch_path.push(parent_path);
            scratch_path.push(tree.node_name_os(id));
            if is_dir {
                dir_paths.insert(idx as u32, scratch_path.clone());
            }
            &scratch_path
        };

        let (inherited_owner, inherited_layer, inherited_conf, in_artifact) = if idx == 0 {
            (u32::MAX, OwnerLayer::Orphan, Confidence::None, false)
        } else {
            let p_idx = node.parent as usize;
            (
                tree.nodes[p_idx].owner_id,
                node_layers[p_idx],
                tree.nodes[p_idx].confidence,
                is_artifact[p_idx],
            )
        };
        is_artifact[idx] = in_artifact;

        // Déterminer une attribution directe sur ce nœud, dans l'ordre des 5 couches.
        let mut direct: Option<(String, OwnerLayer, Confidence, bool)> = None;

        // Couche 1 : paquet pacman exact (fichiers & liens symboliques).
        if !is_dir && let Some(pkg) = pacman.owner_of(path) {
            direct = Some((
                pkg.name.clone(),
                OwnerLayer::Pacman,
                Confidence::Certain,
                false,
            ));
        }

        // Couche 2 : source connue exacte.
        if direct.is_none()
            && let Some(prog) = source_paths.get(path)
        {
            is_artifact[idx] = true;
            direct = Some((
                prog.clone(),
                OwnerLayer::KnownSource,
                Confidence::Certain,
                true,
            ));
        }

        // Couche 3 : marqueur de projet sur un répertoire.
        if direct.is_none()
            && is_dir
            && !in_artifact
            && let Some(marker) = detect_project_marker(tree, id, path)
        {
            is_artifact[idx] = marker.is_artifact_dir;
            direct = Some((
                marker.owner_label,
                OwnerLayer::ProjectMarker,
                Confidence::Strong,
                marker.is_artifact_dir,
            ));
        }

        // Couche 4 : chemin XDG. Sous une application non reconnue, la réponse serait la même.
        if direct.is_none()
            && inherited_layer == OwnerLayer::Orphan
            && (idx == 0 || xdg.is_app_root(path))
            && let Some(res) = xdg.resolve_path(path)
        {
            direct = Some((res.owner, OwnerLayer::Xdg, res.confidence, false));
        }

        // Couche 5 : créateur observé par fanotify.
        if direct.is_none()
            && has_observed
            && let Some(creator) = observed_creators.get(path.to_string_lossy().as_ref())
        {
            direct = Some((
                creator.clone(),
                OwnerLayer::Observed,
                Confidence::Observed,
                false,
            ));
        }

        let (chosen_owner, chosen_layer, chosen_conf) = match direct {
            Some((name, layer, conf, force_override))
                if force_override || conf >= inherited_conf || inherited_owner == u32::MAX =>
            {
                let oid = registry.intern(name, layer, conf);
                (oid, layer, conf)
            }
            _ => (inherited_owner, inherited_layer, inherited_conf),
        };

        tree.nodes[idx].owner_id = chosen_owner;
        tree.nodes[idx].confidence = chosen_conf;
        node_layers[idx] = chosen_layer;
    }

    // Agréger les octets propres (sans double-comptage des répertoires parents).
    let owner_count = registry.names.len();
    let mut alloc_by_owner = vec![0u64; owner_count];
    let mut app_by_owner = vec![0u64; owner_count];
    let mut count_by_owner = vec![0u64; owner_count];
    let mut paths_by_owner: Vec<Vec<(String, u64)>> = vec![Vec::new(); owner_count];
    let mut orphan_bytes = 0u64;
    let mut orphan_apparent_bytes = 0u64;

    for (idx, &node) in tree.nodes.iter().enumerate() {
        let id = NodeId(idx as u32);
        let (own_alloc, own_app) = tree.own_size(id);

        if node.owner_id == u32::MAX {
            orphan_bytes = orphan_bytes.saturating_add(own_alloc);
            orphan_apparent_bytes = orphan_apparent_bytes.saturating_add(own_app);
        } else {
            let oid = node.owner_id as usize;
            alloc_by_owner[oid] = alloc_by_owner[oid].saturating_add(own_alloc);
            app_by_owner[oid] = app_by_owner[oid].saturating_add(own_app);
            count_by_owner[oid] += 1;

            // Enregistrer les chemins significatifs (sous-arbre attribué ou gros fichiers).
            let parent_owner = if idx == 0 {
                u32::MAX
            } else {
                tree.nodes[node.parent as usize].owner_id
            };
            if parent_owner != node.owner_id && node.allocated_bytes > 0 {
                let full_path = dir_paths
                    .get(&(idx as u32))
                    .cloned()
                    .unwrap_or_else(|| tree.node_path(id));
                paths_by_owner[oid].push((
                    full_path.to_string_lossy().into_owned(),
                    node.allocated_bytes,
                ));
            }
        }
    }

    let mut programs = Vec::with_capacity(owner_count);
    for oid in 0..owner_count {
        if alloc_by_owner[oid] == 0 && app_by_owner[oid] == 0 {
            continue;
        }
        let mut tops = std::mem::take(&mut paths_by_owner[oid]);
        tops.sort_unstable_by_key(|p| std::cmp::Reverse(p.1));
        tops.truncate(5);
        programs.push(ProgramUsage {
            owner_id: oid as u32,
            name: registry.names[oid].clone(),
            layer: registry.layers[oid],
            confidence: registry.confidences[oid],
            allocated_bytes: alloc_by_owner[oid],
            apparent_bytes: app_by_owner[oid],
            entry_count: count_by_owner[oid],
            top_paths: tops,
        });
    }
    programs.sort_unstable_by_key(|p| std::cmp::Reverse(p.allocated_bytes));

    let total_allocated_bytes = tree.nodes[0].allocated_bytes;

    AttributionReport {
        programs,
        orphan_bytes,
        orphan_apparent_bytes,
        total_allocated_bytes,
        owner_names: registry.names,
        owner_layers: registry.layers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hdg_disk_core::{ScanOptions, scan};
    use std::fs;

    #[test]
    fn five_layer_attribution_precedence_and_exact_sum() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("fs");
        let home = root.join("home/user");
        let pacman_dir = tmp.path().join("pacman");

        // Couche 1 : fichier appartenant à un paquet pacman
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        fs::write(root.join("usr/bin/mytool"), vec![1u8; 16 * 1024]).unwrap();

        // Couche 3 : projet cargo + artefact target/
        let cargo_proj = home.join("Projets/braise");
        fs::create_dir_all(cargo_proj.join("target")).unwrap();
        fs::write(
            cargo_proj.join("Cargo.toml"),
            "[package]\nname = \"braise\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(cargo_proj.join("target/app.bin"), vec![2u8; 32 * 1024]).unwrap();

        // Un paquet de node_modules n'est pas un projet
        let web = home.join("Projets/web");
        fs::create_dir_all(web.join("node_modules/lodash")).unwrap();
        fs::write(web.join("package.json"), r#"{"name":"web"}"#).unwrap();
        fs::write(
            web.join("node_modules/lodash/package.json"),
            r#"{"name":"lodash"}"#,
        )
        .unwrap();

        // Couche 2 : cache navigateur (.mozilla -> BrowsersDetector)
        fs::create_dir_all(home.join(".cache/mozilla")).unwrap();
        fs::write(home.join(".cache/mozilla/dat.bin"), vec![3u8; 8 * 1024]).unwrap();

        // Couche 4 : cache XDG hors détecteur (mesa_shader_cache -> mesa)
        fs::create_dir_all(home.join(".cache/mesa_shader_cache")).unwrap();
        fs::write(
            home.join(".cache/mesa_shader_cache/shader.bin"),
            vec![3u8; 8 * 1024],
        )
        .unwrap();

        // Couche 5 : fichier observé par fanotify
        fs::create_dir_all(home.join("Downloads")).unwrap();
        let obs_file = home.join("Downloads/video.mkv");
        fs::write(&obs_file, vec![4u8; 16 * 1024]).unwrap();

        // Orphelin complet
        fs::write(home.join("orphan.raw"), vec![5u8; 12 * 1024]).unwrap();

        // Base pacman fixture (chemin relatif au root temporaire pour tester PacmanDb)
        fs::create_dir_all(pacman_dir.join("mytool-1.0-1")).unwrap();
        fs::write(
            pacman_dir.join("mytool-1.0-1/desc"),
            "%NAME%\nmytool\n%VERSION%\n1.0-1\n",
        )
        .unwrap();
        let rel_bin = root
            .join("usr/bin/mytool")
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string();
        fs::write(
            pacman_dir.join("mytool-1.0-1/files"),
            format!("%FILES%\n{rel_bin}\n"),
        )
        .unwrap();

        let db = PacmanDb::load_from(&pacman_dir);
        let mut tree = scan(&ScanOptions::new(root.clone()), None).unwrap();
        let runner = SystemCommandRunner::default();
        let ctx = DetectorContext {
            root: root.clone(),
            home: home.clone(),
            pacman: &db,
            tree: Some(&tree),
            runner: &runner,
            include_open_deleted: false,
        };
        let findings = run_all_detectors(&ctx);
        let xdg = XdgResolver::load(&home, &db);
        let mut observed = HashMap::new();
        observed.insert(
            std::fs::canonicalize(&obs_file)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            "yt-dlp".to_string(),
        );

        let report = attribute_tree(&mut tree, &db, &findings, &xdg, &observed);

        let has_program = |name: &str| report.programs.iter().any(|p| p.name == name);
        assert!(has_program("npm (web)"));
        assert!(!has_program("projet node: lodash"));
        assert!(
            report
                .programs
                .iter()
                .any(|p| p.name == "mytool" && p.layer == OwnerLayer::Pacman)
        );
        assert!(
            report
                .programs
                .iter()
                .any(|p| p.name == "cargo" && p.layer == OwnerLayer::KnownSource)
        );
        assert!(
            report
                .programs
                .iter()
                .any(|p| p.name == "navigateurs" && p.layer == OwnerLayer::KnownSource)
        );
        assert!(
            report
                .programs
                .iter()
                .any(|p| p.name == "mesa" && p.layer == OwnerLayer::Xdg)
        );
        assert!(
            report
                .programs
                .iter()
                .any(|p| p.name == "yt-dlp" && p.layer == OwnerLayer::Observed)
        );
        assert!(report.orphan_bytes > 0);

        let sum_programs: u64 = report.programs.iter().map(|p| p.allocated_bytes).sum();
        assert_eq!(
            sum_programs + report.orphan_bytes,
            report.total_allocated_bytes
        );
    }
}

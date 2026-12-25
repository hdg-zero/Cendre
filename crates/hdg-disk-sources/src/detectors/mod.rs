//! Catalogue des détecteurs de sources Arch Linux (Couche 2 : confiance Certaine).

pub mod apps;
pub mod arch;
pub mod dev;
pub mod system;

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use hdg_disk_core::{Confidence, FileKind, NodeId, ScanTree, home_dir};
use serde::{Deserialize, Serialize};

use crate::command::{CommandError, CommandOutput, CommandRunner};
use crate::pacman::PacmanDb;

/// Catégorie d'une source détectée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SourceCategory {
    Dev,
    PackageManager,
    System,
    Container,
    Virtualization,
    Browser,
    Desktop,
}

impl SourceCategory {
    pub fn label_fr(self) -> &'static str {
        match self {
            Self::Dev => "Développement",
            Self::PackageManager => "Paquets & AUR",
            Self::System => "Système",
            Self::Container => "Conteneurs",
            Self::Virtualization => "Virtualisation",
            Self::Browser => "Navigateurs",
            Self::Desktop => "Bureau",
        }
    }
}

/// Sous-élément détaillé d'une source (ex: un projet cargo, une image Docker, un binaire fautif).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceDetailItem {
    pub label: String,
    pub path: Option<PathBuf>,
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
}

/// Résultat produit par un détecteur de source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceFinding {
    pub id: String,
    pub name: String,
    pub program: String,
    pub category: SourceCategory,
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
    pub paths: Vec<PathBuf>,
    pub items: Vec<SourceDetailItem>,
    pub recommended_action: Option<String>,
    pub action_id: Option<String>,
    pub confidence: Confidence,
    pub requires_root: bool,
    pub notes: Option<String>,
}

/// Contexte d'exécution partagé entre les détecteurs.
pub struct DetectorContext<'a> {
    pub root: PathBuf,
    pub home: PathBuf,
    pub pacman: &'a PacmanDb,
    pub tree: Option<&'a ScanTree>,
    pub runner: &'a dyn CommandRunner,
    pub include_open_deleted: bool,
}

impl<'a> DetectorContext<'a> {
    /// Construit un contexte système par défaut.
    pub fn system(
        root: PathBuf,
        pacman: &'a PacmanDb,
        tree: Option<&'a ScanTree>,
        runner: &'a dyn CommandRunner,
    ) -> Self {
        Self {
            root,
            home: home_dir(),
            pacman,
            tree,
            runner,
            include_open_deleted: true,
        }
    }

    /// Exécute une commande de mesure. L'erreur, lisible, est destinée aux notes de la source ;
    /// elle est absente si l'outil n'est simplement pas installé.
    pub fn query(&self, program: &str, args: &[&str]) -> Result<CommandOutput, Option<String>> {
        match self.runner.run(program, args) {
            Ok(out) if out.success() => Ok(out),
            Ok(out) => Err(Some(format!(
                "{program} a échoué (code {})",
                out.status_code
            ))),
            Err(CommandError::NotFound) => Err(None),
            Err(err) => Err(Some(format!("{program} : {err}"))),
        }
    }

    /// Résout un chemin système relatif à `root` (utile pour les tests en chroot temporaire).
    pub fn sys_path(&self, abs_unix_path: &str) -> PathBuf {
        if self.root == Path::new("/") {
            PathBuf::from(abs_unix_path)
        } else {
            self.root.join(abs_unix_path.trim_start_matches('/'))
        }
    }

    /// Mesure `(allocated, apparent)` d'un chemin en utilisant l'arbre scanné si disponible,
    /// sinon par parcours direct (avec déduplication des liens durs).
    pub fn measure_path(&self, path: &Path) -> (u64, u64, bool) {
        if let Some(tree) = self.tree
            && let Some(id) = tree.find_path(path)
            && let Some(node) = tree.get(id)
        {
            return (node.allocated_bytes, node.apparent_bytes, false);
        }
        measure_dir_fs(path)
    }

    /// Nœuds de l'arbre scanné du type voulu dont le nom satisfait `matches_name`.
    pub fn find_in_tree(
        &self,
        kind: FileKind,
        matches_name: impl Fn(&[u8]) -> bool,
    ) -> impl Iterator<Item = (&'a ScanTree, NodeId)> {
        self.tree.into_iter().flat_map(move |tree| {
            let mut found = Vec::new();
            for (idx, node) in tree.nodes.iter().enumerate() {
                let id = NodeId(idx as u32);
                if node.kind == kind && matches_name(tree.node_name_bytes(id)) {
                    found.push((tree, id));
                }
            }
            found
        })
    }
}

/// Trait implémenté par chacun des détecteurs de sources Arch.
pub trait SourceDetector: Send + Sync {
    fn id(&self) -> &'static str;
    fn detect(&self, ctx: &DetectorContext<'_>) -> Option<SourceFinding>;
}

/// Retourne la liste complète des détecteurs enregistrés.
pub fn all_detectors() -> Vec<Box<dyn SourceDetector>> {
    vec![
        Box::new(dev::CargoTargetsDetector),
        Box::new(dev::CargoRustupCacheDetector),
        Box::new(arch::PacmanCacheDetector),
        Box::new(arch::AurBuildsDetector),
        Box::new(arch::PacmanOrphansDetector),
        Box::new(system::SystemdJournalDetector),
        Box::new(system::SystemdCoredumpDetector),
        Box::new(apps::BrowsersDetector),
        Box::new(apps::FlatpakDetector),
        Box::new(apps::DockerDetector),
        Box::new(apps::PodmanDetector),
        Box::new(system::BtrfsSnapshotsDetector),
        Box::new(apps::VirtualMachinesDetector),
        Box::new(apps::TrashDetector),
        Box::new(dev::OtherDevCachesDetector),
        Box::new(system::OpenDeletedDetector),
    ]
}

/// Exécute tous les détecteurs et trie les résultats par taille allouée décroissante.
pub fn run_all_detectors(ctx: &DetectorContext<'_>) -> Vec<SourceFinding> {
    let mut findings: Vec<SourceFinding> = all_detectors()
        .into_iter()
        .filter_map(|d| d.detect(ctx))
        .collect();
    findings.sort_unstable_by_key(|f| std::cmp::Reverse(f.allocated_bytes));
    findings
}

/// Mesure récursive d'un chemin sur disque avec déduplication des liens durs.
/// Retourne `(allocated_bytes, apparent_bytes, permission_denied_encountered)`.
pub fn measure_dir_fs(root: &Path) -> (u64, u64, bool) {
    let root_meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(err) => return (0, 0, err.kind() == std::io::ErrorKind::PermissionDenied),
    };

    if !root_meta.is_dir() {
        return (
            root_meta.blocks().saturating_mul(512),
            root_meta.len(),
            false,
        );
    }

    let mut alloc = root_meta.blocks().saturating_mul(512);
    let mut apparent = root_meta.len();
    let mut denied = false;
    let mut seen_hardlinks: HashSet<(u64, u64)> = HashSet::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    denied = true;
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                alloc = alloc.saturating_add(meta.blocks().saturating_mul(512));
                apparent = apparent.saturating_add(meta.len());
                stack.push(p);
            } else {
                if meta.nlink() > 1 && !seen_hardlinks.insert((meta.dev(), meta.ino())) {
                    continue;
                }
                alloc = alloc.saturating_add(meta.blocks().saturating_mul(512));
                apparent = apparent.saturating_add(meta.len());
            }
        }
    }

    (alloc, apparent, denied)
}

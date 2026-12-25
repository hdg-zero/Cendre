//! Arbre compact en arène (`Vec<Node>` + arène d'octets pour les noms).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Identifiant compact d'un nœud dans `ScanTree`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeId(pub u32);

impl NodeId {
    pub const ROOT: Self = Self(0);
    pub const NONE: Self = Self(u32::MAX);

    #[inline]
    pub fn is_none(self) -> bool {
        self.0 == u32::MAX
    }
}

/// Type d'entrée du système de fichiers.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileKind {
    File = 0,
    Directory = 1,
    Symlink = 2,
    Other = 3,
}

/// Niveau de confiance de l'attribution d'un nœud à un programme.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Confidence {
    None = 0,
    Observed = 1,
    Medium = 2,
    Strong = 3,
    Certain = 4,
}

impl Confidence {
    pub fn label_fr(self) -> &'static str {
        match self {
            Self::None => "Orphelin",
            Self::Observed => "Observée",
            Self::Medium => "Moyenne",
            Self::Strong => "Forte",
            Self::Certain => "Certaine",
        }
    }
}

/// Nœud compact (56 octets alignés).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Node {
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
    pub mtime: i64,
    pub parent: u32,
    pub first_child: u32,
    pub next_sibling: u32,
    pub name_offset: u32,
    pub owner_id: u32,
    pub entry_count: u32,
    pub name_len: u16,
    pub kind: FileKind,
    pub confidence: Confidence,
}

const _: () = assert!(std::mem::size_of::<Node>() <= 56);

/// Erreur rencontrée sur un chemin lors du scan (ex: permission refusée).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanError {
    pub path: PathBuf,
    pub message: String,
}

/// Résumé d'un répertoire à une profondeur donnée.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirSummary {
    pub path: String,
    pub allocated_bytes: u64,
    pub apparent_bytes: u64,
    pub entry_count: u32,
}

/// Arbre complet issu d'un scan disque.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanTree {
    pub root_path: PathBuf,
    pub scanned_at: i64,
    pub scan_duration_ms: u64,
    pub nodes: Vec<Node>,
    pub names: Vec<u8>,
    pub errors: Vec<ScanError>,
    pub hardlinks_deduped: u64,
    pub total_inodes: u64,
}

impl ScanTree {
    pub fn new(root_path: PathBuf) -> Self {
        Self {
            root_path,
            scanned_at: jiff::Timestamp::now().as_second(),
            scan_duration_ms: 0,
            nodes: Vec::with_capacity(1024),
            names: Vec::with_capacity(16 * 1024),
            errors: Vec::new(),
            hardlinks_deduped: 0,
            total_inodes: 0,
        }
    }

    fn push_name(&mut self, name: &[u8]) -> (u32, u16) {
        let offset = self.names.len() as u32;
        let len = name.len().min(u16::MAX as usize);
        self.names.extend_from_slice(&name[..len]);
        (offset, len as u16)
    }

    /// Ajoute le nœud racine (`NodeId::ROOT`).
    pub fn add_root(&mut self, allocated: u64, apparent: u64, mtime: i64) -> NodeId {
        let name_bytes = self
            .root_path
            .file_name()
            .map(|n| n.as_encoded_bytes().to_vec())
            .unwrap_or_else(|| self.root_path.as_os_str().as_encoded_bytes().to_vec());
        let (name_offset, name_len) = self.push_name(&name_bytes);
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node {
            allocated_bytes: allocated,
            apparent_bytes: apparent,
            mtime,
            parent: NodeId::NONE.0,
            first_child: NodeId::NONE.0,
            next_sibling: NodeId::NONE.0,
            name_offset,
            owner_id: u32::MAX,
            entry_count: 0,
            name_len,
            kind: FileKind::Directory,
            confidence: Confidence::None,
        });
        id
    }

    /// Ajoute un enfant au nœud `parent`.
    ///
    /// Invariant conservé : `parent.0 < child.0`, ce qui permet l'agrégation
    /// ascendante en une seule passe inverse.
    pub fn add_child(
        &mut self,
        parent: NodeId,
        name: &[u8],
        kind: FileKind,
        allocated: u64,
        apparent: u64,
        mtime: i64,
    ) -> NodeId {
        let (name_offset, name_len) = self.push_name(name);
        let child_idx = self.nodes.len() as u32;
        let old_first = self.nodes[parent.0 as usize].first_child;
        self.nodes.push(Node {
            allocated_bytes: allocated,
            apparent_bytes: apparent,
            mtime,
            parent: parent.0,
            first_child: NodeId::NONE.0,
            next_sibling: old_first,
            name_offset,
            owner_id: u32::MAX,
            entry_count: if kind == FileKind::Directory { 0 } else { 1 },
            name_len,
            kind,
            confidence: Confidence::None,
        });
        self.nodes[parent.0 as usize].first_child = child_idx;
        NodeId(child_idx)
    }

    #[inline]
    pub fn get(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id.0 as usize)
    }

    #[inline]
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.nodes.get_mut(id.0 as usize)
    }

    #[inline]
    pub fn node_name_bytes(&self, id: NodeId) -> &[u8] {
        let Some(node) = self.get(id) else {
            return b"";
        };
        let start = node.name_offset as usize;
        let end = start + node.name_len as usize;
        &self.names[start..end]
    }

    #[inline]
    pub fn node_name_os(&self, id: NodeId) -> &OsStr {
        OsStr::from_bytes(self.node_name_bytes(id))
    }

    #[inline]
    pub fn node_name(&self, id: NodeId) -> String {
        String::from_utf8_lossy(self.node_name_bytes(id)).into_owned()
    }

    /// Reconstruit le chemin complet exact (y compris pour les noms non UTF-8).
    pub fn node_path(&self, id: NodeId) -> PathBuf {
        if id == NodeId::ROOT || self.nodes.is_empty() {
            return self.root_path.clone();
        }
        let mut parts: Vec<&OsStr> = Vec::new();
        let mut cur = id;
        while !cur.is_none() && cur != NodeId::ROOT {
            parts.push(self.node_name_os(cur));
            cur = NodeId(self.nodes[cur.0 as usize].parent);
        }
        let mut path = self.root_path.clone();
        for part in parts.iter().rev() {
            path.push(part);
        }
        path
    }

    /// Itérateur sur les enfants directs d'un nœud.
    pub fn children(&self, id: NodeId) -> ChildrenIter<'_> {
        let first = self
            .get(id)
            .map(|n| NodeId(n.first_child))
            .unwrap_or(NodeId::NONE);
        ChildrenIter {
            tree: self,
            current: first,
        }
    }

    /// Taille `(allouée, apparente)` du nœud seul, sans celle de ses enfants.
    pub fn own_size(&self, id: NodeId) -> (u64, u64) {
        let Some(node) = self.get(id) else {
            return (0, 0);
        };
        self.children(id).fold(
            (node.allocated_bytes, node.apparent_bytes),
            |(allocated, apparent), child| {
                let child = &self.nodes[child.0 as usize];
                (
                    allocated.saturating_sub(child.allocated_bytes),
                    apparent.saturating_sub(child.apparent_bytes),
                )
            },
        )
    }

    /// Enfants directs triés par taille allouée décroissante, puis nom.
    pub fn sorted_children(&self, id: NodeId) -> Vec<NodeId> {
        let mut list: Vec<NodeId> = self.children(id).collect();
        list.sort_unstable_by(|&a, &b| {
            let na = &self.nodes[a.0 as usize];
            let nb = &self.nodes[b.0 as usize];
            nb.allocated_bytes
                .cmp(&na.allocated_bytes)
                .then_with(|| nb.apparent_bytes.cmp(&na.apparent_bytes))
                .then_with(|| self.node_name_bytes(a).cmp(self.node_name_bytes(b)))
        });
        list
    }

    /// Recherche un nœud à partir d'un chemin absolu ou relatif à `root_path`.
    pub fn find_path(&self, path: &Path) -> Option<NodeId> {
        if self.nodes.is_empty() {
            return None;
        }
        if path == self.root_path {
            return Some(NodeId::ROOT);
        }
        let rel = path.strip_prefix(&self.root_path).ok()?;
        let mut cur = NodeId::ROOT;
        for comp in rel.components() {
            let target = comp.as_os_str().as_encoded_bytes();
            cur = self
                .children(cur)
                .find(|&child| self.node_name_bytes(child) == target)?;
        }
        Some(cur)
    }

    /// Agrège les tailles et compteurs d'entrées de bas en haut.
    pub fn aggregate_bottom_up(&mut self) {
        if self.nodes.len() <= 1 {
            return;
        }
        for idx in (1..self.nodes.len()).rev() {
            let child = self.nodes[idx];
            let parent_idx = child.parent as usize;
            if parent_idx < self.nodes.len() {
                self.nodes[parent_idx].allocated_bytes = self.nodes[parent_idx]
                    .allocated_bytes
                    .saturating_add(child.allocated_bytes);
                self.nodes[parent_idx].apparent_bytes = self.nodes[parent_idx]
                    .apparent_bytes
                    .saturating_add(child.apparent_bytes);
                let add_entries = if child.kind == FileKind::Directory {
                    child.entry_count.saturating_add(1)
                } else {
                    child.entry_count
                };
                self.nodes[parent_idx].entry_count = self.nodes[parent_idx]
                    .entry_count
                    .saturating_add(add_entries);
            }
        }
    }

    /// Agrégat de tous les répertoires jusqu'à `max_depth` (pour l'historique `redb` et les diffs).
    pub fn summary_at_depth(&self, max_depth: usize) -> HashMap<String, (u64, u64)> {
        let mut out = HashMap::new();
        if self.nodes.is_empty() {
            return out;
        }
        let mut stack: Vec<(NodeId, usize)> = vec![(NodeId::ROOT, 0)];
        while let Some((id, depth)) = stack.pop() {
            let node = &self.nodes[id.0 as usize];
            if node.kind == FileKind::Directory {
                let path_str = self.node_path(id).to_string_lossy().into_owned();
                out.insert(path_str, (node.allocated_bytes, node.apparent_bytes));
                if depth < max_depth {
                    for child in self.children(id) {
                        if self.nodes[child.0 as usize].kind == FileKind::Directory {
                            stack.push((child, depth + 1));
                        }
                    }
                }
            }
        }
        out
    }

    /// Retourne les plus gros répertoires jusqu'à la profondeur `max_depth`.
    pub fn top_directories(&self, max_depth: usize, limit: usize) -> Vec<DirSummary> {
        let mut dirs = Vec::new();
        if self.nodes.is_empty() {
            return dirs;
        }
        let mut stack: Vec<(NodeId, usize)> = vec![(NodeId::ROOT, 0)];
        while let Some((id, depth)) = stack.pop() {
            let node = &self.nodes[id.0 as usize];
            if node.kind == FileKind::Directory {
                if id != NodeId::ROOT {
                    dirs.push(DirSummary {
                        path: self.node_path(id).to_string_lossy().into_owned(),
                        allocated_bytes: node.allocated_bytes,
                        apparent_bytes: node.apparent_bytes,
                        entry_count: node.entry_count,
                    });
                }
                if depth < max_depth {
                    for child in self.children(id) {
                        if self.nodes[child.0 as usize].kind == FileKind::Directory {
                            stack.push((child, depth + 1));
                        }
                    }
                }
            }
        }
        dirs.sort_unstable_by_key(|a| std::cmp::Reverse(a.allocated_bytes));
        dirs.truncate(limit);
        dirs
    }
}

/// Itérateur sur les enfants directs d'un `NodeId`.
pub struct ChildrenIter<'a> {
    tree: &'a ScanTree,
    current: NodeId,
}

impl<'a> Iterator for ChildrenIter<'a> {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        if self.current.is_none() {
            return None;
        }
        let item = self.current;
        self.current = self
            .tree
            .get(item)
            .map(|n| NodeId(n.next_sibling))
            .unwrap_or(NodeId::NONE);
        Some(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_size_is_compact() {
        assert!(std::mem::size_of::<Node>() <= 56);
    }

    #[test]
    fn aggregation_keeps_own_sizes() {
        let mut tree = ScanTree::new(PathBuf::from("/tmp/root"));
        let root = tree.add_root(4096, 4096, 100);
        let dir = tree.add_child(root, b"a", FileKind::Directory, 4096, 4096, 100);
        let file = tree.add_child(dir, b"f1.bin", FileKind::File, 8192, 10000, 100);
        tree.add_child(root, b"f2.bin", FileKind::File, 4096, 4096, 100);
        tree.aggregate_bottom_up();

        assert_eq!(tree.get(dir).unwrap().allocated_bytes, 12288);
        assert_eq!(tree.get(root).unwrap().allocated_bytes, 20480);
        assert_eq!(tree.get(root).unwrap().entry_count, 3);
        assert_eq!(tree.own_size(root), (4096, 4096));
        assert_eq!(tree.own_size(dir), (4096, 4096));
        assert_eq!(tree.own_size(file), (8192, 10000));
        assert_eq!(tree.find_path(Path::new("/tmp/root/a/f1.bin")), Some(file));
        assert_eq!(tree.find_path(Path::new("/tmp/root/a/absent")), None);
    }

    #[test]
    fn children_are_sorted_by_size_then_name() {
        let mut tree = ScanTree::new(PathBuf::from("/r"));
        let root = tree.add_root(0, 0, 0);
        for (name, size) in [("b", 1), ("a", 1), ("c", 2)] {
            tree.add_child(root, name.as_bytes(), FileKind::File, size, size, 0);
        }
        let names: Vec<String> = tree
            .sorted_children(root)
            .into_iter()
            .map(|id| tree.node_name(id))
            .collect();
        assert_eq!(names, ["c", "a", "b"]);
    }
}

//! Vue Arborescence : contenu d'un dossier, treemap synchronisée et marquage multiple.

use std::path::{Path, PathBuf};

use egui::{Align, CursorIcon, Label, Layout, RichText, Sense, Vec2};
use hdg_disk_core::{FileKind, NodeId, ScanTree, format_bytes};

use crate::icons::{Icon, paint_icon};
use crate::marks::Marks;
use crate::theme::{ACCENT, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY};
use crate::views::treemap::{TreemapAction, draw_treemap};
use crate::widgets::{
    ColSpec, danger_icon_button, empty_state, icon_button, mono, page_header, quiet_button,
    table_row, truncated, usage_bar,
};

pub struct TreeViewState {
    current_dir: NodeId,
    /// Contenu trié de `current_dir`, calculé une fois par dossier ouvert.
    listing: Option<Vec<NodeId>>,
    pub marks: Marks,
}

impl Default for TreeViewState {
    fn default() -> Self {
        Self {
            current_dir: NodeId::ROOT,
            listing: None,
            marks: Marks::default(),
        }
    }
}

impl TreeViewState {
    fn open(&mut self, dir: NodeId) {
        self.current_dir = dir;
        self.listing = None;
    }

    fn open_parent(&mut self, tree: &ScanTree) {
        if let Some(node) = tree.get(self.current_dir)
            && node.parent != NodeId::NONE.0
        {
            self.open(NodeId(node.parent));
        }
    }

    /// Passe à un nouveau scan en restant, s'il existe encore, dans le dossier ouvert.
    pub fn replace_tree(&mut self, old: Option<&ScanTree>, new: &ScanTree) {
        let dir = old
            .map(|tree| tree.node_path(self.current_dir))
            .and_then(|path| new.find_path(&path))
            .filter(|&id| is_dir(new, id));
        self.open(dir.unwrap_or(NodeId::ROOT));
        self.marks.sync_with(new);
    }
}

const COLUMNS: [ColSpec; 3] = [
    ColSpec::Flex(120.0),
    ColSpec::Fixed(60.0),
    ColSpec::Fixed(84.0),
];
const ROW_HEIGHT: f32 = 28.0;
const PANEL_GAP: f32 = 24.0;

fn is_dir(tree: &ScanTree, id: NodeId) -> bool {
    tree.get(id)
        .is_some_and(|node| node.kind == FileKind::Directory)
}

/// Affiche la vue. Renvoie les chemins à mettre à la corbeille.
pub fn draw_tree_view(
    ui: &mut egui::Ui,
    tree: Option<&ScanTree>,
    owner_names: &[String],
    state: &mut TreeViewState,
) -> Vec<PathBuf> {
    let mut to_trash = Vec::new();
    page_header(ui, "Arborescence", |ui| {
        to_trash = draw_selection(ui, &mut state.marks);
    });
    let Some(tree) = tree else {
        empty_state(
            ui,
            Icon::Tree,
            "Aucun dossier analysé",
            "Un scan permet d'explorer les dossiers et leur taille.",
        );
        return to_trash;
    };

    draw_breadcrumb(ui, tree, state);
    ui.add_space(8.0);
    let children = state
        .listing
        .take()
        .unwrap_or_else(|| tree.sorted_children(state.current_dir));
    let dir = state.current_dir;

    let height = ui.available_height();
    let width = (ui.available_width() - PANEL_GAP) / 2.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = PANEL_GAP;
        let layout = Layout::top_down(Align::Min);
        ui.allocate_ui_with_layout(Vec2::new(width, height), layout, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            ui.set_width(width);
            draw_listing(ui, tree, &children, state);
        });
        ui.allocate_ui_with_layout(Vec2::new(width, height), layout, |ui| {
            match draw_treemap(ui, tree, dir, &children, owner_names) {
                TreemapAction::EnterDir(id) => state.open(id),
                TreemapAction::GoUp => state.open_parent(tree),
                TreemapAction::None => {}
            }
        });
    });
    if state.current_dir == dir {
        state.listing = Some(children);
    }
    to_trash
}

/// Éléments marqués et leurs commandes. Renvoie les chemins à mettre à la corbeille.
fn draw_selection(ui: &mut egui::Ui, marks: &mut Marks) -> Vec<PathBuf> {
    if marks.is_empty() {
        return Vec::new();
    }
    let marked = marks.top_level();
    let bytes = marked.iter().map(|(_, size)| size).sum();
    let summary = format!("{} marqué(s), {}", marked.len(), format_bytes(bytes));
    let mut to_trash = Vec::new();
    if danger_icon_button(ui, Icon::Trash, "Corbeille").clicked() {
        to_trash = marked.iter().map(|(path, _)| path.to_path_buf()).collect();
    }
    let clear = quiet_button(ui, "Effacer").clicked();
    ui.label(RichText::new(summary).color(TEXT_SECONDARY));
    if clear {
        marks.clear();
    }
    to_trash
}

fn draw_breadcrumb(ui: &mut egui::Ui, tree: &ScanTree, state: &mut TreeViewState) {
    let crumbs = breadcrumb(tree, state.current_dir);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_enabled_ui(state.current_dir != NodeId::ROOT, |ui| {
            if icon_button(ui, Icon::ArrowUp, "Dossier parent").clicked() {
                state.open_parent(tree);
            }
        });
        let last = crumbs.len().saturating_sub(1);
        for (index, (id, name)) in crumbs.into_iter().enumerate() {
            if index > 0 {
                paint_icon(ui, Icon::ChevronRight, 10.0, TEXT_MUTED);
            }
            let color = if index == last {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            };
            let label = Label::new(RichText::new(name).color(color))
                .selectable(false)
                .sense(Sense::click());
            let clicked = ui
                .add(label)
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked();
            if clicked && index != last {
                state.open(id);
            }
        }
    });
}

fn draw_listing(
    ui: &mut egui::Ui,
    tree: &ScanTree,
    children: &[NodeId],
    state: &mut TreeViewState,
) {
    let size_of = |id: NodeId| tree.get(id).map_or(0, |node| node.allocated_bytes);
    let largest = children.first().map_or(1, |&id| size_of(id)).max(1) as f32;
    let dir_path = tree.node_path(state.current_dir);
    let mut opened = None;

    egui::ScrollArea::vertical()
        .id_salt("listing")
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, children.len(), |ui, range| {
            for &id in &children[range] {
                let is_dir = is_dir(tree, id);
                let path = dir_path.join(tree.node_name_os(id));
                let marked = state.marks.contains(&path);
                let sense = if is_dir {
                    Sense::click()
                } else {
                    Sense::hover()
                };
                let (row, response) = table_row(ui, ROW_HEIGHT, &COLUMNS, marked, sense);
                row.cell(ui, 0, Align::Min, |ui| {
                    draw_mark(ui, &path, size_of(id), marked, &mut state.marks);
                    let (icon, color) = match tree.get(id).map(|node| node.kind) {
                        Some(FileKind::Directory) => (Icon::Folder, TEXT_SECONDARY),
                        Some(FileKind::Symlink) => (Icon::Symlink, TEXT_MUTED),
                        _ => (Icon::File, TEXT_MUTED),
                    };
                    paint_icon(ui, icon, 14.0, color);
                    let color = if is_dir { TEXT_PRIMARY } else { TEXT_SECONDARY };
                    truncated(ui, RichText::new(tree.node_name(id)).color(color));
                });
                row.cell(ui, 1, Align::Min, |ui| {
                    usage_bar(ui, size_of(id) as f32 / largest, 60.0, ACCENT);
                });
                row.cell(ui, 2, Align::Max, |ui| {
                    ui.label(mono(format_bytes(size_of(id))));
                });
                if response.clicked() {
                    opened = Some(id);
                }
            }
        });
    if let Some(id) = opened {
        state.open(id);
    }
}

fn draw_mark(ui: &mut egui::Ui, path: &Path, size: u64, marked: bool, marks: &mut Marks) {
    let mut checked = marked;
    if ui.checkbox(&mut checked, "").changed() {
        if checked {
            marks.insert(path.to_path_buf(), size);
        } else {
            marks.remove(path);
        }
    }
}

/// Dossiers de la racine du scan jusqu'à `dir`.
fn breadcrumb(tree: &ScanTree, dir: NodeId) -> Vec<(NodeId, String)> {
    let mut chain = Vec::new();
    let mut cursor = dir;
    while cursor != NodeId::ROOT
        && let Some(node) = tree.get(cursor)
    {
        chain.push((cursor, tree.node_name(cursor)));
        cursor = NodeId(node.parent);
    }
    chain.push((NodeId::ROOT, tree.root_path.to_string_lossy().into_owned()));
    chain.reverse();
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(dirs: &[&str]) -> ScanTree {
        let mut tree = ScanTree::new("/r".into());
        let root = tree.add_root(0, 0, 0);
        for dir in dirs {
            tree.add_child(root, dir.as_bytes(), FileKind::Directory, 1, 1, 0);
        }
        tree
    }

    #[test]
    fn a_new_scan_keeps_the_open_directory() {
        let old = tree(&["a", "b"]);
        let mut state = TreeViewState::default();
        state.open(old.find_path(Path::new("/r/a")).unwrap());

        let new = tree(&["c", "b", "a"]);
        state.replace_tree(Some(&old), &new);
        assert_eq!(new.node_path(state.current_dir), Path::new("/r/a"));
        assert_eq!(breadcrumb(&new, state.current_dir).len(), 2);

        state.replace_tree(Some(&new), &tree(&["b"]));
        assert_eq!(state.current_dir, NodeId::ROOT);
    }
}

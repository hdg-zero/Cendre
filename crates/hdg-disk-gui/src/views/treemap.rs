//! Treemap « squarified » interactive.

use egui::{CornerRadius, CursorIcon, Pos2, Rect, Sense, Vec2};
use hdg_disk_core::{FileKind, NodeId, ScanTree, format_bytes};

use crate::theme::{TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TRACK, treemap_color};

/// Bornes géométriques génériques pour le calcul squarified (testable sans contexte GUI).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectBounds {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectBounds {
    pub fn area(self) -> f32 {
        (self.w.max(0.0)) * (self.h.max(0.0))
    }
}

/// Rectangle calculé pour un nœud du treemap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreemapRect {
    pub node_id: u32,
    pub weight: u64,
    pub bounds: RectBounds,
}

/// Algorithme Squarified Treemap (Bruls, Huizing, van Wijk).
pub fn compute_squarified_layout(items: &[(u32, u64)], rect: RectBounds) -> Vec<TreemapRect> {
    let mut filtered: Vec<(u32, u64)> = items.iter().copied().filter(|&(_, w)| w > 0).collect();
    if filtered.is_empty() || rect.w <= 0.0 || rect.h <= 0.0 {
        return Vec::new();
    }
    filtered.sort_unstable_by_key(|item| std::cmp::Reverse(item.1));

    let total_weight: f64 = filtered.iter().map(|&(_, w)| w as f64).sum();
    let total_area = rect.area() as f64;
    if total_weight <= 0.0 || total_area <= 0.0 {
        return Vec::new();
    }

    let scaled: Vec<(u32, u64, f64)> = filtered
        .into_iter()
        .map(|(id, w)| (id, w, (w as f64 / total_weight) * total_area))
        .collect();

    let mut out = Vec::with_capacity(scaled.len());
    squarify(&scaled, Vec::new(), rect, &mut out);
    out
}

fn squarify(
    remaining: &[(u32, u64, f64)],
    mut row: Vec<(u32, u64, f64)>,
    rect: RectBounds,
    out: &mut Vec<TreemapRect>,
) {
    if remaining.is_empty() {
        layout_row(&row, rect, out);
        return;
    }

    let short_side = rect.w.min(rect.h) as f64;
    if short_side <= 0.0 {
        return;
    }

    let head = remaining[0];
    if row.is_empty() {
        row.push(head);
        squarify(&remaining[1..], row, rect, out);
        return;
    }

    let cur_worst = worst_aspect(&row, short_side);
    let mut candidate = row.clone();
    candidate.push(head);
    let new_worst = worst_aspect(&candidate, short_side);

    if new_worst <= cur_worst {
        squarify(&remaining[1..], candidate, rect, out);
    } else {
        let next_rect = layout_row(&row, rect, out);
        squarify(remaining, Vec::new(), next_rect, out);
    }
}

fn worst_aspect(row: &[(u32, u64, f64)], short_side: f64) -> f64 {
    let sum: f64 = row.iter().map(|r| r.2).sum();
    if sum <= 0.0 || short_side <= 0.0 {
        return f64::INFINITY;
    }
    let s2 = sum * sum;
    let w2 = short_side * short_side;
    let mut worst = 0.0f64;
    for &(_, _, area) in row {
        if area <= 0.0 {
            continue;
        }
        let r1 = (w2 * area) / s2;
        let r2 = s2 / (w2 * area);
        worst = worst.max(r1.max(r2));
    }
    worst
}

fn layout_row(row: &[(u32, u64, f64)], rect: RectBounds, out: &mut Vec<TreemapRect>) -> RectBounds {
    let row_area: f64 = row.iter().map(|r| r.2).sum();
    if row.is_empty() || row_area <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
        return rect;
    }

    if rect.w >= rect.h {
        let col_w = (row_area / rect.h as f64) as f32;
        let col_w = col_w.min(rect.w);
        let mut cy = rect.y;
        for &(id, weight, area) in row {
            let item_h = if col_w > 0.0 {
                (area / col_w as f64) as f32
            } else {
                0.0
            };
            let clamped_h = item_h.min((rect.y + rect.h) - cy).max(0.0);
            out.push(TreemapRect {
                node_id: id,
                weight,
                bounds: RectBounds {
                    x: rect.x,
                    y: cy,
                    w: col_w,
                    h: clamped_h,
                },
            });
            cy += clamped_h;
        }
        RectBounds {
            x: rect.x + col_w,
            y: rect.y,
            w: (rect.w - col_w).max(0.0),
            h: rect.h,
        }
    } else {
        let row_h = (row_area / rect.w as f64) as f32;
        let row_h = row_h.min(rect.h);
        let mut cx = rect.x;
        for &(id, weight, area) in row {
            let item_w = if row_h > 0.0 {
                (area / row_h as f64) as f32
            } else {
                0.0
            };
            let clamped_w = item_w.min((rect.x + rect.w) - cx).max(0.0);
            out.push(TreemapRect {
                node_id: id,
                weight,
                bounds: RectBounds {
                    x: cx,
                    y: rect.y,
                    w: clamped_w,
                    h: row_h,
                },
            });
            cx += clamped_w;
        }
        RectBounds {
            x: rect.x,
            y: rect.y + row_h,
            w: rect.w,
            h: (rect.h - row_h).max(0.0),
        }
    }
}

/// Action utilisateur émise par le treemap.
pub enum TreemapAction {
    None,
    EnterDir(NodeId),
    GoUp,
}

/// Au-delà, les plus petits éléments sont réunis en un seul rectangle.
const MAX_ITEMS: usize = 120;
/// Identifiant de ce rectangle : aucun nœud ne le porte.
const REST: u32 = u32::MAX;
const GAP: f32 = 2.0;

/// Éléments à représenter. Leur somme est celle du dossier, pour que les surfaces soient justes.
fn treemap_items(tree: &ScanTree, children: &[NodeId]) -> Vec<(u32, u64)> {
    let size_of = |id: &NodeId| tree.get(*id).map_or(0, |node| node.allocated_bytes);
    let (shown, rest) = children.split_at(children.len().min(MAX_ITEMS));
    let mut items: Vec<(u32, u64)> = shown.iter().map(|id| (id.0, size_of(id))).collect();
    items.push((REST, rest.iter().map(size_of).sum()));
    items.retain(|&(_, size)| size > 0);
    items
}

/// Dessine la treemap de `children`, contenu trié de `dir`.
pub fn draw_treemap(
    ui: &mut egui::Ui,
    tree: &ScanTree,
    dir: NodeId,
    children: &[NodeId],
    owner_names: &[String],
) -> TreemapAction {
    let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click());
    let rect = response.rect;
    let items = treemap_items(tree, children);
    if items.is_empty() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Dossier vide",
            egui::FontId::proportional(13.0),
            TEXT_MUTED,
        );
    }

    let bounds = RectBounds {
        x: rect.min.x,
        y: rect.min.y,
        w: rect.width(),
        h: rect.height(),
    };
    let pointer = response.hover_pos();
    let mut hovered = None;
    for tile in compute_squarified_layout(&items, bounds) {
        let RectBounds { x, y, w, h } = tile.bounds;
        if w < GAP + 1.0 || h < GAP + 1.0 {
            continue;
        }
        let area = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w - GAP, h - GAP));
        let node = tree.get(NodeId(tile.node_id));
        let mut fill = match node {
            Some(node) if node.owner_id != u32::MAX => treemap_color(node.owner_id),
            Some(_) => treemap_color(tile.node_id),
            None => TRACK,
        };
        if node.is_some_and(|node| node.kind != FileKind::Directory) {
            fill = fill.gamma_multiply(0.7);
        }
        if pointer.is_some_and(|pos| area.contains(pos)) {
            fill = fill.lerp_to_gamma(TEXT_PRIMARY, 0.14);
            hovered = Some(tile);
        }
        painter.rect_filled(area, CornerRadius::same(4), fill);
        draw_tile_label(
            &painter,
            area,
            &tile_name(tree, &tile, children),
            tile.weight,
        );
    }

    let hovered_node =
        hovered.and_then(|tile| Some((NodeId(tile.node_id), tree.get(NodeId(tile.node_id))?)));
    let hovered_dir = hovered_node
        .filter(|(_, node)| node.kind == FileKind::Directory)
        .map(|(id, _)| id);
    let clicked = response.clicked();
    let secondary_clicked = response.secondary_clicked();
    if let Some((id, node)) = hovered_node {
        let total = tree.get(dir).map_or(1, |n| n.allocated_bytes).max(1);
        let share = node.allocated_bytes as f64 / total as f64 * 100.0;
        let owner = owner_names
            .get(node.owner_id as usize)
            .map_or("Orphelin", String::as_str);
        let cursor = if hovered_dir.is_some() {
            CursorIcon::PointingHand
        } else {
            CursorIcon::Default
        };
        response
            .on_hover_cursor(cursor)
            .on_hover_text_at_pointer(format!(
                "{}\n{} ({share:.1} %)\n{owner}",
                tree.node_name(id),
                format_bytes(node.allocated_bytes),
            ));
    }

    match hovered_dir {
        Some(id) if clicked => TreemapAction::EnterDir(id),
        _ if secondary_clicked => TreemapAction::GoUp,
        _ => TreemapAction::None,
    }
}

fn tile_name(tree: &ScanTree, tile: &TreemapRect, children: &[NodeId]) -> String {
    if tile.node_id == REST {
        format!("{} autres", children.len() - MAX_ITEMS)
    } else {
        tree.node_name(NodeId(tile.node_id))
    }
}

/// Nom, puis taille si elle tient. Un nom trop long est coupé par le bord du rectangle.
fn draw_tile_label(painter: &egui::Painter, area: Rect, name: &str, size: u64) {
    const LINE_HEIGHT: f32 = 15.0;
    let text_area = area.shrink2(Vec2::new(8.0, 6.0));
    if text_area.width() < 38.0 || text_area.height() < LINE_HEIGHT {
        return;
    }
    let layout =
        |text: String, color| painter.layout_no_wrap(text, egui::FontId::proportional(11.5), color);
    let name = layout(name.to_owned(), TEXT_PRIMARY);
    let size = layout(format_bytes(size), TEXT_SECONDARY);
    let has_size = text_area.height() >= 2.0 * LINE_HEIGHT && size.size().x <= text_area.width();

    let painter = painter.with_clip_rect(area.shrink(4.0));
    painter.galley(text_area.min, name, TEXT_PRIMARY);
    if has_size {
        let position = text_area.min + Vec2::new(0.0, LINE_HEIGHT);
        painter.galley(position, size, TEXT_SECONDARY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squarified_layout_preserves_bounds_and_area() {
        let items = vec![(1, 600), (2, 300), (3, 100), (4, 0)];
        let bounds = RectBounds {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 500.0,
        };
        let rects = compute_squarified_layout(&items, bounds);
        assert_eq!(rects.len(), 3);

        let sum_area: f32 = rects.iter().map(|r| r.bounds.area()).sum();
        assert!((sum_area - bounds.area()).abs() < 1.0);
        for r in rects {
            assert!(r.bounds.x >= 0.0 && r.bounds.y >= 0.0);
            assert!(r.bounds.x + r.bounds.w <= bounds.w + 0.01);
            assert!(r.bounds.y + r.bounds.h <= bounds.h + 0.01);
        }

        assert!(compute_squarified_layout(&[], bounds).is_empty());
    }

    #[test]
    fn small_items_are_merged_without_losing_their_size() {
        let mut tree = ScanTree::new("/r".into());
        let root = tree.add_root(0, 0, 0);
        for i in 0..200u64 {
            tree.add_child(root, i.to_string().as_bytes(), FileKind::File, i, i, 0);
        }
        let children = tree.sorted_children(root);
        let items = treemap_items(&tree, &children);
        assert_eq!(items.len(), MAX_ITEMS + 1);
        assert_eq!(items.iter().map(|(_, size)| size).sum::<u64>(), 199 * 100);
        assert_eq!(items[MAX_ITEMS].0, REST);
    }
}

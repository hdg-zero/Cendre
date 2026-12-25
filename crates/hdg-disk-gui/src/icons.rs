//! Icônes vectorielles nettes peintes directement via `egui::Painter` (zéro emoji, zéro glyphe manquant).

use egui::{
    Color32, CornerRadius, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui,
    Vec2,
};

use crate::theme::{ACCENT, TEXT_PRIMARY};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Sources,
    Programs,
    Tree,
    Growth,
    Live,
    Folder,
    File,
    Symlink,
    ArrowUp,
    Scan,
    Stop,
    Trash,
    Log,
    Search,
    Warning,
    ChevronRight,
    ChevronDown,
    Close,
    Copy,
    Drive,
    Lock,
}

impl Icon {
    #[cfg(test)]
    pub const ALL: [Icon; 21] = [
        Icon::Sources,
        Icon::Programs,
        Icon::Tree,
        Icon::Growth,
        Icon::Live,
        Icon::Folder,
        Icon::File,
        Icon::Symlink,
        Icon::ArrowUp,
        Icon::Scan,
        Icon::Stop,
        Icon::Trash,
        Icon::Log,
        Icon::Search,
        Icon::Warning,
        Icon::ChevronRight,
        Icon::ChevronDown,
        Icon::Close,
        Icon::Copy,
        Icon::Drive,
        Icon::Lock,
    ];
}

const LOGO_RING: Color32 = Color32::from_rgb(60, 70, 79);

/// Peint le logo : un disque dont un secteur est détaché, l'espace attribué à un programme.
/// Même dessin que `packaging/arch/hdg-disk.svg`.
pub fn draw_logo(painter: &Painter, rect: Rect) {
    // Sans le cadre de l'icône d'application, le disque occupe toute la place.
    let side = rect.width() * 1.45;

    let arc = |center: Pos2, from_deg: f32, to_deg: f32| -> Vec<Pos2> {
        (0..=32)
            .map(|step| {
                let angle = (from_deg + (to_deg - from_deg) * step as f32 / 32.0).to_radians();
                center + Vec2::angled(angle) * side * 0.27
            })
            .collect()
    };
    let width = side * 0.115;
    let center = rect.center();
    painter.add(Shape::line(
        arc(center, 8.0, 262.0),
        Stroke::new(width, LOGO_RING),
    ));
    let detached = center + Vec2::new(0.045, -0.045) * side;
    painter.add(Shape::line(
        arc(detached, -90.0, 0.0),
        Stroke::new(width, ACCENT),
    ));
    painter.circle_filled(center, side * 0.055, TEXT_PRIMARY);
}

/// Alloue un carré `size x size` et y peint l'icône demandée.
pub fn paint_icon(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    draw_icon(ui.painter(), rect, icon, color);
    response
}

/// Dessine une icône vectorielle dans `rect` avec `color`.
pub fn draw_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let p = |nx: f32, ny: f32| -> Pos2 {
        Pos2::new(
            rect.min.x + nx * rect.width(),
            rect.min.y + ny * rect.height(),
        )
    };
    let w = (rect.width() * 0.105).clamp(1.3, 2.2);
    let stroke = Stroke::new(w, color);

    match icon {
        Icon::Sources => {
            // Pile de 3 couches / losanges superposés
            let top = vec![p(0.50, 0.15), p(0.84, 0.33), p(0.50, 0.51), p(0.16, 0.33)];
            painter.add(Shape::closed_line(top, stroke));
            painter.line_segment([p(0.16, 0.52), p(0.50, 0.70)], stroke);
            painter.line_segment([p(0.50, 0.70), p(0.84, 0.52)], stroke);
            painter.line_segment([p(0.16, 0.70), p(0.50, 0.87)], stroke);
            painter.line_segment([p(0.50, 0.87), p(0.84, 0.70)], stroke);
        }
        Icon::Programs => {
            // Grille 2x2 de tuiles arrondies
            let cells = [
                Rect::from_min_max(p(0.16, 0.16), p(0.45, 0.45)),
                Rect::from_min_max(p(0.55, 0.16), p(0.84, 0.45)),
                Rect::from_min_max(p(0.16, 0.55), p(0.45, 0.84)),
                Rect::from_min_max(p(0.55, 0.55), p(0.84, 0.84)),
            ];
            for r in cells {
                painter.rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Middle);
            }
        }
        Icon::Tree => {
            // Arborescence hiérarchique
            painter.rect_stroke(
                Rect::from_min_max(p(0.16, 0.16), p(0.40, 0.38)),
                CornerRadius::same(2),
                stroke,
                StrokeKind::Middle,
            );
            painter.line_segment([p(0.28, 0.38), p(0.28, 0.76)], stroke);
            painter.line_segment([p(0.28, 0.50), p(0.50, 0.50)], stroke);
            painter.line_segment([p(0.28, 0.76), p(0.50, 0.76)], stroke);
            painter.rect_stroke(
                Rect::from_min_max(p(0.50, 0.41), p(0.84, 0.59)),
                CornerRadius::same(2),
                stroke,
                StrokeKind::Middle,
            );
            painter.rect_stroke(
                Rect::from_min_max(p(0.50, 0.67), p(0.84, 0.85)),
                CornerRadius::same(2),
                stroke,
                StrokeKind::Middle,
            );
        }
        Icon::Growth => {
            // Courbe ascendante + pointe de flèche
            let pts = vec![p(0.15, 0.76), p(0.38, 0.54), p(0.55, 0.64), p(0.84, 0.25)];
            painter.add(Shape::line(pts, stroke));
            painter.line_segment([p(0.66, 0.25), p(0.84, 0.25)], stroke);
            painter.line_segment([p(0.84, 0.25), p(0.84, 0.43)], stroke);
        }
        Icon::Live => {
            // Signal de pouls en direct
            let pts = vec![
                p(0.10, 0.52),
                p(0.28, 0.52),
                p(0.39, 0.22),
                p(0.54, 0.80),
                p(0.67, 0.40),
                p(0.75, 0.52),
                p(0.90, 0.52),
            ];
            painter.add(Shape::line(pts, stroke));
        }
        Icon::Folder => {
            // Dossier avec onglet et remplissage léger
            let body = vec![
                p(0.13, 0.26),
                p(0.42, 0.26),
                p(0.50, 0.35),
                p(0.87, 0.35),
                p(0.87, 0.80),
                p(0.13, 0.80),
            ];
            painter.add(Shape::convex_polygon(
                body.clone(),
                color.gamma_multiply(0.18),
                Stroke::NONE,
            ));
            painter.add(Shape::closed_line(body, stroke));
        }
        Icon::File => {
            // Feuille de fichier avec coin plié
            let outline = vec![
                p(0.24, 0.14),
                p(0.60, 0.14),
                p(0.78, 0.32),
                p(0.78, 0.86),
                p(0.24, 0.86),
            ];
            painter.add(Shape::closed_line(outline, stroke));
            painter.line_segment([p(0.60, 0.14), p(0.60, 0.32)], stroke);
            painter.line_segment([p(0.60, 0.32), p(0.78, 0.32)], stroke);
        }
        Icon::Symlink => {
            // Cadre + flèche diagonale sortante
            painter.line_segment([p(0.46, 0.24), p(0.22, 0.24)], stroke);
            painter.line_segment([p(0.22, 0.24), p(0.22, 0.78)], stroke);
            painter.line_segment([p(0.22, 0.78), p(0.76, 0.78)], stroke);
            painter.line_segment([p(0.76, 0.78), p(0.76, 0.54)], stroke);
            painter.line_segment([p(0.44, 0.56), p(0.82, 0.18)], stroke);
            painter.line_segment([p(0.58, 0.18), p(0.82, 0.18)], stroke);
            painter.line_segment([p(0.82, 0.18), p(0.82, 0.42)], stroke);
        }
        Icon::ArrowUp => {
            painter.line_segment([p(0.50, 0.82), p(0.50, 0.20)], stroke);
            painter.line_segment([p(0.25, 0.44), p(0.50, 0.19)], stroke);
            painter.line_segment([p(0.75, 0.44), p(0.50, 0.19)], stroke);
        }
        Icon::Scan => {
            // Double arc circulaire de rafraîchissement / scan
            let r = rect.width() * 0.33;
            let c = rect.center();
            let mut top_arc = Vec::with_capacity(12);
            let mut bot_arc = Vec::with_capacity(12);
            for i in 0..=10 {
                let t = i as f32 / 10.0;
                let a1 = std::f32::consts::PI * (1.15 + 0.75 * t);
                top_arc.push(Pos2::new(c.x + r * a1.cos(), c.y + r * a1.sin()));
                let a2 = std::f32::consts::PI * (0.15 + 0.75 * t);
                bot_arc.push(Pos2::new(c.x + r * a2.cos(), c.y + r * a2.sin()));
            }
            painter.add(Shape::line(top_arc, stroke));
            painter.add(Shape::line(bot_arc, stroke));
            painter.line_segment([p(0.72, 0.20), p(0.84, 0.34)], stroke);
            painter.line_segment([p(0.84, 0.34), p(0.67, 0.37)], stroke);
            painter.line_segment([p(0.28, 0.80), p(0.16, 0.66)], stroke);
            painter.line_segment([p(0.16, 0.66), p(0.33, 0.63)], stroke);
        }
        Icon::Stop => {
            let box_rect = Rect::from_min_max(p(0.24, 0.24), p(0.76, 0.76));
            painter.rect_filled(box_rect, CornerRadius::same(2), color);
        }
        Icon::Trash => {
            painter.line_segment([p(0.20, 0.28), p(0.80, 0.28)], stroke);
            painter.line_segment([p(0.38, 0.28), p(0.38, 0.18)], stroke);
            painter.line_segment([p(0.38, 0.18), p(0.62, 0.18)], stroke);
            painter.line_segment([p(0.62, 0.18), p(0.62, 0.28)], stroke);
            let bin = vec![p(0.27, 0.28), p(0.73, 0.28), p(0.68, 0.84), p(0.32, 0.84)];
            painter.add(Shape::closed_line(bin, stroke));
            painter.line_segment([p(0.43, 0.42), p(0.44, 0.71)], stroke);
            painter.line_segment([p(0.57, 0.42), p(0.56, 0.71)], stroke);
        }
        Icon::Log => {
            painter.line_segment([p(0.18, 0.28), p(0.82, 0.28)], stroke);
            painter.line_segment([p(0.18, 0.50), p(0.82, 0.50)], stroke);
            painter.line_segment([p(0.18, 0.72), p(0.62, 0.72)], stroke);
        }
        Icon::Search => {
            let center = p(0.43, 0.43);
            let radius = rect.width() * 0.24;
            painter.circle_stroke(center, radius, stroke);
            painter.line_segment([p(0.61, 0.61), p(0.84, 0.84)], stroke);
        }
        Icon::Warning => {
            let tri = vec![p(0.50, 0.16), p(0.86, 0.82), p(0.14, 0.82)];
            painter.add(Shape::convex_polygon(
                tri.clone(),
                color.gamma_multiply(0.16),
                Stroke::NONE,
            ));
            painter.add(Shape::closed_line(tri, stroke));
            painter.line_segment([p(0.50, 0.40), p(0.50, 0.60)], stroke);
            painter.circle_filled(p(0.50, 0.71), (w * 0.65).max(1.1), color);
        }
        Icon::ChevronRight => {
            painter.line_segment([p(0.36, 0.22), p(0.66, 0.50)], stroke);
            painter.line_segment([p(0.66, 0.50), p(0.36, 0.78)], stroke);
        }
        Icon::ChevronDown => {
            painter.line_segment([p(0.22, 0.36), p(0.50, 0.66)], stroke);
            painter.line_segment([p(0.50, 0.66), p(0.78, 0.36)], stroke);
        }
        Icon::Close => {
            painter.line_segment([p(0.24, 0.24), p(0.76, 0.76)], stroke);
            painter.line_segment([p(0.76, 0.24), p(0.24, 0.76)], stroke);
        }
        Icon::Drive => {
            // Boîtier de disque avec voyant
            let body = Rect::from_min_max(p(0.12, 0.26), p(0.88, 0.76));
            painter.rect_stroke(body, CornerRadius::same(3), stroke, StrokeKind::Middle);
            painter.line_segment([p(0.12, 0.54), p(0.88, 0.54)], stroke);
            painter.circle_filled(p(0.73, 0.65), (w * 0.7).max(1.1), color);
        }
        Icon::Lock => {
            let body = Rect::from_min_max(p(0.22, 0.46), p(0.78, 0.84));
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Middle);
            let shackle = vec![
                p(0.33, 0.46),
                p(0.33, 0.30),
                p(0.42, 0.18),
                p(0.58, 0.18),
                p(0.67, 0.30),
                p(0.67, 0.46),
            ];
            painter.add(Shape::line(shackle, stroke));
        }
        Icon::Copy => {
            let back = Rect::from_min_max(p(0.36, 0.16), p(0.84, 0.66));
            painter.rect_stroke(back, CornerRadius::same(2), stroke, StrokeKind::Middle);
            let front = Rect::from_min_max(p(0.16, 0.34), p(0.64, 0.84));
            painter.rect_filled(front, CornerRadius::same(2), color.gamma_multiply(0.15));
            painter.rect_stroke(front, CornerRadius::same(2), stroke, StrokeKind::Middle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_icons_defined() {
        assert_eq!(Icon::ALL.len(), 21);
    }
}

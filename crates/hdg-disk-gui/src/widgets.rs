//! Composants d'interface partagés, sans contour ni décoration.

use egui::{
    Align, Color32, CornerRadius, CursorIcon, FontId, Frame, Layout, Margin, Pos2, Rect, Response,
    RichText, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2,
};
use hdg_disk_core::format_bytes;

use crate::icons::{Icon, draw_icon, paint_icon};
use crate::theme::{
    ACCENT, ACCENT_HOVER, ACCENT_INK, DANGER_RED, ROW_HOVER, ROW_SELECTED, SURFACE, SURFACE_HOVER,
    SURFACE_RAISED, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TRACK,
};

/// Marge intérieure des lignes : le texte des titres s'aligne sur celui des lignes.
const ROW_PADDING: f32 = 8.0;
const COLUMN_GAP: f32 = 12.0;
const RADIUS: CornerRadius = CornerRadius::same(8);

/// Surface d'un objet répété (un disque, un champ).
pub fn surface() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
}

/// Titre de la page, avec ses commandes à droite.
pub fn page_header(ui: &mut Ui, title: &str, add_controls: impl FnOnce(&mut Ui)) {
    let title = RichText::new(title).size(21.0).strong();
    split_row(ui, 32.0, |ui| _ = ui.label(title), add_controls);
    ui.add_space(12.0);
}

pub fn section_title(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).strong());
    ui.add_space(2.0);
}

/// Chiffre clé de la page.
pub struct Stat<'a> {
    pub label: &'a str,
    pub value: String,
    pub color: Color32,
}

impl<'a> Stat<'a> {
    pub fn new(label: &'a str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            color: TEXT_PRIMARY,
        }
    }

    pub fn color(mut self, color: Color32) -> Self {
        self.color = color;
        self
    }
}

/// Chiffres clés alignés sur une ligne.
pub fn stats(ui: &mut Ui, items: &[Stat<'_>]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 40.0;
        for item in items {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(item.label).small().color(TEXT_MUTED));
                ui.label(RichText::new(&item.value).size(19.0).color(item.color));
            });
        }
    });
    ui.add_space(14.0);
}

/// Libellé discret suivi de sa valeur, sur une ligne.
pub fn metric(ui: &mut Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        ui.label(RichText::new(label).small().color(TEXT_MUTED));
        ui.label(RichText::new(value).small().color(TEXT_SECONDARY));
    });
}

/// Petit texte en chasse fixe : chemins et tailles en colonne.
pub fn mono(text: impl Into<String>) -> RichText {
    RichText::new(text).monospace().size(12.0)
}

/// Date et heure locales d'un instant Unix, en secondes.
pub fn local_time(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%d/%m/%Y %H:%M")
        .to_string()
}

/// Icône cliquable, dont le fond n'apparaît qu'au survol.
pub fn icon_button(ui: &mut Ui, icon: Icon, hint: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    let active = response.hovered() || response.has_focus();
    if active {
        ui.painter().rect_filled(rect, RADIUS, SURFACE_HOVER);
    }
    let color = if active { TEXT_PRIMARY } else { TEXT_MUTED };
    draw_icon(ui.painter(), rect.shrink(5.5), icon, color);
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(hint)
}

pub fn copy_button(ui: &mut Ui, text: &str) {
    if icon_button(ui, Icon::Copy, "Copier").clicked() {
        ui.ctx().copy_text(text.to_owned());
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColSpec {
    Fixed(f32),
    Flex(f32),
}

/// Calcule des rectangles de colonnes exactement alignés dans `row_rect`.
fn table_columns_rects(row_rect: Rect, specs: &[ColSpec], gap: f32) -> Vec<Rect> {
    if specs.is_empty() {
        return Vec::new();
    }
    let gaps_total = gap * (specs.len().saturating_sub(1) as f32);
    let avail = (row_rect.width() - gaps_total).max(0.0);

    let mut fixed_sum = 0.0f32;
    let mut flex_min_sum = 0.0f32;
    let mut flex_count = 0usize;
    for &spec in specs {
        match spec {
            ColSpec::Fixed(w) => fixed_sum += w.max(0.0),
            ColSpec::Flex(min_w) => {
                flex_min_sum += min_w.max(0.0);
                flex_count += 1;
            }
        }
    }

    let extra_for_flex = if flex_count > 0 {
        (avail - fixed_sum - flex_min_sum).max(0.0) / (flex_count as f32)
    } else {
        0.0
    };

    let mut out = Vec::with_capacity(specs.len());
    let mut x = row_rect.min.x;
    for (idx, &spec) in specs.iter().enumerate() {
        let mut w = match spec {
            ColSpec::Fixed(fw) => fw.max(0.0),
            ColSpec::Flex(min_w) => min_w.max(0.0) + extra_for_flex,
        };
        let remaining = (row_rect.max.x - x).max(0.0);
        if idx + 1 == specs.len() && matches!(spec, ColSpec::Flex(_)) {
            w = remaining;
        } else {
            w = w.min(remaining);
        }
        out.push(Rect::from_min_size(
            Pos2::new(x, row_rect.min.y),
            Vec2::new(w, row_rect.height()),
        ));
        x += w + gap;
    }
    out
}

/// En-tête d'un tableau dont les lignes sont faites avec [`table_row`].
pub fn table_header(ui: &mut Ui, specs: &[ColSpec], titles: &[(&str, Align)]) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::hover());
    let row = Row {
        cells: row_cells(rect, specs),
    };
    for (index, &(title, align)) in titles.iter().enumerate() {
        row.cell(ui, index, align, |ui| {
            ui.label(RichText::new(title).small().color(TEXT_MUTED));
        });
    }
}

/// Colonnes d'une ligne de tableau.
pub struct Row {
    cells: Vec<Rect>,
}

impl Row {
    /// Remplit la colonne `index`, sans déborder ni de la colonne ni de la zone défilante.
    pub fn cell(&self, ui: &mut Ui, index: usize, align: Align, add: impl FnOnce(&mut Ui)) {
        let Some(&rect) = self.cells.get(index) else {
            return;
        };
        let layout = match align {
            Align::Max => Layout::right_to_left(Align::Center),
            _ => Layout::left_to_right(Align::Center),
        };
        let mut cell = ui.new_child(UiBuilder::new().max_rect(rect).layout(layout));
        cell.shrink_clip_rect(rect);
        add(&mut cell);
    }
}

fn row_cells(rect: Rect, specs: &[ColSpec]) -> Vec<Rect> {
    table_columns_rects(rect.shrink2(Vec2::new(ROW_PADDING, 0.0)), specs, COLUMN_GAP)
}

/// Ligne de tableau, éclairée au survol. Elle n'est cliquable que si `sense` le demande.
pub fn table_row(
    ui: &mut Ui,
    height: f32,
    specs: &[ColSpec],
    selected: bool,
    sense: Sense,
) -> (Row, Response) {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), sense);
    if selected || response.has_focus() {
        ui.painter().rect_filled(rect, RADIUS, ROW_SELECTED);
    } else if response.hovered() {
        ui.painter().rect_filled(rect, RADIUS, ROW_HOVER);
    }
    let row = Row {
        cells: row_cells(rect, specs),
    };
    let response = if sense.senses_click() {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    };
    (row, response)
}

/// Texte d'une ligne, coupé s'il dépasse et complet au survol.
pub fn truncated(ui: &mut Ui, text: RichText) -> Response {
    ui.add(egui::Label::new(text).truncate().selectable(false))
}

pub fn status_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

pub fn usage_bar(ui: &mut Ui, ratio: f32, width: f32, color: Color32) {
    const HEIGHT: f32 = 4.0;
    let radius = CornerRadius::same(2);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, HEIGHT), Sense::hover());
    ui.painter().rect_filled(rect, radius, TRACK);
    if ratio > 0.0 {
        let filled = (width * ratio.min(1.0)).max(HEIGHT);
        let rect = Rect::from_min_size(rect.min, Vec2::new(filled, HEIGHT));
        ui.painter().rect_filled(rect, radius, color);
    }
}

/// Répartition d'un total : une part par segment `(libellé, octets, couleur)`.
pub fn segmented_bar(ui: &mut Ui, segments: &[(&str, u64, Color32)]) {
    const HEIGHT: f32 = 8.0;
    const GAP: f32 = 2.0;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), HEIGHT), Sense::hover());
    let total: u64 = segments.iter().map(|(_, bytes, _)| bytes).sum();
    if total == 0 {
        ui.painter().rect_filled(rect, CornerRadius::same(4), TRACK);
        return;
    }

    let pointer = response.hover_pos();
    let mut hovered = None;
    let mut x = rect.min.x;
    for &(label, bytes, color) in segments {
        let share = bytes as f64 / total as f64;
        let width = (f64::from(rect.width()) * share) as f32;
        let part = Rect::from_min_size(Pos2::new(x, rect.min.y), Vec2::new(width, HEIGHT));
        x += width;
        if pointer.is_some_and(|pos| part.contains(pos)) {
            hovered = Some(format!(
                "{label} : {} ({:.1} %)",
                format_bytes(bytes),
                share * 100.0
            ));
        }
        let visible = Rect::from_min_size(part.min, Vec2::new((width - GAP).max(1.0), HEIGHT));
        ui.painter()
            .rect_filled(visible, CornerRadius::same(2), color);
    }
    if let Some(text) = hovered {
        response.on_hover_text(text);
    }
}

#[derive(Clone, Copy)]
enum ButtonStyle {
    /// Action principale de la vue.
    Primary,
    /// Action possible.
    Secondary,
    /// Action répétée sur chaque ligne : un simple texte jusqu'au survol.
    Quiet,
    /// Action destructive.
    Danger,
}

impl ButtonStyle {
    /// Fond au repos, fond au survol et couleur du texte.
    fn colors(self) -> (Color32, Color32, Color32) {
        match self {
            Self::Primary => (ACCENT, ACCENT_HOVER, ACCENT_INK),
            Self::Secondary => (SURFACE_RAISED, SURFACE_HOVER, TEXT_PRIMARY),
            Self::Quiet => (Color32::TRANSPARENT, SURFACE_HOVER, TEXT_SECONDARY),
            Self::Danger => (
                DANGER_RED.gamma_multiply(0.16),
                DANGER_RED.gamma_multiply(0.28),
                DANGER_RED,
            ),
        }
    }
}

fn button(ui: &mut Ui, style: ButtonStyle, icon: Option<Icon>, label: &str) -> Response {
    const ICON_SIZE: f32 = 14.0;
    let (rest, hover, ink) = style.colors();
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(13.0), ink);
    let padding = ui.spacing().button_padding.x;
    let icon_width = icon.map_or(0.0, |_| ICON_SIZE + 7.0);
    let size = Vec2::new(galley.size().x + icon_width + 2.0 * padding, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));

    let fill = if response.hovered() { hover } else { rest };
    ui.painter().rect_filled(rect, RADIUS, fill);
    if response.has_focus() {
        let stroke = Stroke::new(1.0, ACCENT);
        ui.painter()
            .rect_stroke(rect, RADIUS, stroke, StrokeKind::Outside);
    }
    let mut x = rect.min.x + padding;
    if let Some(icon) = icon {
        let center = Pos2::new(x + ICON_SIZE / 2.0, rect.center().y);
        let icon_rect = Rect::from_center_size(center, Vec2::splat(ICON_SIZE));
        draw_icon(ui.painter(), icon_rect, icon, ink);
        x += icon_width;
    }
    let text_pos = Pos2::new(x, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, ink);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn primary_button(ui: &mut Ui, label: &str) -> Response {
    button(ui, ButtonStyle::Primary, None, label)
}

pub fn primary_icon_button(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    button(ui, ButtonStyle::Primary, Some(icon), label)
}

pub fn secondary_button(ui: &mut Ui, label: &str) -> Response {
    button(ui, ButtonStyle::Secondary, None, label)
}

pub fn secondary_icon_button(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    button(ui, ButtonStyle::Secondary, Some(icon), label)
}

pub fn quiet_button(ui: &mut Ui, label: &str) -> Response {
    button(ui, ButtonStyle::Quiet, None, label)
}

pub fn danger_button(ui: &mut Ui, label: &str) -> Response {
    button(ui, ButtonStyle::Danger, None, label)
}

pub fn danger_icon_button(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    button(ui, ButtonStyle::Danger, Some(icon), label)
}

/// Filtre qui sert aussi de légende : un point de couleur, un nom et une valeur.
pub fn filter_chip(
    ui: &mut Ui,
    selected: bool,
    label: &str,
    value: &str,
    dot: Option<Color32>,
) -> Response {
    chip(ui, Sense::click(), selected, label, value, dot).on_hover_cursor(CursorIcon::PointingHand)
}

/// Entrée de légende, sans action.
pub fn legend_item(ui: &mut Ui, label: &str, value: &str, dot: Color32) {
    chip(ui, Sense::hover(), false, label, value, Some(dot));
}

fn chip(
    ui: &mut Ui,
    sense: Sense,
    selected: bool,
    label: &str,
    value: &str,
    dot: Option<Color32>,
) -> Response {
    let ink = if selected {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };
    let font = FontId::proportional(12.5);
    let label = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), ink);
    let value = ui
        .painter()
        .layout_no_wrap(value.to_owned(), font, TEXT_MUTED);
    let dot_width = dot.map_or(0.0, |_| 13.0);
    let size = Vec2::new(
        label.size().x + value.size().x + dot_width + 6.0 + 2.0 * ROW_PADDING,
        26.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, sense);
    if selected || response.has_focus() {
        ui.painter().rect_filled(rect, RADIUS, SURFACE_RAISED);
    } else if sense.senses_click() && response.hovered() {
        ui.painter().rect_filled(rect, RADIUS, ROW_HOVER);
    }

    let mut x = rect.min.x + ROW_PADDING;
    if let Some(color) = dot {
        ui.painter()
            .circle_filled(Pos2::new(x + 3.5, rect.center().y), 3.5, color);
        x += dot_width;
    }
    let y = rect.center().y - label.size().y / 2.0;
    let value_x = x + label.size().x + 6.0;
    ui.painter().galley(Pos2::new(x, y), label, ink);
    ui.painter()
        .galley(Pos2::new(value_x, y), value, TEXT_MUTED);
    response
}

pub fn sidebar_nav_item(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    active: bool,
    badge: Option<&str>,
) -> Response {
    let size = Vec2::new(ui.available_width(), 34.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if active {
        ui.painter().rect_filled(rect, RADIUS, SURFACE_RAISED);
    } else if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, RADIUS, ROW_HOVER);
    }

    let ink = if active { TEXT_PRIMARY } else { TEXT_SECONDARY };
    let icon_center = Pos2::new(rect.min.x + 19.0, rect.center().y);
    draw_icon(
        ui.painter(),
        Rect::from_center_size(icon_center, Vec2::splat(16.0)),
        icon,
        if active { ACCENT } else { TEXT_MUTED },
    );
    ui.painter().text(
        Pos2::new(rect.min.x + 38.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.5),
        ink,
    );
    if let Some(badge) = badge {
        ui.painter().text(
            Pos2::new(rect.max.x - 10.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            badge,
            FontId::proportional(11.5),
            TEXT_MUTED,
        );
    }
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Message temporaire en tête de page, avec ses commandes à droite.
pub fn banner(ui: &mut Ui, color: Color32, text: &str, add_controls: impl FnOnce(&mut Ui)) {
    let label = RichText::new(text).color(color);
    message_block(ui, color.gamma_multiply(0.10), label, add_controls);
    ui.add_space(12.0);
}

/// Bloc de texte sur plusieurs lignes si besoin, avec ses commandes à droite.
pub fn message_block(
    ui: &mut Ui,
    fill: Color32,
    text: RichText,
    add_controls: impl FnOnce(&mut Ui),
) {
    Frame::new()
        .fill(fill)
        .corner_radius(RADIUS)
        .inner_margin(Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Alignés en haut : le bloc s'agrandit vers le bas quand le texte passe à la ligne.
            ui.horizontal_top(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    add_controls(ui);
                    ui.vertical(|ui| {
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(text).wrap());
                        ui.add_space(4.0);
                    });
                });
            });
        });
}

/// Ligne de hauteur fixe : à gauche ce qu'ajoute `add_left`, à droite `add_right`.
pub fn split_row(
    ui: &mut Ui,
    height: f32,
    add_left: impl FnOnce(&mut Ui),
    add_right: impl FnOnce(&mut Ui),
) {
    let size = Vec2::new(ui.available_width(), height);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        add_right(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), add_left);
    });
}

pub fn empty_state(ui: &mut Ui, icon: Icon, title: &str, subtitle: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(64.0);
        paint_icon(ui, icon, 28.0, TEXT_MUTED);
        ui.add_space(10.0);
        ui.label(RichText::new(title).size(15.0));
        ui.label(RichText::new(subtitle).color(TEXT_MUTED));
    });
}

/// Champ de saisie sur une ligne.
pub fn text_field(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    field_frame()
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(value)
                    .frame(Frame::NONE)
                    .hint_text(hint)
                    .margin(Margin::ZERO)
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(width - 2.0 * ROW_PADDING),
            )
        })
        .inner
}

pub fn search_input(ui: &mut Ui, value: &mut String, hint: &str) {
    const WIDTH: f32 = 220.0;
    field_frame().show(ui, |ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(WIDTH, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                paint_icon(ui, Icon::Search, 13.0, TEXT_MUTED);
                ui.add(
                    egui::TextEdit::singleline(value)
                        .frame(Frame::NONE)
                        .hint_text(hint)
                        .margin(Margin::ZERO)
                        .align(egui::Align2::LEFT_CENTER)
                        .desired_width(WIDTH - 48.0),
                );
                let clear = !value.is_empty() && {
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::splat(13.0), Sense::click());
                    draw_icon(ui.painter(), rect, Icon::Close, TEXT_MUTED);
                    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
                };
                if clear {
                    value.clear();
                }
            },
        );
    });
}

fn field_frame() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .corner_radius(RADIUS)
        .inner_margin(Margin::symmetric(ROW_PADDING as i8, 5))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_columns_rects_stay_within_bounds_and_non_overlapping() {
        let row = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(600.0, 30.0));
        let specs = [
            ColSpec::Flex(120.0),
            ColSpec::Fixed(90.0),
            ColSpec::Fixed(110.0),
            ColSpec::Fixed(100.0),
        ];
        let cols = table_columns_rects(row, &specs, 8.0);
        assert_eq!(cols.len(), 4);
        assert!((cols[0].width() - 276.0).abs() < 0.1);
        assert!((cols[1].width() - 90.0).abs() < 0.1);
        assert!((cols[2].width() - 110.0).abs() < 0.1);
        assert!((cols[3].width() - 100.0).abs() < 0.1);
        for w in cols.windows(2) {
            assert!(w[0].max.x <= w[1].min.x);
        }
        assert!(cols[3].max.x <= row.max.x + 0.01);
        assert!(table_columns_rects(row, &[], 8.0).is_empty());
    }
}

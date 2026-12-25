//! Vue Croissance : comparaison de deux scans et courbe des principaux propriétaires.

use egui::{Align, Pos2, Rect, RichText, Sense, Shape, Stroke, Vec2};
use hdg_disk_core::{format_bytes, format_signed_bytes};
use hdg_disk_index::{GrowthSummary, OwnerSeries, ScanRecord};

use crate::icons::{Icon, paint_icon};
use crate::theme::{TEXT_MUTED, TEXT_SECONDARY, TRACK, growth_color, series_color};
use crate::widgets::{
    ColSpec, Stat, empty_state, legend_item, local_time, mono, page_header, section_title, stats,
    table_row, truncated,
};

#[derive(Default)]
pub struct GrowthViewState {
    /// Scans du dossier affiché, du plus ancien au plus récent.
    pub scans: Vec<ScanRecord>,
    pub selected_old_idx: usize,
    pub selected_new_idx: usize,
    pub summary: Option<GrowthSummary>,
    pub timeseries: Vec<OwnerSeries>,
}

const COLUMNS: [ColSpec; 2] = [ColSpec::Flex(120.0), ColSpec::Fixed(96.0)];
const ROW_HEIGHT: f32 = 28.0;
const MAX_ROWS: usize = 40;
const PANEL_GAP: f32 = 32.0;
const CHART_HEIGHT: f32 = 170.0;

/// Affiche la vue. Renvoie les deux scans à comparer quand le choix change.
pub fn draw_growth_view(ui: &mut egui::Ui, state: &mut GrowthViewState) -> Option<(u64, u64)> {
    if state.scans.len() < 2 {
        page_header(ui, "Croissance", |_| {});
        empty_state(
            ui,
            Icon::Growth,
            "Historique insuffisant",
            "La comparaison demande au moins deux scans du même dossier.",
        );
        return None;
    }

    let previous = (state.selected_old_idx, state.selected_new_idx);
    page_header(ui, "Croissance", |ui| {
        let scans = &state.scans;
        scan_selector(ui, "growth_new", scans, &mut state.selected_new_idx);
        paint_icon(ui, Icon::ChevronRight, 12.0, TEXT_MUTED);
        scan_selector(ui, "growth_old", scans, &mut state.selected_old_idx);
    });
    let old = &state.scans[state.selected_old_idx];
    let new = &state.scans[state.selected_new_idx];
    let changed = previous != (state.selected_old_idx, state.selected_new_idx);
    let request = changed.then_some((old.scan_id, new.scan_id));

    if let Some(summary) = &state.summary {
        let delta = summary.dir_diff.total_delta_allocated;
        stats(
            ui,
            &[
                Stat::new("Évolution", format_signed_bytes(delta)).color(growth_color(delta)),
                Stat::new("Avant", format_bytes(old.total_allocated)),
                Stat::new("Après", format_bytes(new.total_allocated)),
            ],
        );
    }
    draw_chart(ui, &state.timeseries);

    if let Some(summary) = &state.summary {
        ui.columns(2, |columns| {
            columns[0].set_max_width(columns[0].available_width() - PANEL_GAP);
            section_title(&mut columns[0], "Par programme");
            let owners = summary.owner_diffs.iter().map(|diff| {
                let name = RichText::new(&diff.owner);
                (name, diff.layer.label_fr(), diff.delta_allocated)
            });
            draw_changes(&mut columns[0], "growth_owners", owners);

            section_title(&mut columns[1], "Par dossier");
            let dirs = summary.dir_diff.entries.iter().map(|diff| {
                let path = mono(&diff.path).color(TEXT_SECONDARY);
                (path, diff.path.as_str(), diff.delta_allocated)
            });
            draw_changes(&mut columns[1], "growth_dirs", dirs);
        });
    }
    request
}

fn scan_selector(ui: &mut egui::Ui, id: &str, scans: &[ScanRecord], selected: &mut usize) {
    let label = |scan: &ScanRecord| {
        let date = local_time(scan.timestamp);
        format!("{date}   {}", format_bytes(scan.total_allocated))
    };
    egui::ComboBox::from_id_salt(id)
        .width(190.0)
        .selected_text(label(&scans[*selected]))
        .show_ui(ui, |ui| {
            for (index, scan) in scans.iter().enumerate().rev() {
                ui.selectable_value(selected, index, label(scan));
            }
        });
}

/// Lignes `(nom, précision au survol, évolution)`.
fn draw_changes<'a>(
    ui: &mut egui::Ui,
    id: &str,
    changes: impl Iterator<Item = (RichText, &'a str, i64)>,
) {
    let mut changes = changes.filter(|&(.., delta)| delta != 0).peekable();
    if changes.peek().is_none() {
        ui.label(RichText::new("Aucun changement").color(TEXT_MUTED));
        return;
    }
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (name, hint, delta) in changes.take(MAX_ROWS) {
                let (row, _) = table_row(ui, ROW_HEIGHT, &COLUMNS, false, Sense::hover());
                row.cell(ui, 0, Align::Min, |ui| {
                    truncated(ui, name).on_hover_text(hint);
                });
                row.cell(ui, 1, Align::Max, |ui| {
                    ui.label(mono(format_signed_bytes(delta)).color(growth_color(delta)));
                });
            }
        });
}

fn draw_chart(ui: &mut egui::Ui, series: &[OwnerSeries]) {
    let points = || series.iter().flat_map(|(_, points)| points);
    let (Some(start), Some(end)) = (
        points().map(|&(time, _)| time).min(),
        points().map(|&(time, _)| time).max(),
    ) else {
        return;
    };
    if start == end {
        return;
    }
    let highest = points().map(|&(_, bytes)| bytes).max().unwrap_or(0).max(1);

    let size = Vec2::new(ui.available_width(), CHART_HEIGHT);
    let (response, painter) = ui.allocate_painter(size, Sense::hover());
    let plot = Rect::from_min_max(
        response.rect.min + Vec2::new(72.0, 8.0),
        response.rect.max - Vec2::new(8.0, 10.0),
    );
    let position = |time: i64, bytes: u64| {
        let x = (time - start) as f64 / (end - start) as f64;
        let y = bytes as f64 / highest as f64;
        Pos2::new(
            egui::lerp(plot.x_range(), x as f32),
            egui::lerp(plot.max.y..=plot.min.y, y as f32),
        )
    };

    for bytes in [0, highest / 2, highest] {
        let y = position(start, bytes).y;
        painter.hline(plot.x_range(), y, Stroke::new(1.0, TRACK));
        painter.text(
            Pos2::new(plot.min.x - 10.0, y),
            egui::Align2::RIGHT_CENTER,
            format_bytes(bytes),
            egui::FontId::monospace(10.5),
            TEXT_MUTED,
        );
    }
    for (index, (_, points)) in series.iter().enumerate() {
        let line: Vec<Pos2> = points
            .iter()
            .map(|&(t, bytes)| position(t, bytes))
            .collect();
        painter.add(Shape::line(line, Stroke::new(1.8, series_color(index))));
    }

    // Scan le plus proche du pointeur : son trait vertical et ses valeurs.
    let hovered = response.hover_pos().and_then(|pointer| {
        let distance = |time: i64| (position(time, 0).x - pointer.x).abs();
        points()
            .map(|&(time, _)| time)
            .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
    });
    if let Some(time) = hovered {
        painter.vline(position(time, 0).x, plot.y_range(), Stroke::new(1.0, TRACK));
        let mut lines = vec![local_time(time)];
        for (index, (name, points)) in series.iter().enumerate() {
            if let Some(&(_, bytes)) = points.iter().find(|&&(t, _)| t == time) {
                painter.circle_filled(position(time, bytes), 3.0, series_color(index));
                lines.push(format!("{name} : {}", format_bytes(bytes)));
            }
        }
        response.on_hover_text_at_pointer(lines.join("\n"));
    }

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (index, (name, points)) in series.iter().enumerate() {
            let last = points.last().map_or(0, |&(_, bytes)| bytes);
            legend_item(ui, name, &format_bytes(last), series_color(index));
        }
    });
    ui.add_space(16.0);
}

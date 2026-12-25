//! Vue Programmes : espace attribué à chaque propriétaire et inspection de ses emplacements.

use std::collections::HashMap;

use egui::{Align, Color32, Label, Layout, RichText, Sense, Vec2};
use hdg_disk_core::{format_bytes, format_signed_bytes, home_dir};
use hdg_disk_sources::{
    AttributionReport, OwnerLayer, ProgramUsage, save_user_alias, user_alias_path,
};

use crate::icons::Icon;
use crate::theme::{
    ACCENT, ACCENT_COPPER, ACCENT_LILAC, ACCENT_SKY, OK_GREEN, TEXT_MUTED, TEXT_SECONDARY,
    WARN_YELLOW, growth_color,
};
use crate::widgets::{
    ColSpec, Stat, copy_button, empty_state, filter_chip, mono, page_header, search_input,
    secondary_button, section_title, segmented_bar, split_row, stats, status_dot, table_header,
    table_row, text_field, truncated, usage_bar,
};

#[derive(Default)]
pub struct ProgramsViewState {
    filter_text: String,
    selected_layer: Option<OwnerLayer>,
    /// Désigné par sa couche et son nom : son rang change à chaque scan.
    selected: Option<OwnerKey>,
    alias_key: String,
    alias_owner: String,
    alias_status: Option<String>,
    pub growth_by_owner: HashMap<OwnerKey, i64>,
}

type OwnerKey = (OwnerLayer, String);

const LAYERS: [(OwnerLayer, &str, Color32); 6] = [
    (OwnerLayer::Pacman, "Paquets", OK_GREEN),
    (OwnerLayer::KnownSource, "Sources", ACCENT),
    (OwnerLayer::ProjectMarker, "Projets", ACCENT_SKY),
    (OwnerLayer::Xdg, "Applications", ACCENT_COPPER),
    (OwnerLayer::Observed, "Observés", ACCENT_LILAC),
    (OwnerLayer::Orphan, "Orphelins", WARN_YELLOW),
];

const COLUMNS: [ColSpec; 4] = [
    ColSpec::Flex(110.0),
    ColSpec::Fixed(100.0),
    ColSpec::Fixed(84.0),
    ColSpec::Fixed(84.0),
];
const ROW_HEIGHT: f32 = 32.0;
const INSPECTOR_MIN_WIDTH: f32 = 280.0;
const INSPECTOR_MAX_WIDTH: f32 = 360.0;
const PANEL_GAP: f32 = 32.0;

fn layer_color(layer: OwnerLayer) -> Color32 {
    LAYERS
        .iter()
        .find(|(candidate, ..)| *candidate == layer)
        .map_or(TEXT_MUTED, |&(_, _, color)| color)
}

pub fn draw_programs_view(
    ui: &mut egui::Ui,
    report: Option<&AttributionReport>,
    state: &mut ProgramsViewState,
) {
    page_header(ui, "Programmes", |ui| {
        search_input(ui, &mut state.filter_text, "Filtrer");
    });
    let Some(report) = report else {
        empty_state(
            ui,
            Icon::Programs,
            "Aucune attribution",
            "Un scan rattache chaque fichier à son paquet, son projet ou son application.",
        );
        return;
    };

    let total = report.total_allocated_bytes;
    let attributed = total.saturating_sub(report.orphan_bytes);
    let share = attributed as f64 / total.max(1) as f64 * 100.0;
    stats(
        ui,
        &[
            Stat::new("Espace analysé", format_bytes(total)),
            Stat::new("Attribué", format!("{share:.0} %")),
            Stat::new("Programmes", report.programs.len().to_string()),
        ],
    );
    draw_layers(ui, report, state);

    let query = state.filter_text.trim().to_lowercase();
    let visible: Vec<&ProgramUsage> = report
        .programs
        .iter()
        .filter(|p| {
            state.selected_layer.is_none_or(|layer| p.layer == layer)
                && (query.is_empty() || p.name.to_lowercase().contains(&query))
        })
        .collect();
    let Some(&first) = visible.first() else {
        let (title, hint) = if report.programs.is_empty() {
            (
                "Aucun programme reconnu",
                "Rien dans ce dossier n'a pu être rattaché à un programme.",
            )
        } else {
            (
                "Aucun résultat",
                "Aucun programme ne correspond à ce filtre.",
            )
        };
        empty_state(ui, Icon::Search, title, hint);
        return;
    };
    // Le premier programme visible par défaut, pour que l'inspecteur ne soit jamais vide.
    let selected = visible
        .iter()
        .copied()
        .find(|p| is_selected(state, p))
        .unwrap_or(first);

    let height = ui.available_height();
    let inspector_width =
        (ui.available_width() * 0.32).clamp(INSPECTOR_MIN_WIDTH, INSPECTOR_MAX_WIDTH);
    let table_width = ui.available_width() - inspector_width - PANEL_GAP;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = PANEL_GAP;
        let layout = Layout::top_down(Align::Min);
        ui.allocate_ui_with_layout(Vec2::new(table_width, height), layout, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            draw_table(ui, &visible, selected, total, state);
        });
        ui.allocate_ui_with_layout(Vec2::new(inspector_width, height), layout, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.set_width(inspector_width);
            egui::ScrollArea::vertical()
                .id_salt("program_inspector")
                .show(ui, |ui| draw_inspector(ui, selected, total, state));
        });
    });
}

fn is_selected(state: &ProgramsViewState, program: &ProgramUsage) -> bool {
    state
        .selected
        .as_ref()
        .is_some_and(|(layer, name)| *layer == program.layer && *name == program.name)
}

/// Répartition par couche d'attribution ; la légende sert de filtre.
fn draw_layers(ui: &mut egui::Ui, report: &AttributionReport, state: &mut ProgramsViewState) {
    let shares: Vec<(OwnerLayer, &str, u64, Color32)> = LAYERS
        .iter()
        .filter_map(|&(layer, label, color)| {
            let bytes = if layer == OwnerLayer::Orphan {
                report.orphan_bytes
            } else {
                let owners = report.programs.iter().filter(|p| p.layer == layer);
                owners.map(|p| p.allocated_bytes).sum()
            };
            (bytes > 0).then_some((layer, label, bytes, color))
        })
        .collect();
    if let Some(selected) = state.selected_layer
        && !shares.iter().any(|&(layer, ..)| layer == selected)
    {
        state.selected_layer = None;
    }

    let segments: Vec<(&str, u64, Color32)> = shares
        .iter()
        .map(|&(_, label, bytes, color)| (label, bytes, color))
        .collect();
    segmented_bar(ui, &segments);
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let total = format_bytes(report.total_allocated_bytes);
        if filter_chip(ui, state.selected_layer.is_none(), "Tous", &total, None).clicked() {
            state.selected_layer = None;
        }
        for (layer, label, bytes, color) in shares {
            let size = format_bytes(bytes);
            // Les orphelins n'ont par définition aucun programme à lister.
            let is_filter = layer != OwnerLayer::Orphan;
            let selected = state.selected_layer == Some(layer);
            let chip = ui.add_enabled_ui(is_filter, |ui| {
                filter_chip(ui, selected, label, &size, Some(color))
            });
            if chip.inner.clicked() {
                state.selected_layer = (!selected).then_some(layer);
            }
        }
    });
    ui.add_space(8.0);
}

fn draw_table(
    ui: &mut egui::Ui,
    programs: &[&ProgramUsage],
    selected: &ProgramUsage,
    total: u64,
    state: &mut ProgramsViewState,
) {
    table_header(
        ui,
        &COLUMNS,
        &[
            ("Programme", Align::Min),
            ("Part", Align::Min),
            ("Évolution", Align::Max),
            ("Taille", Align::Max),
        ],
    );
    let largest = programs.first().map_or(1, |p| p.allocated_bytes).max(1) as f32;
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::vertical()
        .id_salt("programs")
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, programs.len(), |ui, range| {
            for &program in &programs[range] {
                let is_selected = std::ptr::eq(program, selected);
                let (row, response) =
                    table_row(ui, ROW_HEIGHT, &COLUMNS, is_selected, Sense::click());
                row.cell(ui, 0, Align::Min, |ui| {
                    status_dot(ui, layer_color(program.layer));
                    truncated(ui, RichText::new(&program.name));
                });
                row.cell(ui, 1, Align::Min, |ui| {
                    usage_bar(ui, program.allocated_bytes as f32 / largest, 52.0, ACCENT);
                    let share = program.allocated_bytes as f64 / total.max(1) as f64 * 100.0;
                    ui.label(mono(format!("{share:.1} %")).size(11.0).color(TEXT_MUTED));
                });
                row.cell(ui, 2, Align::Max, |ui| {
                    if let Some(delta) = growth(state, program) {
                        let text = mono(format_signed_bytes(delta)).size(11.0);
                        ui.label(text.color(growth_color(delta)));
                    }
                });
                row.cell(ui, 3, Align::Max, |ui| {
                    ui.label(mono(format_bytes(program.allocated_bytes)));
                });
                if response.clicked() {
                    state.selected = Some((program.layer, program.name.clone()));
                    state.alias_key.clear();
                    state.alias_owner.clear();
                    state.alias_status = None;
                }
            }
        });
}

/// Évolution depuis le scan précédent, si elle n'est pas nulle.
fn growth(state: &ProgramsViewState, program: &ProgramUsage) -> Option<i64> {
    let key = (program.layer, program.name.clone());
    state
        .growth_by_owner
        .get(&key)
        .copied()
        .filter(|&delta| delta != 0)
}

fn draw_inspector(
    ui: &mut egui::Ui,
    program: &ProgramUsage,
    total: u64,
    state: &mut ProgramsViewState,
) {
    ui.label(RichText::new(&program.name).size(17.0).strong());
    ui.horizontal(|ui| {
        status_dot(ui, layer_color(program.layer));
        ui.label(
            RichText::new(format!(
                "{}, confiance {}",
                program.layer.label_fr(),
                program.confidence.label_fr().to_lowercase()
            ))
            .small()
            .color(TEXT_SECONDARY),
        );
    });
    ui.add_space(12.0);

    let share = program.allocated_bytes as f64 / total.max(1) as f64 * 100.0;
    let mut rows = vec![
        (
            "Alloué",
            format!("{} ({share:.1} %)", format_bytes(program.allocated_bytes)),
            TEXT_SECONDARY,
        ),
        (
            "Apparent",
            format_bytes(program.apparent_bytes),
            TEXT_SECONDARY,
        ),
        (
            "Fichiers et dossiers",
            program.entry_count.to_string(),
            TEXT_SECONDARY,
        ),
    ];
    if let Some(delta) = growth(state, program) {
        rows.push((
            "Depuis le scan précédent",
            format_signed_bytes(delta),
            growth_color(delta),
        ));
    }
    for (label, value, color) in rows {
        split_row(
            ui,
            20.0,
            |ui| _ = ui.label(RichText::new(label).color(TEXT_MUTED)),
            |ui| _ = ui.label(mono(value).color(color)),
        );
    }

    if !program.top_paths.is_empty() {
        ui.add_space(14.0);
        section_title(ui, "Principaux emplacements");
    }
    for (path, size) in &program.top_paths {
        split_row(
            ui,
            24.0,
            |ui| {
                truncated(ui, mono(path_end(path)).color(TEXT_SECONDARY)).on_hover_text(path);
            },
            |ui| {
                copy_button(ui, path);
                ui.label(mono(format_bytes(*size)).color(TEXT_SECONDARY));
            },
        );
    }

    if program.layer == OwnerLayer::Xdg {
        ui.add_space(14.0);
        draw_alias_editor(ui, state);
    }
}

/// Les deux derniers éléments d'un chemin : son début est souvent commun à toute la liste.
fn path_end(path: &str) -> &str {
    let mut separators = path.rmatch_indices('/').map(|(index, _)| index);
    match separators.nth(1) {
        Some(index) if index > 0 => &path[index + 1..],
        _ => path,
    }
}

/// Associe un dossier d'application à un autre programme.
fn draw_alias_editor(ui: &mut egui::Ui, state: &mut ProgramsViewState) {
    section_title(ui, "Corriger l'attribution");
    let width = ui.available_width();
    text_field(
        ui,
        &mut state.alias_key,
        "Dossier, par exemple .mozilla",
        width,
    );
    text_field(ui, &mut state.alias_owner, "Programme", width);
    let (key, owner) = (state.alias_key.trim(), state.alias_owner.trim());
    let is_complete = !key.is_empty() && !owner.is_empty();
    let save = ui.add_enabled_ui(is_complete, |ui| secondary_button(ui, "Enregistrer"));
    if save.inner.clicked() {
        let path = user_alias_path(&home_dir());
        state.alias_status = Some(match save_user_alias(&path, key, owner) {
            Ok(()) => "Enregistré : pris en compte au prochain scan.".into(),
            Err(err) => format!("Erreur : {err:#}"),
        });
    }
    if let Some(message) = &state.alias_status {
        ui.add(Label::new(RichText::new(message).small().color(TEXT_MUTED)).wrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(path_end("/home/a/projet/target"), "projet/target");
        assert_eq!(path_end("/home/a"), "/home/a");
        assert_eq!(path_end("/usr"), "/usr");
        assert_eq!(path_end("relatif"), "relatif");
    }
}

//! Vue En direct : débits par application et par processus, écritures observées, fichiers fantômes.

use std::time::{Duration, Instant};

use egui::{Align, Color32, Label, RichText, Sense, UiBuilder, Vec2};
use hdg_disk_core::{OpenDeletedReport, format_bytes, format_rate, scan_open_deleted};
use hdg_disk_helper::{FanotifyEventDto, HelperClient};
use hdg_disk_sources::{LiveIoMonitor, LiveIoSnapshot};

use crate::background::Background;
use crate::theme::{OK_GREEN, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARN_YELLOW};
use crate::widgets::{
    ColSpec, Stat, copy_button, mono, page_header, quiet_button, secondary_button, section_title,
    stats, status_dot, table_header, table_row, truncated,
};

pub const REFRESH_INTERVAL: Duration = Duration::from_millis(1500);
const MAX_EVENTS: usize = 100;
const MAX_ROWS: usize = 25;
const ROW_HEIGHT: f32 = 26.0;
const PANEL_GAP: Vec2 = Vec2::new(32.0, 18.0);
const ENABLE_FANOTIFY: &str = "sudo sed -i 's/^HDG_DISK_FANOTIFY=.*/HDG_DISK_FANOTIFY=1/' \
     /etc/hdg-disk/helper.conf && sudo systemctl enable hdg-disk-helper && \
     sudo systemctl restart hdg-disk-helper";

struct Sample {
    /// Rendu avec le relevé : les débits se calculent par différence avec le précédent.
    monitor: LiveIoMonitor,
    snapshot: LiveIoSnapshot,
    open_deleted: OpenDeletedReport,
}

/// État de la surveillance fanotify, fournie par le helper.
struct Fanotify {
    enabled: bool,
    overflow_count: u64,
    events: Result<Vec<FanotifyEventDto>, String>,
}

impl Default for Fanotify {
    fn default() -> Self {
        Self {
            enabled: false,
            overflow_count: 0,
            events: Ok(Vec::new()),
        }
    }
}

#[derive(Default)]
pub struct LiveViewState {
    monitor: Option<LiveIoMonitor>,
    snapshot: LiveIoSnapshot,
    open_deleted: OpenDeletedReport,
    sampling: Background<Sample>,
    last_refresh: Option<Instant>,

    fanotify: Background<Fanotify>,
    fanotify_enabled: bool,
    overflow_count: u64,
    fanotify_error: Option<String>,
    /// Vrai si l'utilisateur a demandé le flux, qui passe par une autorisation Polkit.
    show_events: bool,
    events: Vec<FanotifyEventDto>,
    last_seq: u64,
}

impl LiveViewState {
    /// Relève les résultats reçus et lance le relevé suivant quand il est dû.
    fn refresh(&mut self, ctx: &egui::Context) {
        if let Some(Ok(sample)) = self.sampling.poll() {
            self.monitor = Some(sample.monitor);
            self.snapshot = sample.snapshot;
            self.open_deleted = sample.open_deleted;
        }
        if let Some(Ok(status)) = self.fanotify.poll() {
            self.receive_fanotify(status);
        }

        let is_due = self
            .last_refresh
            .is_none_or(|last| last.elapsed() >= REFRESH_INTERVAL);
        if !is_due {
            return;
        }
        self.last_refresh = Some(Instant::now());
        if !self.sampling.is_running() {
            let mut monitor = self.monitor.take().unwrap_or_default();
            self.sampling.start(ctx, move || Sample {
                snapshot: monitor.sample(),
                open_deleted: scan_open_deleted(),
                monitor,
            });
        }
        // Séparé du relevé : la demande d'autorisation peut attendre l'utilisateur.
        if !self.fanotify.is_running() {
            let since = self.show_events.then_some(self.last_seq);
            self.fanotify.start(ctx, move || read_fanotify(since));
        }
    }

    fn receive_fanotify(&mut self, status: Fanotify) {
        self.fanotify_enabled = status.enabled;
        self.overflow_count = status.overflow_count;
        match status.events {
            Ok(events) => {
                self.last_seq = events.iter().map(|e| e.seq).fold(self.last_seq, u64::max);
                self.events.extend(events);
                let excess = self.events.len().saturating_sub(MAX_EVENTS);
                self.events.drain(..excess);
            }
            Err(err) => {
                // Sans quoi un refus rouvrirait la demande d'autorisation à chaque relevé.
                self.show_events = false;
                self.fanotify_error = Some(err);
            }
        }
    }
}

/// Interroge le helper ; les événements ne sont lus que si `since` est donné.
fn read_fanotify(since: Option<u64>) -> Fanotify {
    let Ok(client) = HelperClient::connect(false) else {
        return Fanotify::default();
    };
    let (enabled, overflow_count) = client.fanotify_status().unwrap_or_default();
    let events = match since {
        Some(since) if enabled => client
            .recent_fanotify_events(since)
            .map_err(|err| format!("{err:#}")),
        _ => Ok(Vec::new()),
    };
    Fanotify {
        enabled,
        overflow_count,
        events,
    }
}

pub fn draw_live_view(ui: &mut egui::Ui, state: &mut LiveViewState) {
    state.refresh(ui.ctx());
    page_header(ui, "En direct", |_| {});

    let LiveIoSnapshot { cgroups, procs, .. } = &state.snapshot;
    let ghosts = state.open_deleted.total_allocated_bytes;
    let writing = procs.iter().filter(|p| p.write_bytes_per_sec > 0).count();
    stats(
        ui,
        &[
            Stat::new(
                "Écriture",
                format_rate(cgroups.iter().map(|c| c.write_bytes_per_sec).sum()),
            ),
            Stat::new(
                "Lecture",
                format_rate(cgroups.iter().map(|c| c.read_bytes_per_sec).sum()),
            ),
            Stat::new("Processus en écriture", writing.to_string()),
            Stat::new("Fichiers fantômes", format_bytes(ghosts)).color(if ghosts > 0 {
                WARN_YELLOW
            } else {
                TEXT_PRIMARY
            }),
        ],
    );

    // Quatre sections de même taille.
    let area = ui.available_rect_before_wrap();
    let size = (area.size() - PANEL_GAP) / 2.0;
    let mut section = |column: f32, row: f32, title: &str, add: &mut dyn FnMut(&mut egui::Ui)| {
        let offset = Vec2::new(column, row) * (size + PANEL_GAP);
        let rect = egui::Rect::from_min_size(area.min + offset, size);
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            section_title(ui, title);
            add(ui);
        });
    };
    section(0.0, 0.0, "Applications", &mut |ui| draw_cgroups(ui, state));
    section(1.0, 0.0, "Processus", &mut |ui| draw_procs(ui, state));
    let mut toggled = false;
    section(0.0, 1.0, "Fichiers écrits", &mut |ui| {
        toggled = draw_events(ui, state);
    });
    section(1.0, 1.0, "Fichiers supprimés encore ouverts", &mut |ui| {
        draw_open_deleted(ui, &state.open_deleted);
    });
    if toggled {
        state.show_events = !state.show_events;
        state.fanotify_error = None;
        state.last_refresh = None;
    }
}

fn scroll(ui: &mut egui::Ui, id: &str, add_rows: impl FnOnce(&mut egui::Ui)) {
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, add_rows);
}

fn muted(ui: &mut egui::Ui, text: &str) {
    ui.add(Label::new(RichText::new(text).color(TEXT_MUTED)).wrap());
}

fn rate_color(bytes_per_sec: u64) -> Color32 {
    if bytes_per_sec > 0 {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    }
}

fn draw_rate(ui: &mut egui::Ui, bytes_per_sec: u64) {
    ui.label(mono(format_rate(bytes_per_sec)).color(rate_color(bytes_per_sec)));
}

fn draw_cgroups(ui: &mut egui::Ui, state: &LiveViewState) {
    const COLUMNS: [ColSpec; 3] = [
        ColSpec::Flex(100.0),
        ColSpec::Fixed(88.0),
        ColSpec::Fixed(88.0),
    ];
    let cgroups = &state.snapshot.cgroups;
    if cgroups.is_empty() {
        muted(ui, "Aucune mesure disponible.");
        return;
    }
    let titles = [
        ("Nom", Align::Min),
        ("Écriture", Align::Max),
        ("Lecture", Align::Max),
    ];
    table_header(ui, &COLUMNS, &titles);
    scroll(ui, "live_cgroups", |ui| {
        for cgroup in cgroups.iter().take(MAX_ROWS) {
            let (row, _) = table_row(ui, ROW_HEIGHT, &COLUMNS, false, Sense::hover());
            row.cell(ui, 0, Align::Min, |ui| {
                truncated(ui, RichText::new(&cgroup.name)).on_hover_text(&cgroup.raw_cgroup);
            });
            row.cell(ui, 1, Align::Max, |ui| {
                draw_rate(ui, cgroup.write_bytes_per_sec);
            });
            row.cell(ui, 2, Align::Max, |ui| {
                draw_rate(ui, cgroup.read_bytes_per_sec);
            });
        }
    });
}

fn draw_procs(ui: &mut egui::Ui, state: &LiveViewState) {
    const COLUMNS: [ColSpec; 4] = [
        ColSpec::Flex(80.0),
        ColSpec::Fixed(54.0),
        ColSpec::Fixed(88.0),
        ColSpec::Fixed(74.0),
    ];
    let procs = &state.snapshot.procs;
    if procs.is_empty() {
        muted(ui, "Aucune écriture détectée.");
        return;
    }
    let titles = [
        ("Nom", Align::Min),
        ("PID", Align::Max),
        ("Écriture", Align::Max),
        ("Cumul", Align::Max),
    ];
    table_header(ui, &COLUMNS, &titles);
    scroll(ui, "live_procs", |ui| {
        for process in procs.iter().take(MAX_ROWS) {
            let (row, _) = table_row(ui, ROW_HEIGHT, &COLUMNS, false, Sense::hover());
            row.cell(ui, 0, Align::Min, |ui| {
                truncated(ui, RichText::new(&process.comm));
            });
            row.cell(ui, 1, Align::Max, |ui| {
                ui.label(mono(process.pid.to_string()).color(TEXT_MUTED));
            });
            row.cell(ui, 2, Align::Max, |ui| {
                draw_rate(ui, process.write_bytes_per_sec);
            });
            row.cell(ui, 3, Align::Max, |ui| {
                ui.label(mono(format_bytes(process.write_bytes_total)).color(TEXT_SECONDARY));
            });
        }
    });
}

/// Flux fanotify. Renvoie vrai si l'utilisateur vient de l'activer ou de le couper.
fn draw_events(ui: &mut egui::Ui, state: &LiveViewState) -> bool {
    const COLUMNS: [ColSpec; 2] = [ColSpec::Fixed(150.0), ColSpec::Flex(150.0)];
    if !state.fanotify_enabled {
        muted(
            ui,
            "Avec fanotify, chaque fichier écrit s'affiche ici avec le programme qui l'écrit. \
             La surveillance est inactive. Pour l'activer :",
        );
        ui.horizontal(|ui| {
            copy_button(ui, ENABLE_FANOTIFY);
            truncated(ui, mono(ENABLE_FANOTIFY).color(TEXT_SECONDARY))
                .on_hover_text(ENABLE_FANOTIFY);
        });
        return false;
    }
    if !state.show_events {
        if let Some(err) = &state.fanotify_error {
            ui.add(Label::new(RichText::new(err).color(WARN_YELLOW)).wrap());
        }
        return secondary_button(ui, "Afficher le flux").clicked();
    }

    let mut toggled = false;
    ui.horizontal(|ui| {
        status_dot(ui, OK_GREEN);
        let mut text = format!("{} événements", state.events.len());
        if state.overflow_count > 0 {
            text = format!("{text}, {} pertes de suivi", state.overflow_count);
        }
        ui.label(RichText::new(text).small().color(TEXT_MUTED));
        toggled = quiet_button(ui, "Arrêter").clicked();
    });
    scroll(ui, "live_events", |ui| {
        for event in state.events.iter().rev().take(MAX_ROWS) {
            let (row, _) = table_row(ui, ROW_HEIGHT, &COLUMNS, false, Sense::hover());
            row.cell(ui, 0, Align::Min, |ui| {
                truncated(ui, RichText::new(&event.comm)).on_hover_text(format!(
                    "{} (PID {}), {}",
                    event.owner, event.pid, event.kind
                ));
            });
            row.cell(ui, 1, Align::Min, |ui| {
                truncated(ui, mono(&event.path).color(TEXT_SECONDARY)).on_hover_text(&event.path);
            });
        }
    });
    toggled
}

fn draw_open_deleted(ui: &mut egui::Ui, report: &OpenDeletedReport) {
    const COLUMNS: [ColSpec; 4] = [
        ColSpec::Fixed(96.0),
        ColSpec::Fixed(54.0),
        ColSpec::Flex(80.0),
        ColSpec::Fixed(74.0),
    ];
    if report.files.is_empty() {
        muted(
            ui,
            "Aucun processus ne retient l'espace d'un fichier supprimé.",
        );
        return;
    }
    let titles = [
        ("Processus", Align::Min),
        ("PID", Align::Max),
        ("Fichier", Align::Min),
        ("Taille", Align::Max),
    ];
    table_header(ui, &COLUMNS, &titles);
    scroll(ui, "live_open_deleted", |ui| {
        for file in report.files.iter().take(MAX_ROWS) {
            let (row, response) = table_row(ui, ROW_HEIGHT, &COLUMNS, false, Sense::hover());
            row.cell(ui, 0, Align::Min, |ui| {
                truncated(ui, RichText::new(&file.comm));
            });
            row.cell(ui, 1, Align::Max, |ui| {
                ui.label(mono(file.pid.to_string()).color(TEXT_MUTED));
            });
            row.cell(ui, 2, Align::Min, |ui| {
                truncated(ui, mono(&file.path).color(TEXT_SECONDARY));
            });
            row.cell(ui, 3, Align::Max, |ui| {
                ui.label(mono(format_bytes(file.allocated_bytes)).color(WARN_YELLOW));
            });
            response.on_hover_text(format!(
                "{}\nRedémarrer ce processus libère l'espace.",
                file.path
            ));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64) -> FanotifyEventDto {
        FanotifyEventDto {
            seq,
            timestamp: 0,
            uid: 0,
            pid: 1,
            comm: String::new(),
            owner: String::new(),
            path: String::new(),
            kind: String::new(),
        }
    }

    #[test]
    fn events_are_bounded_and_a_refusal_stops_the_stream() {
        let mut state = LiveViewState {
            show_events: true,
            ..Default::default()
        };
        state.receive_fanotify(Fanotify {
            enabled: true,
            events: Ok((1..=150).map(event).collect()),
            ..Default::default()
        });
        assert_eq!(state.events.len(), MAX_EVENTS);
        assert_eq!(state.last_seq, 150);
        assert!(state.show_events);

        state.receive_fanotify(Fanotify {
            enabled: true,
            events: Err("refus".into()),
            ..Default::default()
        });
        assert!(!state.show_events);
        assert_eq!(state.fanotify_error.as_deref(), Some("refus"));
    }
}

//! État de l'application et cadre de l'interface.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use egui::{Align, CursorIcon, Frame, Label, Layout, Margin, RichText, Sense, Vec2};
use hdg_disk_core::{NodeId, ScanOptions, ScanProgress, ScanTree, format_bytes, home_dir, scan};
use hdg_disk_helper::{HelperClient, load_observed_creators};
use hdg_disk_index::{
    HistoryStore, IndexPaths, load_attribution_cache, load_pacman_db_smart, load_snapshot,
};
use hdg_disk_sources::{
    ActionLog, ActionLogEntry, AttributionReport, CleanupActionId, CleanupRequest, PacmanDb,
    SourceFinding, analyze_tree, list_catalog,
};

use crate::background::{Background, Interrupted};
use crate::cleanup_modal::{CleanupModal, Completed, ModalEvent};
use crate::icons::{Icon, draw_logo};
use crate::theme::{
    BG_CANVAS, BG_SIDEBAR, DANGER_RED, OK_GREEN, TEXT_MUTED, TEXT_SECONDARY, WARN_YELLOW,
    apply_theme,
};
use crate::views::growth::{GrowthViewState, draw_growth_view};
use crate::views::live::{LiveViewState, REFRESH_INTERVAL, draw_live_view};
use crate::views::programs::{ProgramsViewState, draw_programs_view};
use crate::views::sources::{SourcesViewState, draw_sources_view};
use crate::views::tree::{TreeViewState, draw_tree_view};
use crate::views::volumes::{VolumesViewState, draw_volumes_view};
use crate::widgets::{
    banner, copy_button, empty_state, icon_button, local_time, mono, primary_icon_button,
    quiet_button, secondary_icon_button, sidebar_nav_item, split_row, status_dot, text_field,
    truncated,
};

const SCAN_PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
const LOG_LENGTH: usize = 30;
/// Courbes de la vue Croissance.
const CHARTED_OWNERS: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Sources,
    Programs,
    Tree,
    Growth,
    Live,
    Volumes,
}

struct ScanCompleted {
    tree: ScanTree,
    findings: Vec<SourceFinding>,
    report: AttributionReport,
    pacman_db: Arc<PacmanDb>,
    /// Le résultat est affiché même s'il n'a pas pu être enregistré.
    save_error: Option<String>,
}

pub struct DiskApp {
    root_input: String,
    active_tab: ActiveTab,
    tree: Option<ScanTree>,
    findings: Vec<SourceFinding>,
    attribution: Option<AttributionReport>,
    pacman_db: Arc<PacmanDb>,
    last_error: Option<String>,
    last_cleanup_notice: Option<(String, Option<u64>)>,
    scan: Background<Result<ScanCompleted, String>>,
    scan_progress: Arc<ScanProgress>,
    /// Un autre dossier a été demandé pendant un scan : il est lancé à la fin de celui-ci.
    scan_queued: bool,
    index_paths: IndexPaths,
    helper_available: bool,
    helper_probe: Background<bool>,
    show_action_log: bool,
    /// Dernières actions, précédées de leur titre.
    recent_logs: Vec<(String, ActionLogEntry)>,
    cleanup_modal: Option<CleanupModal>,
    sources_state: SourcesViewState,
    programs_state: ProgramsViewState,
    tree_state: TreeViewState,
    growth_state: GrowthViewState,
    live_state: LiveViewState,
    volumes_state: VolumesViewState,
}

impl DiskApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_path: Option<PathBuf>) -> Self {
        apply_theme(&cc.egui_ctx);
        let root = initial_path.unwrap_or_else(home_dir);
        let mut app = Self {
            root_input: root.to_string_lossy().into_owned(),
            active_tab: ActiveTab::Sources,
            tree: None,
            findings: Vec::new(),
            attribution: None,
            pacman_db: Arc::default(),
            last_error: None,
            last_cleanup_notice: None,
            scan: Background::default(),
            scan_progress: Arc::default(),
            scan_queued: false,
            index_paths: IndexPaths::default_user(),
            helper_available: false,
            helper_probe: Background::default(),
            show_action_log: false,
            recent_logs: read_action_log(),
            cleanup_modal: None,
            sources_state: SourcesViewState::default(),
            programs_state: ProgramsViewState::default(),
            tree_state: TreeViewState::default(),
            growth_state: GrowthViewState::default(),
            live_state: LiveViewState::default(),
            volumes_state: VolumesViewState::default(),
        };
        app.load_cached(&root);
        app.probe_helper(&cc.egui_ctx);
        app.start_scan(&cc.egui_ctx);
        app
    }

    /// Affiche le dernier scan enregistré de `root` en attendant le nouveau.
    fn load_cached(&mut self, root: &Path) {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        self.tree = load_snapshot(&self.index_paths.snapshot_path_for(&root)).ok();
        let attribution = self.index_paths.attribution_path_for(&root);
        self.attribution = load_attribution_cache(&attribution).ok();
        self.load_growth(&root);
    }

    /// Relit l'historique de `root` et compare ses deux derniers scans.
    fn load_growth(&mut self, root: &Path) {
        self.growth_state = GrowthViewState::default();
        self.programs_state.growth_by_owner.clear();
        let loaded = HistoryStore::open(&self.index_paths.history_db_path).and_then(|history| {
            let growth = &mut self.growth_state;
            growth.scans = history.list_scans(Some(root))?;
            growth.timeseries = history.top_owners_timeseries(Some(root), CHARTED_OWNERS)?;
            let [.., old, new] = growth.scans.as_slice() else {
                return Ok(());
            };
            growth.summary = Some(history.growth_between(old.scan_id, new.scan_id)?);
            growth.selected_new_idx = growth.scans.len() - 1;
            growth.selected_old_idx = growth.scans.len() - 2;
            Ok(())
        });
        if let Err(err) = loaded {
            tracing::warn!("historique illisible : {err:#}");
        }
        if let Some(summary) = &self.growth_state.summary {
            self.programs_state.growth_by_owner = summary
                .owner_diffs
                .iter()
                .map(|diff| ((diff.layer, diff.owner.clone()), diff.delta_allocated))
                .collect();
        }
    }

    fn compare_scans(&mut self, old_id: u64, new_id: u64) {
        let summary = HistoryStore::open(&self.index_paths.history_db_path)
            .and_then(|history| history.growth_between(old_id, new_id));
        match summary {
            Ok(summary) => self.growth_state.summary = Some(summary),
            Err(err) => {
                self.growth_state.summary = None;
                self.last_error = Some(format!("{err:#}"));
            }
        }
    }

    /// Analyse le dossier saisi, après le scan en cours s'il y en a un, qui est alors annulé.
    fn start_scan(&mut self, ctx: &egui::Context) {
        if self.scan.is_running() {
            self.scan_progress.cancel();
            self.scan_queued = true;
            return;
        }
        let options = ScanOptions::new(PathBuf::from(self.root_input.trim()));
        let index_paths = self.index_paths.clone();
        let progress = Arc::new(ScanProgress::default());
        self.scan_progress = Arc::clone(&progress);
        self.scan
            .start(ctx, move || run_scan(&options, &progress, &index_paths));
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        if let Some(available) = self.helper_probe.poll() {
            self.helper_available = available.unwrap_or(false);
        }
        self.volumes_state.poll();

        match self.scan.poll() {
            None if self.scan.is_running() => {
                ctx.request_repaint_after(SCAN_PROGRESS_INTERVAL);
                return;
            }
            None => return,
            Some(Ok(Ok(done))) => self.show_scan(done),
            // Les résultats précédents restent affichés.
            Some(Ok(Err(_))) if self.scan_progress.is_cancelled() => {}
            Some(Ok(Err(err))) => self.last_error = Some(err),
            Some(Err(Interrupted)) => {
                self.last_error = Some("le scan s'est arrêté de façon inattendue".into());
            }
        }
        if std::mem::take(&mut self.scan_queued) {
            self.start_scan(ctx);
        }
    }

    fn show_scan(&mut self, done: ScanCompleted) {
        self.tree_state.replace_tree(self.tree.as_ref(), &done.tree);
        self.load_growth(&done.tree.root_path);
        self.tree = Some(done.tree);
        self.findings = done.findings;
        self.attribution = Some(done.report);
        self.pacman_db = done.pacman_db;
        self.last_error = done.save_error;
    }

    fn probe_helper(&mut self, ctx: &egui::Context) {
        if !self.helper_probe.is_running() {
            self.helper_probe
                .start(ctx, HelperClient::is_system_available);
        }
    }

    /// Répercute des nettoyages réussis sur les vues, sans attendre un nouveau scan.
    fn apply_completed_cleanups(&mut self, ctx: &egui::Context, completed: &[Completed]) {
        let Some((_, last)) = completed.last() else {
            return;
        };
        for (req, res) in completed {
            match &req.path {
                Some(path) if removes_target(&req.action_id) => self.forget_path(path),
                // Compactage : l'original reste en place et le gain n'est connu qu'au prochain scan.
                Some(_) => {}
                None => {
                    self.reduce_findings(&req.action_id, res.bytes_freed.unwrap_or_default());
                }
            }
        }

        let mut message = match completed.len() {
            1 => last.message.clone(),
            count => format!("{count} éléments traités"),
        };
        if let Some(warning) = completed.iter().find_map(|(_, r)| r.audit_warning.as_ref()) {
            message = format!("{message}\n{warning}");
        }
        let bytes_freed = completed.iter().map(|(_, r)| r.bytes_freed).sum();
        self.last_cleanup_notice = Some((message, bytes_freed));
        self.probe_helper(ctx);
    }

    fn forget_path(&mut self, target: &Path) {
        self.tree_state.marks.remove_tree(target);
        for finding in &mut self.findings {
            let (mut allocated, mut apparent) = (0, 0);
            finding.items.retain(|item| {
                let removed = item.path.as_deref() == Some(target);
                if removed {
                    allocated += item.allocated_bytes;
                    apparent += item.apparent_bytes;
                }
                !removed
            });
            finding.paths.retain(|path| path != target);
            finding.allocated_bytes = finding.allocated_bytes.saturating_sub(allocated);
            finding.apparent_bytes = finding.apparent_bytes.saturating_sub(apparent);
        }
        self.findings
            .retain(|f| f.allocated_bytes > 0 || !f.items.is_empty());
    }

    fn reduce_findings(&mut self, action_id: &str, bytes_freed: u64) {
        for finding in &mut self.findings {
            if finding.action_id.as_deref() == Some(action_id) {
                finding.allocated_bytes = finding.allocated_bytes.saturating_sub(bytes_freed);
                finding.apparent_bytes = finding.apparent_bytes.saturating_sub(bytes_freed);
            }
        }
    }

    fn open_cleanup_modal(&mut self, ctx: &egui::Context, requests: Vec<CleanupRequest>) {
        if requests.is_empty() {
            return;
        }
        self.cleanup_modal = Some(CleanupModal::new(
            ctx,
            requests,
            Arc::clone(&self.pacman_db),
            self.index_paths.clone(),
        ));
    }

    fn draw_cleanup_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = &mut self.cleanup_modal else {
            return;
        };
        let event = modal.show(ctx);
        if !modal.is_open() {
            self.cleanup_modal = None;
        }
        if let ModalEvent::Executed(completed) = event {
            self.recent_logs = read_action_log();
            self.apply_completed_cleanups(ctx, &completed);
        }
    }

    fn draw_sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("sidebar")
            .exact_size(212.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .inner_margin(Margin::symmetric(10, 16)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    let (logo, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                    draw_logo(ui.painter(), logo);
                    ui.label(RichText::new("hdg-disk").size(16.0).strong());
                });
                ui.add_space(18.0);
                ui.spacing_mut().item_spacing.y = 2.0;

                let sources = (!self.findings.is_empty()).then_some(self.findings.len());
                let programs = self.attribution.as_ref().map(|a| a.programs.len());
                for (tab, icon, label, count) in [
                    (ActiveTab::Sources, Icon::Sources, "Sources", sources),
                    (ActiveTab::Programs, Icon::Programs, "Programmes", programs),
                    (ActiveTab::Tree, Icon::Tree, "Arborescence", None),
                    (ActiveTab::Growth, Icon::Growth, "Croissance", None),
                    (ActiveTab::Live, Icon::Live, "En direct", None),
                    (
                        ActiveTab::Volumes,
                        Icon::Drive,
                        "Volumes",
                        self.volumes_state.drive_count(),
                    ),
                ] {
                    let count = count.map(|count| count.to_string());
                    let is_active = self.active_tab == tab;
                    if sidebar_nav_item(ui, icon, label, is_active, count.as_deref()).clicked() {
                        self.active_tab = tab;
                    }
                }

                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    self.draw_sidebar_footer(ui);
                });
            });
    }

    /// Dessiné de bas en haut.
    fn draw_sidebar_footer(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let (color, status) = if self.helper_available {
                (OK_GREEN, "Helper actif")
            } else {
                (TEXT_MUTED, "Helper inactif")
            };
            status_dot(ui, color);
            let text = RichText::new(status).small().color(TEXT_MUTED);
            let clicked = ui
                .add(Label::new(text).selectable(false).sense(Sense::click()))
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Service des nettoyages administrateur. Cliquer pour revérifier.")
                .clicked();
            if clicked {
                self.probe_helper(ui.ctx());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(10.0);
                let version = env!("CARGO_PKG_VERSION");
                ui.label(RichText::new(version).small().color(TEXT_MUTED));
            });
        });
        if sidebar_nav_item(ui, Icon::Log, "Journal", self.show_action_log, None).clicked() {
            self.show_action_log = !self.show_action_log;
            self.recent_logs = read_action_log();
        }
    }

    fn draw_action_log(&mut self, ui: &mut egui::Ui) {
        if !self.show_action_log {
            return;
        }
        egui::Panel::right("action_log")
            .exact_size(340.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(BG_SIDEBAR).inner_margin(Margin::same(18)))
            .show(ui, |ui| {
                let title = RichText::new("Journal").size(16.0).strong();
                split_row(
                    ui,
                    24.0,
                    |ui| _ = ui.label(title),
                    |ui| {
                        if icon_button(ui, Icon::Close, "Fermer").clicked() {
                            self.show_action_log = false;
                        }
                    },
                );
                ui.add_space(10.0);
                if self.recent_logs.is_empty() {
                    ui.label(RichText::new("Aucune action enregistrée.").color(TEXT_MUTED));
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (title, entry) in &self.recent_logs {
                            draw_log_entry(ui, title, entry);
                            ui.add_space(12.0);
                        }
                    });
            });
    }

    fn draw_target_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("target")
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::symmetric(24, 14)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let field = text_field(ui, &mut self.root_input, "Dossier à analyser", 320.0);
                    let mut requested =
                        field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    for (label, path) in [("Personnel", home_dir()), ("Système", "/".into())] {
                        if quiet_button(ui, label).clicked() {
                            self.root_input = path.to_string_lossy().into_owned();
                            requested = true;
                        }
                    }
                    if self.scan.is_running() {
                        if secondary_icon_button(ui, Icon::Stop, "Arrêter").clicked() {
                            self.scan_queued = false;
                            self.scan_progress.cancel();
                        }
                    } else if primary_icon_button(ui, Icon::Scan, "Scanner").clicked() {
                        requested = true;
                    }
                    if requested {
                        self.start_scan(ui.ctx());
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.draw_scan_status(ui);
                    });
                });
            });
    }

    fn draw_scan_status(&self, ui: &mut egui::Ui) {
        let text = if self.scan.is_running() {
            ui.add(egui::Spinner::new().size(14.0));
            let files = self.scan_progress.files_scanned.load(Ordering::Relaxed);
            let bytes = self.scan_progress.allocated_bytes.load(Ordering::Relaxed);
            format!("{files} fichiers, {}", format_bytes(bytes))
        } else if let Some(root) = self.tree.as_ref().and_then(|tree| tree.get(NodeId::ROOT)) {
            format_bytes(root.allocated_bytes)
        } else {
            return;
        };
        ui.label(RichText::new(text).color(TEXT_MUTED));
    }

    fn draw_notices(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = &self.last_error {
            let mut closed = false;
            banner(ui, DANGER_RED, err, |ui| {
                closed = icon_button(ui, Icon::Close, "Fermer").clicked();
                copy_button(ui, err);
            });
            if closed {
                self.last_error = None;
            }
        }

        if let Some((message, freed)) = &self.last_cleanup_notice {
            let text = match freed {
                Some(bytes) => format!("{message}, {} libérés", format_bytes(*bytes)),
                None => message.clone(),
            };
            let (mut closed, mut rescan) = (false, false);
            banner(ui, OK_GREEN, &text, |ui| {
                closed = icon_button(ui, Icon::Close, "Fermer").clicked();
                rescan = quiet_button(ui, "Scanner à nouveau").clicked();
            });
            if closed || rescan {
                self.last_cleanup_notice = None;
            }
            if rescan {
                self.start_scan(ui.ctx());
            }
        }
    }

    fn draw_active_tab(&mut self, ui: &mut egui::Ui) {
        let is_waiting = self.scan.is_running()
            && match self.active_tab {
                ActiveTab::Sources => self.findings.is_empty(),
                ActiveTab::Programs => self.attribution.is_none(),
                ActiveTab::Tree => self.tree.is_none(),
                ActiveTab::Growth | ActiveTab::Live | ActiveTab::Volumes => false,
            };
        if is_waiting {
            let hint = "Les résultats s'affichent à la fin du scan.";
            empty_state(ui, Icon::Scan, "Analyse en cours", hint);
            return;
        }

        let ctx = ui.ctx().clone();
        match self.active_tab {
            ActiveTab::Sources => {
                let requests = draw_sources_view(ui, &self.findings, &mut self.sources_state);
                self.open_cleanup_modal(&ctx, requests);
            }
            ActiveTab::Programs => {
                draw_programs_view(ui, self.attribution.as_ref(), &mut self.programs_state);
            }
            ActiveTab::Tree => {
                let owners = self
                    .attribution
                    .as_ref()
                    .map_or(&[][..], |report| report.owner_names.as_slice());
                let paths = draw_tree_view(ui, self.tree.as_ref(), owners, &mut self.tree_state);
                let requests = paths.into_iter().map(|path| CleanupRequest {
                    action_id: CleanupActionId::MoveToTrash.as_str().into(),
                    path: Some(path),
                    ..Default::default()
                });
                self.open_cleanup_modal(&ctx, requests.collect());
            }
            ActiveTab::Growth => {
                if let Some((old_id, new_id)) = draw_growth_view(ui, &mut self.growth_state) {
                    self.compare_scans(old_id, new_id);
                }
            }
            ActiveTab::Live => {
                ctx.request_repaint_after(REFRESH_INTERVAL);
                draw_live_view(ui, &mut self.live_state);
            }
            ActiveTab::Volumes => {
                if let Some(path) = draw_volumes_view(ui, &mut self.volumes_state) {
                    self.root_input = path.to_string_lossy().into_owned();
                    self.active_tab = ActiveTab::Tree;
                    self.start_scan(&ctx);
                }
            }
        }
    }
}

impl eframe::App for DiskApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_background(&ctx);
        self.draw_cleanup_modal(&ctx);

        // Les panneaux latéraux d'abord : ils occupent toute la hauteur.
        self.draw_sidebar(ui);
        self.draw_action_log(ui);
        self.draw_target_bar(ui);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_CANVAS).inner_margin(Margin {
                left: 24,
                right: 24,
                top: 6,
                bottom: 18,
            }))
            .show(ui, |ui| {
                self.draw_notices(ui);
                self.draw_active_tab(ui);
            });
    }
}

/// Scanne, analyse et enregistre. Un scan annulé rend une erreur et n'enregistre rien.
fn run_scan(
    options: &ScanOptions,
    progress: &Arc<ScanProgress>,
    index_paths: &IndexPaths,
) -> Result<ScanCompleted, String> {
    let mut tree = scan(options, Some(progress)).map_err(|err| format!("{err:#}"))?;
    let pacman_db = Arc::new(load_pacman_db_smart(index_paths));
    let (findings, report) = analyze_tree(&mut tree, &pacman_db, &load_observed_creators());
    if progress.is_cancelled() {
        return Err("scan interrompu".into());
    }
    let saved = index_paths.save_scan(&tree, &report);
    Ok(ScanCompleted {
        tree,
        findings,
        report,
        pacman_db,
        save_error: saved
            .err()
            .map(|err| format!("Scan non enregistré : {err:#}")),
    })
}

fn read_action_log() -> Vec<(String, ActionLogEntry)> {
    let catalog = list_catalog();
    let title = |id: &str| {
        let spec = catalog.iter().find(|spec| spec.id_str == id);
        spec.map_or_else(|| id.to_owned(), |spec| spec.title.clone())
    };
    ActionLog::default_user()
        .read_recent(LOG_LENGTH)
        .into_iter()
        .map(|entry| (title(&entry.action_id), entry))
        .collect()
}

fn removes_target(action_id: &str) -> bool {
    CleanupActionId::parse(action_id).is_some_and(CleanupActionId::removes_target)
}

fn draw_log_entry(ui: &mut egui::Ui, title: &str, entry: &ActionLogEntry) {
    let date = entry
        .timestamp
        .parse::<jiff::Timestamp>()
        .map_or_else(|_| entry.timestamp.clone(), |t| local_time(t.as_second()));
    split_row(
        ui,
        18.0,
        |ui| {
            status_dot(ui, if entry.success { OK_GREEN } else { DANGER_RED });
            truncated(ui, RichText::new(title));
        },
        |ui| _ = ui.label(RichText::new(date).small().color(TEXT_MUTED)),
    );
    split_row(
        ui,
        24.0,
        |ui| {
            truncated(ui, mono(&entry.command).color(TEXT_SECONDARY)).on_hover_text(&entry.command);
        },
        |ui| copy_button(ui, &entry.command),
    );
    let result = match entry.bytes_freed {
        Some(bytes) => format!("{}, {} libérés", entry.message, format_bytes(bytes)),
        None => entry.message.clone(),
    };
    let color = if entry.success {
        TEXT_MUTED
    } else {
        WARN_YELLOW
    };
    ui.add(Label::new(RichText::new(result).small().color(color)).wrap());
}

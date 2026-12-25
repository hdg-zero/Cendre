//! Modale de nettoyage : simulation, confirmation unique, puis exécution d'une ou plusieurs demandes.

use std::sync::Arc;

use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Vec2};
use hdg_disk_core::format_optional_bytes;
use hdg_disk_helper::{HelperClient, execute_via_pkexec};
use hdg_disk_index::{IndexPaths, load_pacman_db_smart};
use hdg_disk_sources::{
    ActionLog, ActionLogEntry, CleanupActionId, CleanupRequest, DryRunResult, ExecutionResult,
    PacmanDb, SafetyLevel, execute_action, simulate_action,
};

use crate::background::Background;
use crate::icons::Icon;
use crate::theme::{DANGER_RED, OK_GREEN, SURFACE_RAISED, TEXT_MUTED, TEXT_SECONDARY, WARN_YELLOW};
use crate::widgets::{
    Stat, copy_button, danger_button, icon_button, message_block, mono, primary_button,
    quiet_button, split_row, stats,
};

const WIDTH: f32 = 560.0;

/// Demande exécutée avec succès.
pub type Completed = (CleanupRequest, ExecutionResult);

/// Ce que l'application doit faire après l'affichage d'une image.
pub enum ModalEvent {
    None,
    /// Demandes réussies. La modale reste ouverte si d'autres ont échoué.
    Executed(Vec<Completed>),
}

struct Job {
    request: CleanupRequest,
    /// Simulation, ou raison du refus.
    simulation: Result<DryRunResult, String>,
}

impl Job {
    /// Simulation d'une demande exécutable en l'état.
    fn runnable(&self) -> Option<&DryRunResult> {
        self.simulation
            .as_ref()
            .ok()
            .filter(|sim| sim.active_process_warning.is_none())
    }

    fn blocker(&self) -> Option<&str> {
        match &self.simulation {
            Ok(sim) => sim.active_process_warning.as_deref(),
            Err(err) => Some(err),
        }
    }
}

struct Simulated {
    jobs: Vec<Job>,
    pacman: Arc<PacmanDb>,
}

type JobOutcome = (CleanupRequest, Result<ExecutionResult, String>);

enum Phase {
    Simulating(Background<Simulated>),
    Ready,
    Executing(Background<Vec<JobOutcome>>),
}

pub struct CleanupModal {
    jobs: Vec<Job>,
    phase: Phase,
    pacman: Arc<PacmanDb>,
    index_paths: IndexPaths,
    permanent: bool,
    failures: Vec<String>,
    open: bool,
}

impl CleanupModal {
    /// Ouvre la modale et lance la simulation de toutes les demandes.
    pub fn new(
        ctx: &egui::Context,
        mut requests: Vec<CleanupRequest>,
        pacman: Arc<PacmanDb>,
        index_paths: IndexPaths,
    ) -> Self {
        for req in &mut requests {
            if CleanupActionId::parse(&req.action_id).is_some_and(|id| id.allowed_in_root_helper())
            {
                req.path = None;
            }
        }
        Self {
            jobs: Vec::new(),
            permanent: requests.iter().any(|req| req.permanent),
            phase: Phase::Simulating(spawn_simulation(
                ctx,
                requests,
                Arc::clone(&pacman),
                index_paths.clone(),
            )),
            pacman,
            index_paths,
            failures: Vec::new(),
            open: true,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn show(&mut self, ctx: &egui::Context) -> ModalEvent {
        let event = self.poll();
        if !self.open {
            ctx.request_repaint();
            return event;
        }

        draw_backdrop(ctx);
        egui::Window::new("Nettoyage")
            .id(egui::Id::unique("cleanup_modal"))
            .order(egui::Order::Foreground)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .frame(Frame::window(&ctx.global_style()).inner_margin(Margin::same(22)))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(WIDTH);
                if matches!(self.phase, Phase::Simulating(_)) {
                    self.draw_simulating(ui);
                } else {
                    self.draw_confirmation(ui);
                }
            });
        event
    }

    fn poll(&mut self) -> ModalEvent {
        match &mut self.phase {
            Phase::Simulating(simulation) => match simulation.poll() {
                Some(Ok(done)) => {
                    self.jobs = done.jobs;
                    self.pacman = done.pacman;
                    self.phase = Phase::Ready;
                }
                Some(Err(_)) => self.report_interruption("Simulation"),
                None => {}
            },
            Phase::Ready => {}
            Phase::Executing(execution) => match execution.poll() {
                Some(Ok(outcomes)) => {
                    self.phase = Phase::Ready;
                    return ModalEvent::Executed(self.settle(outcomes));
                }
                Some(Err(_)) => self.report_interruption("Exécution"),
                None => {}
            },
        }
        ModalEvent::None
    }

    fn report_interruption(&mut self, step: &str) {
        self.phase = Phase::Ready;
        self.jobs.clear();
        self.failures = vec![format!("{step} interrompue : relancez un scan")];
    }

    /// Ne garde que les demandes en échec, et ferme la modale s'il n'y en a pas.
    fn settle(&mut self, outcomes: Vec<JobOutcome>) -> Vec<Completed> {
        let mut completed = Vec::new();
        self.failures.clear();
        for (request, result) in outcomes {
            let error = match result {
                Ok(res) if res.success => {
                    self.jobs.retain(|job| {
                        (&job.request.action_id, &job.request.path)
                            != (&request.action_id, &request.path)
                    });
                    completed.push((request, res));
                    continue;
                }
                Ok(res) => res.message,
                Err(err) => err,
            };
            self.failures.push(match &request.path {
                Some(path) => format!("{} : {error}", path.display()),
                None => error,
            });
        }
        self.open = !self.failures.is_empty();
        completed
    }

    fn restart_simulation(&mut self, ctx: &egui::Context) {
        let mut requests: Vec<_> = self.jobs.drain(..).map(|job| job.request).collect();
        for req in &mut requests {
            req.permanent = self.permanent;
        }
        self.failures.clear();
        self.phase = Phase::Simulating(spawn_simulation(
            ctx,
            requests,
            Arc::clone(&self.pacman),
            self.index_paths.clone(),
        ));
    }

    fn start_execution(&mut self, ctx: &egui::Context) {
        let work: Vec<(CleanupRequest, bool)> = self
            .jobs
            .iter()
            .filter_map(|job| Some((job.request.clone(), job.runnable()?.requires_root)))
            .collect();
        let pacman = Arc::clone(&self.pacman);
        let mut execution = Background::default();
        execution.start(ctx, move || {
            work.into_iter()
                .map(|(req, requires_root)| {
                    let result = if requires_root {
                        execute_as_root(&req)
                    } else {
                        execute_action(&req, &pacman, &ActionLog::default_user())
                            .map_err(|err| format!("{err:#}"))
                    };
                    (req, result)
                })
                .collect()
        });
        self.failures.clear();
        self.phase = Phase::Executing(execution);
    }

    fn draw_simulating(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Calcul de la commande et du gain").size(15.0));
        });
        draw_footer(ui, |ui| {
            if quiet_button(ui, "Annuler").clicked() {
                self.open = false;
            }
        });
    }

    fn draw_confirmation(&mut self, ui: &mut egui::Ui) {
        self.draw_header(ui);
        ui.add_space(12.0);
        self.draw_summary(ui);
        self.draw_commands(ui);

        let is_running = matches!(self.phase, Phase::Executing(_));
        let can_choose_trash = !self.jobs.is_empty()
            && self.jobs.iter().all(|job| {
                matches!(
                    job.request.action_id.as_str(),
                    "move_to_trash" | "user_cache_trash"
                )
            });
        if can_choose_trash {
            ui.add_space(8.0);
            let label = "Supprimer définitivement, sans passer par la corbeille";
            let toggle =
                ui.add_enabled(!is_running, egui::Checkbox::new(&mut self.permanent, label));
            if toggle.changed() {
                self.restart_simulation(ui.ctx());
                return;
            }
        }

        if !self.failures.is_empty() {
            draw_problem(ui, &self.failures.join("\n"));
        }
        self.draw_buttons(ui, is_running);
    }

    fn draw_header(&mut self, ui: &mut egui::Ui) {
        let first = self
            .jobs
            .iter()
            .find_map(|job| job.simulation.as_ref().ok());
        let title = match (self.jobs.len(), first) {
            (1, Some(sim)) => sim.title.clone(),
            (0 | 1, _) => "Action impossible".to_string(),
            (count, _) => format!("Nettoyer {count} éléments"),
        };
        let title = RichText::new(title).size(18.0).strong();
        let can_close = !matches!(self.phase, Phase::Executing(_));
        split_row(
            ui,
            24.0,
            |ui| _ = ui.label(title),
            |ui| {
                ui.add_enabled_ui(can_close, |ui| {
                    if icon_button(ui, Icon::Close, "Fermer").clicked() {
                        self.open = false;
                    }
                });
            },
        );
    }

    fn draw_summary(&self, ui: &mut egui::Ui) {
        let runnable: Vec<_> = self.jobs.iter().filter_map(Job::runnable).collect();
        let Some(first) = runnable.first() else {
            return;
        };
        let estimated: Option<u64> = runnable.iter().map(|sim| sim.estimated_bytes).sum();
        let gain_label = if first.moves_to_trash {
            "Récupérable au vidage"
        } else {
            "Gain estimé"
        };
        let (reversible, reversible_color) = if runnable.iter().all(|sim| sim.reversible) {
            ("Oui, par la corbeille", OK_GREEN)
        } else {
            ("Non", WARN_YELLOW)
        };
        let safety_color = match first.safety {
            SafetyLevel::Safe => OK_GREEN,
            SafetyLevel::Confirm => WARN_YELLOW,
            SafetyLevel::Info => TEXT_SECONDARY,
        };
        let rights = if runnable.iter().any(|sim| sim.requires_root) {
            "Administrateur"
        } else {
            "Utilisateur"
        };
        stats(
            ui,
            &[
                Stat::new(gain_label, format_optional_bytes(estimated)),
                Stat::new("Sûreté", first.safety.label_fr()).color(safety_color),
                Stat::new("Réversible", reversible).color(reversible_color),
                Stat::new("Droits", rights),
            ],
        );
    }

    /// Commandes exécutées telles quelles, puis demandes refusées avec leur raison.
    fn draw_commands(&self, ui: &mut egui::Ui) {
        let commands: Vec<&str> = self
            .jobs
            .iter()
            .filter_map(Job::runnable)
            .map(|sim| sim.exact_command.as_str())
            .collect();
        let refused: Vec<String> = self
            .jobs
            .iter()
            .filter_map(|job| {
                let reason = job.blocker()?;
                Some(match &job.request.path {
                    Some(path) => format!("{} : {reason}", path.display()),
                    None => reason.to_string(),
                })
            })
            .collect();

        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                if !commands.is_empty() {
                    let text = commands.join("\n");
                    ui.label(RichText::new("Commande exécutée").small().color(TEXT_MUTED));
                    message_block(ui, SURFACE_RAISED, mono(&text), |ui| copy_button(ui, &text));
                }
                if let [job] = self.jobs.as_slice()
                    && let Ok(sim) = &job.simulation
                    && !sim.details.trim().is_empty()
                {
                    ui.add_space(6.0);
                    ui.label(RichText::new(&sim.details).small().color(TEXT_SECONDARY));
                }
                if !refused.is_empty() {
                    draw_problem(ui, &refused.join("\n"));
                }
            });
    }

    fn draw_buttons(&mut self, ui: &mut egui::Ui, is_running: bool) {
        let can_run = !is_running && self.jobs.iter().any(|job| job.runnable().is_some());
        draw_footer(ui, |ui| {
            ui.add_enabled_ui(can_run, |ui| {
                let run = if self.permanent {
                    danger_button(ui, "Supprimer définitivement")
                } else {
                    primary_button(ui, "Exécuter")
                };
                if run.clicked() {
                    self.start_execution(ui.ctx());
                }
            });
            ui.add_enabled_ui(!is_running, |ui| {
                if quiet_button(ui, "Annuler").clicked() {
                    self.open = false;
                }
            });
            if is_running {
                ui.spinner();
                ui.label(RichText::new("Exécution en cours").color(TEXT_SECONDARY));
            }
        });
    }
}

fn spawn_simulation(
    ctx: &egui::Context,
    requests: Vec<CleanupRequest>,
    pacman: Arc<PacmanDb>,
    index_paths: IndexPaths,
) -> Background<Simulated> {
    let mut simulation = Background::default();
    simulation.start(ctx, move || {
        // Sans base pacman, les fichiers des paquets ne seraient pas reconnus comme protégés.
        let pacman = if pacman.is_empty() {
            Arc::new(load_pacman_db_smart(&index_paths))
        } else {
            pacman
        };
        let jobs = requests
            .into_iter()
            .map(|request| Job {
                simulation: simulate_action(&request, &pacman).map_err(|err| format!("{err:#}")),
                request,
            })
            .collect();
        Simulated { jobs, pacman }
    });
    simulation
}

/// Exécute par le helper D-Bus, ou par pkexec s'il n'est pas joignable.
fn execute_as_root(req: &CleanupRequest) -> Result<ExecutionResult, String> {
    let mut result = match HelperClient::connect(false) {
        Ok(client) => client.execute(req).map_err(|err| format!("{err:#}")),
        Err(dbus_err) => execute_via_pkexec(req)
            .map_err(|err| format!("{dbus_err:#} | secours pkexec : {err:#}")),
    }?;
    // Le helper tient son propre journal ; cette copie alimente l'historique de l'utilisateur.
    let logged = ActionLog::default_user().append(&ActionLogEntry {
        timestamp: jiff::Timestamp::now().to_string(),
        action_id: result.action_id.clone(),
        command: result.exact_command.clone(),
        dry_run: false,
        bytes_freed: result.bytes_freed,
        success: result.success,
        message: result.message.clone(),
    });
    if let Err(err) = logged {
        result
            .audit_warning
            .get_or_insert_with(|| format!("Journal utilisateur non écrit : {err:#}"));
    }
    Ok(result)
}

/// Voile d'assombrissement qui capte les clics derrière la modale.
fn draw_backdrop(ctx: &egui::Context) {
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique("modal_backdrop"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(175));
        });
}

/// Boutons de la modale, alignés à droite.
fn draw_footer(ui: &mut egui::Ui, add_buttons: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(18.0);
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 30.0),
        Layout::right_to_left(Align::Center),
        add_buttons,
    );
}

fn draw_problem(ui: &mut egui::Ui, message: &str) {
    ui.add_space(6.0);
    let label = RichText::new(message).color(DANGER_RED);
    message_block(ui, DANGER_RED.gamma_multiply(0.10), label, |ui| {
        copy_button(ui, message);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(path: &str) -> CleanupRequest {
        CleanupRequest {
            action_id: "move_to_trash".into(),
            path: Some(path.into()),
            ..Default::default()
        }
    }

    fn modal(paths: &[&str]) -> CleanupModal {
        CleanupModal {
            jobs: paths
                .iter()
                .map(|path| Job {
                    request: request(path),
                    simulation: Err("test".into()),
                })
                .collect(),
            phase: Phase::Ready,
            pacman: Arc::new(PacmanDb::default()),
            index_paths: IndexPaths::default_user(),
            permanent: false,
            failures: Vec::new(),
            open: true,
        }
    }

    fn result(success: bool) -> ExecutionResult {
        ExecutionResult {
            action_id: "move_to_trash".into(),
            exact_command: String::new(),
            bytes_freed: Some(1),
            success,
            message: "message".into(),
            audit_warning: None,
        }
    }

    #[test]
    fn partial_failure_keeps_only_failed_requests() {
        let mut modal = modal(&["/a", "/b", "/c"]);
        let completed = modal.settle(vec![
            (request("/a"), Ok(result(true))),
            (request("/b"), Ok(result(false))),
            (request("/c"), Err("refus".into())),
        ]);

        assert_eq!(completed.len(), 1);
        assert_eq!(modal.failures, ["/b : message", "/c : refus"]);
        assert_eq!(modal.jobs.len(), 2);
        assert!(modal.is_open());
    }

    #[test]
    fn full_success_closes_the_modal() {
        let mut modal = modal(&["/a"]);
        modal.settle(vec![(request("/a"), Ok(result(true)))]);
        assert!(!modal.is_open());
    }
}

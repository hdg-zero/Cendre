//! Vue Volumes : disques, montage, chiffrement, éjection et santé SMART.
//!
//! Un thread attend les signaux d'UDisks2 et un autre exécute l'opération demandée :
//! l'interface ne fait aucune entrée-sortie et n'interroge rien périodiquement.

use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use egui::{Align, Color32, RichText, Sense};
use hdg_disk_core::format_bytes;
use hdg_disk_volumes::{
    Client, Drive, Health, HealthStatus, StorageState, Usage, Volume, VolumeContent, watch,
};
use zeroize::Zeroizing;

use crate::icons::{Icon, paint_icon};
use crate::theme::{
    ACCENT, DANGER_RED, OK_GREEN, SURFACE_RAISED, TEXT_MUTED, TEXT_SECONDARY, WARN_YELLOW,
};
use crate::widgets::{
    ColSpec, banner, empty_state, icon_button, metric, mono, page_header, primary_button,
    quiet_button, secondary_button, section_title, split_row, status_dot, surface, table_row,
    truncated, usage_bar,
};

const ROW_HEIGHT: f32 = 44.0;
const INDENT: f32 = 22.0;
/// Seuils à partir desquels l'occupation change de couleur.
const USAGE_WARNING: f32 = 0.85;
const USAGE_CRITICAL: f32 = 0.95;

enum Event {
    State(StorageState),
    /// La surveillance s'est arrêtée : l'état affiché n'est plus tenu à jour.
    WatchEnded(String),
    Done(Result<String, String>),
}

/// Demande faite par l'utilisateur sur une ligne ou un disque.
enum Request {
    Mount(Volume),
    Unmount(Volume),
    AskPassphrase(Volume),
    Unlock(Volume, Zeroizing<String>),
    CancelUnlock,
    Lock(Volume),
    Eject(Drive),
    RefreshHealth(Drive),
    Scan(PathBuf),
}

struct UnlockPrompt {
    volume: Volume,
    passphrase: Zeroizing<String>,
    focus: bool,
}

pub struct VolumesViewState {
    tx: Sender<Event>,
    rx: Receiver<Event>,
    watching: bool,
    storage: Option<StorageState>,
    error: Option<String>,
    /// Opération en cours ; une seule à la fois.
    running: Option<String>,
    outcome: Option<Result<String, String>>,
    unlock: Option<UnlockPrompt>,
}

impl Default for VolumesViewState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            watching: false,
            storage: None,
            error: None,
            running: None,
            outcome: None,
            unlock: None,
        }
    }
}

impl VolumesViewState {
    /// Nombre de disques présents, une fois la vue ouverte.
    pub fn drive_count(&self) -> Option<usize> {
        self.storage.as_ref().map(|storage| storage.drives.len())
    }

    /// Prend en compte les événements reçus. À appeler à chaque image, même hors de l'onglet.
    pub fn poll(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::State(storage) => {
                    self.storage = Some(storage);
                    self.error = None;
                }
                Event::WatchEnded(err) => {
                    self.error = Some(err);
                    self.watching = false;
                }
                Event::Done(outcome) => {
                    self.running = None;
                    self.outcome = Some(outcome);
                }
            }
        }
    }

    fn start_watching(&mut self, ctx: &egui::Context) {
        self.watching = true;
        self.error = None;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let mut failure = None;
            let result = Client::connect().and_then(|client| {
                watch(&client, |state| {
                    let received = match state {
                        Ok(state) => tx.send(Event::State(state)).is_ok(),
                        Err(err) => {
                            failure = Some(err);
                            false
                        }
                    };
                    ctx.request_repaint();
                    if received {
                        ControlFlow::Continue(())
                    } else {
                        ControlFlow::Break(())
                    }
                })
            });
            if let Some(err) = result.err().or(failure) {
                let _ = tx.send(Event::WatchEnded(format!("{err:#}")));
                ctx.request_repaint();
            }
        });
    }

    /// Exécute une opération hors du thread d'interface, puis relit l'état.
    fn run(
        &mut self,
        ctx: &egui::Context,
        label: String,
        operation: impl FnOnce(&Client) -> anyhow::Result<String> + Send + 'static,
    ) {
        self.running = Some(label);
        self.outcome = None;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let outcome = Client::connect().and_then(|client| {
                let message = operation(&client);
                // Les signaux ne couvrent pas tout, comme l'espace occupé.
                if let Ok(state) = client.state() {
                    let _ = tx.send(Event::State(state));
                }
                message
            });
            let _ = tx.send(Event::Done(outcome.map_err(|err| format!("{err:#}"))));
            ctx.request_repaint();
        });
    }

    /// Applique une demande. Renvoie le dossier à analyser, le cas échéant.
    fn handle(&mut self, ctx: &egui::Context, request: Request) -> Option<PathBuf> {
        match request {
            Request::Scan(path) => return Some(path),
            Request::AskPassphrase(volume) => {
                self.unlock = Some(UnlockPrompt {
                    volume,
                    passphrase: Zeroizing::default(),
                    focus: true,
                });
            }
            Request::CancelUnlock => self.close_prompt(ctx),
            Request::Unlock(volume, passphrase) => {
                self.close_prompt(ctx);
                let label = format!("Déverrouillage de {}", volume.display_name());
                self.run(ctx, label, move |client| {
                    let path = client.unlock(&volume, passphrase)?;
                    Ok(path.map_or("Volume déverrouillé".into(), |path| {
                        format!("Déverrouillé et monté sur {}", path.display())
                    }))
                });
            }
            Request::Mount(volume) => {
                let label = format!("Montage de {}", volume.display_name());
                self.run(ctx, label, move |client| {
                    let path = client.mount(&volume, false)?;
                    Ok(format!(
                        "{} monté sur {}",
                        volume.display_name(),
                        path.display()
                    ))
                });
            }
            Request::Unmount(volume) => {
                let label = format!("Démontage de {}", volume.display_name());
                self.run(ctx, label, move |client| {
                    client.unmount(&volume)?;
                    Ok(format!("{} démonté", volume.display_name()))
                });
            }
            Request::Lock(volume) => {
                let label = format!("Verrouillage de {}", volume.display_name());
                self.run(ctx, label, move |client| {
                    client.lock(&volume)?;
                    Ok(format!("{} verrouillé", volume.display_name()))
                });
            }
            Request::Eject(drive) => {
                self.run(ctx, format!("Éjection de {}", drive.name), move |client| {
                    client.eject(&drive)?;
                    Ok(format!("{} peut être retiré", drive.name))
                });
            }
            Request::RefreshHealth(drive) => {
                let label = format!("Lecture de la santé de {}", drive.name);
                self.run(ctx, label, move |client| {
                    client.refresh_health(&drive)?;
                    Ok(format!("Santé de {} relue", drive.name))
                });
            }
        }
        None
    }

    /// Ferme la saisie et oublie son historique d'annulation, qui contient la phrase secrète.
    fn close_prompt(&mut self, ctx: &egui::Context) {
        self.unlock = None;
        egui::TextEdit::store_state(ctx, passphrase_id(), Default::default());
    }
}

fn passphrase_id() -> egui::Id {
    egui::Id::unique("volume_passphrase")
}

/// Affiche la vue. Renvoie un dossier quand l'utilisateur demande de l'analyser.
pub fn draw_volumes_view(ui: &mut egui::Ui, state: &mut VolumesViewState) -> Option<PathBuf> {
    let ctx = ui.ctx().clone();
    if !state.watching && state.error.is_none() {
        state.start_watching(&ctx);
    }

    page_header(ui, "Volumes", |_| {});
    draw_outcome(ui, state);

    if let Some(err) = state.error.clone() {
        empty_state(ui, Icon::Warning, "Disques inaccessibles", &err);
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            if primary_button(ui, "Réessayer").clicked() {
                state.error = None;
            }
        });
        return None;
    }
    let Some(storage) = state.storage.take() else {
        ui.spinner();
        return None;
    };

    let mut request = None;
    if storage.drives.is_empty() && storage.other_volumes.is_empty() {
        empty_state(
            ui,
            Icon::Drive,
            "Aucun disque",
            "UDisks2 ne publie aucun disque sur ce système.",
        );
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let enabled = state.running.is_none();
            for drive in &storage.drives {
                draw_drive(ui, drive, enabled, &mut state.unlock, &mut request);
                ui.add_space(6.0);
            }
            if !storage.other_volumes.is_empty() {
                surface().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    section_title(ui, "Autres volumes");
                    for volume in &storage.other_volumes {
                        draw_volume(ui, volume, 0, enabled, &mut state.unlock, &mut request);
                    }
                });
            }
        });
    state.storage = Some(storage);
    request.and_then(|request| state.handle(&ctx, request))
}

/// Opération en cours ou résultat de la dernière.
fn draw_outcome(ui: &mut egui::Ui, state: &mut VolumesViewState) {
    if let Some(label) = &state.running {
        banner(ui, ACCENT, label, |ui| {
            ui.add(egui::Spinner::new().size(14.0));
        });
        return;
    }
    let (text, color) = match &state.outcome {
        Some(Ok(message)) => (message, OK_GREEN),
        Some(Err(message)) => (message, DANGER_RED),
        None => return,
    };
    let mut closed = false;
    banner(ui, color, text, |ui| {
        closed = icon_button(ui, Icon::Close, "Fermer").clicked();
    });
    if closed {
        state.outcome = None;
    }
}

fn draw_drive(
    ui: &mut egui::Ui,
    drive: &Drive,
    enabled: bool,
    unlock: &mut Option<UnlockPrompt>,
    request: &mut Option<Request>,
) {
    surface().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let title = |ui: &mut egui::Ui| {
            ui.label(RichText::new(&drive.name).size(15.0).strong());
            let size = if drive.media_available {
                format_bytes(drive.size)
            } else {
                "vide".into()
            };
            let mut details = format!("{}  {size}", drive.kind.label_fr());
            if let Some(device) = &drive.device {
                details = format!("{details}  {}", device.display());
            }
            ui.label(RichText::new(details).small().color(TEXT_MUTED));
        };
        split_row(ui, 28.0, title, |ui| {
            // Aligné sur les boutons des lignes de volumes.
            ui.add_space(8.0);
            ui.add_enabled_ui(enabled, |ui| {
                if drive.can_eject() && secondary_button(ui, "Éjecter").clicked() {
                    *request = Some(Request::Eject(drive.clone()));
                }
                if drive.smart
                    && quiet_button(ui, "Relire la santé")
                        .on_hover_text("Lit les données SMART, quitte à réveiller le disque")
                        .clicked()
                {
                    *request = Some(Request::RefreshHealth(drive.clone()));
                }
            });
        });

        if let Some(health) = &drive.health {
            draw_health(ui, health);
        }
        ui.add_space(6.0);
        for volume in &drive.volumes {
            draw_volume(ui, volume, 0, enabled, unlock, request);
        }
    });
}

fn draw_health(ui: &mut egui::Ui, health: &Health) {
    let metrics = [
        (
            "Température",
            health.temperature_celsius.map(|t| format!("{t:.0} °C")),
        ),
        ("Usure", health.wear_percent.map(|w| format!("{w} %"))),
        ("Réserve", health.spare_percent.map(|s| format!("{s} %"))),
        ("Écrit", health.bytes_written.map(format_bytes)),
        (
            "En service",
            health.power_on_hours.map(|h| format!("{h} h")),
        ),
        (
            "Arrêts brutaux",
            health.unsafe_shutdowns.map(|n| n.to_string()),
        ),
    ];
    let color = health_color(health.status);
    ui.horizontal_wrapped(|ui| {
        status_dot(ui, color);
        ui.label(RichText::new(health.status.label_fr()).small().color(color));
        ui.spacing_mut().item_spacing.x = 16.0;
        for (label, value) in metrics {
            if let Some(value) = value {
                metric(ui, label, &value);
            }
        }
    });
    for warning in &health.warnings {
        ui.label(RichText::new(warning).small().color(color));
    }
}

fn draw_volume(
    ui: &mut egui::Ui,
    volume: &Volume,
    depth: u8,
    enabled: bool,
    unlock: &mut Option<UnlockPrompt>,
    request: &mut Option<Request>,
) {
    const COLUMNS: [ColSpec; 4] = [
        ColSpec::Flex(170.0),
        ColSpec::Fixed(180.0),
        ColSpec::Flex(110.0),
        ColSpec::Fixed(200.0),
    ];
    let (row, _) = table_row(ui, ROW_HEIGHT, &COLUMNS, false, Sense::hover());
    row.cell(ui, 0, Align::Min, |ui| {
        ui.add_space(INDENT * f32::from(depth));
        let (icon, color) = match &volume.content {
            VolumeContent::Encrypted { unlocked: None } => (Icon::Lock, WARN_YELLOW),
            VolumeContent::Encrypted { .. } => (Icon::Lock, OK_GREEN),
            _ => (Icon::Drive, TEXT_MUTED),
        };
        paint_icon(ui, icon, 15.0, color);
        two_lines(ui, |ui| {
            truncated(ui, RichText::new(volume_title(volume)));
            let device = volume.device.display();
            let details = match &volume.format {
                Some(format) => format!("{device}  {format}"),
                None => device.to_string(),
            };
            truncated(ui, mono(details).size(11.0).color(TEXT_MUTED));
        });
    });
    row.cell(ui, 1, Align::Min, |ui| match &volume.content {
        VolumeContent::Filesystem {
            usage: Some(usage), ..
        } => draw_usage(ui, *usage),
        _ => {
            ui.label(RichText::new(format_bytes(volume.size)).color(TEXT_SECONDARY));
        }
    });
    row.cell(ui, 2, Align::Min, |ui| {
        let text = volume_status(volume);
        truncated(ui, RichText::new(&text).small().color(TEXT_SECONDARY)).on_hover_text(text);
    });
    row.cell(ui, 3, Align::Max, |ui| {
        ui.add_enabled_ui(enabled, |ui| draw_actions(ui, volume, request));
    });

    if let Some(prompt) = unlock
        && prompt.volume.device == volume.device
    {
        draw_unlock_prompt(ui, prompt, request);
    }
    if let VolumeContent::Encrypted {
        unlocked: Some(content),
    } = &volume.content
    {
        draw_volume(ui, content, depth + 1, enabled, unlock, request);
    }
}

/// Deux lignes serrées, centrées dans la hauteur d'une ligne de tableau.
fn two_lines(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.add_space(5.0);
        add(ui);
    });
}

fn draw_usage(ui: &mut egui::Ui, usage: Usage) {
    let color = match usage.ratio() {
        USAGE_CRITICAL.. => DANGER_RED,
        USAGE_WARNING.. => WARN_YELLOW,
        _ => ACCENT,
    };
    two_lines(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.add_space(1.0);
        let text = format!(
            "{} sur {}",
            format_bytes(usage.used),
            format_bytes(usage.total)
        );
        ui.label(RichText::new(text).small().color(TEXT_SECONDARY));
        usage_bar(ui, usage.ratio(), 170.0, color);
    });
}

fn draw_actions(ui: &mut egui::Ui, volume: &Volume, request: &mut Option<Request>) {
    match &volume.content {
        VolumeContent::Filesystem { mount_points, .. } => {
            let Some(mount_point) = mount_points.first() else {
                if secondary_button(ui, "Monter").clicked() {
                    *request = Some(Request::Mount(volume.clone()));
                }
                return;
            };
            if volume.is_critical() {
                ui.label(RichText::new("Système").small().color(TEXT_MUTED))
                    .on_hover_text("Nécessaire au système : ne peut pas être démonté ici");
            } else if quiet_button(ui, "Démonter").clicked() {
                *request = Some(Request::Unmount(volume.clone()));
            }
            if quiet_button(ui, "Analyser").clicked() {
                *request = Some(Request::Scan(mount_point.clone()));
            }
        }
        VolumeContent::Encrypted { unlocked: None } => {
            if secondary_button(ui, "Déverrouiller").clicked() {
                *request = Some(Request::AskPassphrase(volume.clone()));
            }
        }
        VolumeContent::Encrypted {
            unlocked: Some(content),
        } => {
            if !content.with_contents().any(Volume::is_critical)
                && quiet_button(ui, "Verrouiller").clicked()
            {
                *request = Some(Request::Lock(volume.clone()));
            }
        }
        VolumeContent::Swap { .. } | VolumeContent::Other => {}
    }
}

fn draw_unlock_prompt(ui: &mut egui::Ui, prompt: &mut UnlockPrompt, request: &mut Option<Request>) {
    ui.horizontal(|ui| {
        ui.add_space(INDENT + 8.0);
        let field = ui.add(
            egui::TextEdit::singleline(&mut *prompt.passphrase)
                .id(passphrase_id())
                .password(true)
                .hint_text("Phrase secrète")
                .background_color(SURFACE_RAISED)
                .margin(egui::Margin::symmetric(8, 6))
                .desired_width(240.0),
        );
        if std::mem::take(&mut prompt.focus) {
            field.request_focus();
            field.scroll_to_me(Some(Align::Center));
        }
        let submitted = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let clicked = primary_button(ui, "Valider").clicked();
        if (submitted || clicked) && !prompt.passphrase.is_empty() {
            let passphrase = std::mem::take(&mut prompt.passphrase);
            *request = Some(Request::Unlock(prompt.volume.clone(), passphrase));
        }
        if quiet_button(ui, "Annuler").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            *request = Some(Request::CancelUnlock);
        }
    });
}

fn volume_title(volume: &Volume) -> String {
    volume.label.clone().unwrap_or_else(|| {
        match &volume.content {
            VolumeContent::Encrypted { .. } => "Volume chiffré",
            VolumeContent::Swap { .. } => "Mémoire d'échange",
            VolumeContent::Filesystem { .. } => "Volume sans nom",
            VolumeContent::Other => "Espace sans système de fichiers",
        }
        .into()
    })
}

fn volume_status(volume: &Volume) -> String {
    match &volume.content {
        VolumeContent::Filesystem { mount_points, .. } if mount_points.is_empty() => {
            "Non monté".into()
        }
        VolumeContent::Filesystem { mount_points, .. } => mount_points
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", "),
        VolumeContent::Encrypted { unlocked: None } => "Verrouillé".into(),
        VolumeContent::Encrypted { .. } => "Déverrouillé".into(),
        VolumeContent::Swap { active: true } => "Utilisée".into(),
        VolumeContent::Swap { active: false } => "Inactive".into(),
        VolumeContent::Other => String::new(),
    }
}

fn health_color(status: HealthStatus) -> Color32 {
    match status {
        HealthStatus::Good => OK_GREEN,
        HealthStatus::Warning => WARN_YELLOW,
        HealthStatus::Failing => DANGER_RED,
    }
}

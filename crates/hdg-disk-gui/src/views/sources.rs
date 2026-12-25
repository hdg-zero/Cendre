//! Vue Sources : postes de stockage connus, leur explication et leur nettoyage.

use std::path::{Path, PathBuf};

use egui::{Align, Color32, Label, Margin, RichText, Sense};
use hdg_disk_core::format_bytes;
use hdg_disk_sources::{CleanupActionId, CleanupRequest, SourceCategory, SourceFinding};

use crate::icons::{Icon, paint_icon};
use crate::theme::{
    ACCENT, ACCENT_SKY, OK_GREEN, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WARN_YELLOW,
    category_color,
};
use crate::widgets::{
    ColSpec, Stat, empty_state, filter_chip, metric, mono, page_header, quiet_button, search_input,
    segmented_bar, stats, status_dot, table_header, table_row, truncated, usage_bar,
};

#[derive(Default)]
pub struct SourcesViewState {
    filter_text: String,
    selected_category: Option<SourceCategory>,
    /// Identifiant de la source dépliée.
    expanded: Option<String>,
}

const CATEGORIES: [SourceCategory; 7] = [
    SourceCategory::Dev,
    SourceCategory::PackageManager,
    SourceCategory::System,
    SourceCategory::Container,
    SourceCategory::Virtualization,
    SourceCategory::Browser,
    SourceCategory::Desktop,
];

const COLUMNS: [ColSpec; 4] = [
    ColSpec::Flex(200.0),
    ColSpec::Fixed(150.0),
    ColSpec::Fixed(84.0),
    ColSpec::Fixed(84.0),
];
const ROW_HEIGHT: f32 = 38.0;
const ITEM_HEIGHT: f32 = 28.0;
const MAX_ITEMS: usize = 25;
/// Retrait du contenu déplié, aligné sur le nom de la source.
const DETAIL_INDENT: i8 = 46;

struct SourceHelpInfo {
    what_it_is: &'static str,
    delete_impact: &'static str,
    safety_label: &'static str,
    safety_color: Color32,
}

fn source_help_info(id: &str) -> SourceHelpInfo {
    match id {
        "cargo_targets" => SourceHelpInfo {
            what_it_is: "Artefacts de compilation Rust (dossiers target/ contenant bibliothèques intermédiaires et binaires debug/release).",
            delete_impact: "Aucune perte de code source. Le prochain `cargo build` ou `cargo test` recompilera le projet depuis zéro (plus long la première fois).",
            safety_label: "Sûr",
            safety_color: OK_GREEN,
        },
        "cargo_rustup_cache" => SourceHelpInfo {
            what_it_is: "Crates téléchargés (~/.cargo/registry, ~/.cargo/git) et chaînes d'outils Rust installées (~/.rustup/toolchains).",
            delete_impact: "Nettoie les anciennes crates inutilisées. Aucun impact sur vos projets ; les crates manquantes seront retéléchargées si besoin.",
            safety_label: "Sûr",
            safety_color: OK_GREEN,
        },
        "other_dev_caches" => SourceHelpInfo {
            what_it_is: "Caches locaux de compilation et de paquets de développement (npm, pip, uv, sccache, go-build, gradle, Blender, Godot).",
            delete_impact: "Envoyé vers la corbeille XDG (réversible). Les prochains builds ou lancements recréeront ces caches en retéléchargeant/recompilant les dépendances.",
            safety_label: "Sûr (corbeille)",
            safety_color: OK_GREEN,
        },
        "pacman_cache" => SourceHelpInfo {
            what_it_is: "Archives .pkg.tar.zst des paquets déjà téléchargés et installés par pacman dans /var/cache/pacman/pkg.",
            delete_impact: "`paccache -rk2` garde les 2 dernières versions de chaque paquet installé et purge le reste. Aucun impact sur les logiciels installés ; limite juste le downgrade hors-ligne des très vieilles versions.",
            safety_label: "Sûr",
            safety_color: OK_GREEN,
        },
        "aur_builds" => SourceHelpInfo {
            what_it_is: "Dépôts Git clonés, sources et paquets construits localement par paru ou yay dans ~/.cache/paru ou ~/.cache/yay.",
            delete_impact: "Supprime uniquement les fichiers de construction et archives en cache. Les paquets AUR déjà installés restent intacts.",
            safety_label: "Sûr",
            safety_color: OK_GREEN,
        },
        "pacman_orphans" => SourceHelpInfo {
            what_it_is: "Paquets installés comme dépendances d'autres logiciels, mais dont plus aucun paquet installé n'a besoin (`pacman -Qtdq`).",
            delete_impact: "Désinstalle ces paquets et leurs configurations (`pacman -Rns`). Vérifiez la liste avant de valider si vous utilisez directement l'un de ces outils.",
            safety_label: "À confirmer",
            safety_color: WARN_YELLOW,
        },
        "systemd_journal" => SourceHelpInfo {
            what_it_is: "Journaux binaires système et utilisateur de systemd dans /var/log/journal.",
            delete_impact: "Réduit la taille des logs anciens jusqu'au plafond choisi (ex. 500 Mio via `journalctl --vacuum-size`). Vous perdez seulement l'historique des anciens logs.",
            safety_label: "Sûr",
            safety_color: OK_GREEN,
        },
        "systemd_coredump" => SourceHelpInfo {
            what_it_is: "Instantanés mémoire enregistrés lors des plantages passés d'applications (/var/lib/systemd/coredump).",
            delete_impact: "Supprime ces captures de crash (utiles uniquement pour le débogage post-mortem). Aucun effet sur le fonctionnement du système.",
            safety_label: "Sûr",
            safety_color: OK_GREEN,
        },
        "btrfs_snapshots" => SourceHelpInfo {
            what_it_is: "Instantanés Btrfs gérés par snapper ou timeshift ; la taille affichée correspond à l'espace exclusif retenu.",
            delete_impact: "Applique la rétention `number` de snapper (NUMBER_LIMIT) ; les instantanés les plus récents sont conservés. Vous ne pourrez plus restaurer le système à ces états précis.",
            safety_label: "À confirmer",
            safety_color: WARN_YELLOW,
        },
        "open_deleted" => SourceHelpInfo {
            what_it_is: "Fichiers déjà supprimés sur disque mais toujours maintenus ouverts par un processus en cours d'exécution.",
            delete_impact: "Aucune suppression directe possible : l'espace est libéré automatiquement dès que le processus concerné est redémarré ou fermé.",
            safety_label: "Informatif",
            safety_color: ACCENT_SKY,
        },
        "browsers" => SourceHelpInfo {
            what_it_is: "Caches HTTP, médias et Service Workers stockés par Firefox, Chromium, Chrome ou Brave.",
            delete_impact: "Envoyé vers la corbeille XDG (navigateur fermé). Vos favoris, mots de passe et historique restent intacts ; quelques pages chargeront un peu plus lentement au premier accès.",
            safety_label: "Sûr (corbeille)",
            safety_color: OK_GREEN,
        },
        "flatpak" => SourceHelpInfo {
            what_it_is: "Applications, runtimes partagés OSTree et caches applicatifs Flatpak (~/.var/app/*/cache).",
            delete_impact: "`flatpak uninstall --unused` retire uniquement les runtimes devenus inutiles après mise à jour. Vos données personnelles Flatpak sont conservées.",
            safety_label: "À confirmer",
            safety_color: WARN_YELLOW,
        },
        "docker" => SourceHelpInfo {
            what_it_is: "Images, conteneurs arrêtés, réseaux inutilisés et cache de build Docker dans /var/lib/docker.",
            delete_impact: "`docker system prune` supprime les conteneurs arrêtés et images non utilisées (dangling). Les images retirées devront être retéléchargées ou reconstruites.",
            safety_label: "À confirmer",
            safety_color: WARN_YELLOW,
        },
        "podman" => SourceHelpInfo {
            what_it_is: "Images, conteneurs arrêtés et stockage rootless Podman (~/.local/share/containers/storage).",
            delete_impact: "`podman system prune` supprime les conteneurs arrêtés et images orphelines. Les conteneurs en cours d'exécution sont préservés.",
            safety_label: "À confirmer",
            safety_color: WARN_YELLOW,
        },
        "virtual_machines" => SourceHelpInfo {
            what_it_is: "Disques virtuels qcow2/raw pour QEMU/libvirt (souvent creux : l'espace alloué réel peut différer de la taille apparente).",
            delete_impact: "`qemu-img convert` compacte les blocs libérés dans l'image sans perdre de données, VM impérativement arrêtée (vérifiez la copie avant suppression).",
            safety_label: "À confirmer",
            safety_color: WARN_YELLOW,
        },
        "trash" => SourceHelpInfo {
            what_it_is: "Fichiers mis à la corbeille utilisateur dans ~/.local/share/Trash.",
            delete_impact: "Vide définitivement la corbeille : les fichiers supprimés ne pourront plus être restaurés facilement.",
            safety_label: "À confirmer",
            safety_color: WARN_YELLOW,
        },
        _ => SourceHelpInfo {
            what_it_is: "Poste de stockage détecté automatiquement par le catalogue Arch de hdg-disk.",
            delete_impact: "« Nettoyer » affiche la commande exacte et le gain estimé avant toute modification.",
            safety_label: "Vérification requise",
            safety_color: ACCENT_SKY,
        },
    }
}

/// Affiche la vue. Renvoie les nettoyages demandés, à simuler avant toute exécution.
pub fn draw_sources_view(
    ui: &mut egui::Ui,
    findings: &[SourceFinding],
    state: &mut SourcesViewState,
) -> Vec<CleanupRequest> {
    page_header(ui, "Sources", |ui| {
        search_input(ui, &mut state.filter_text, "Filtrer");
    });
    if findings.is_empty() {
        empty_state(
            ui,
            Icon::Sources,
            "Aucune source détectée",
            "Un scan recense les caches, journaux, conteneurs et paquets inutiles.",
        );
        return Vec::new();
    }

    let total: u64 = findings.iter().map(|f| f.allocated_bytes).sum();
    let count = findings.len().to_string();
    stats(
        ui,
        &[
            Stat::new("Espace identifié", format_bytes(total)),
            Stat::new("Sources", count),
        ],
    );
    draw_categories(ui, findings, total, state);

    let query = state.filter_text.trim().to_lowercase();
    let visible: Vec<&SourceFinding> = findings
        .iter()
        .filter(|f| {
            state.selected_category.is_none_or(|c| f.category == c)
                && (query.is_empty()
                    || f.name.to_lowercase().contains(&query)
                    || f.program.to_lowercase().contains(&query))
        })
        .collect();
    if visible.is_empty() {
        empty_state(
            ui,
            Icon::Search,
            "Aucun résultat",
            "Aucune source ne correspond à ce filtre.",
        );
        return Vec::new();
    }

    table_header(
        ui,
        &COLUMNS,
        &[
            ("Source", Align::Min),
            ("Part", Align::Min),
            ("Taille", Align::Max),
        ],
    );
    let mut requests = Vec::new();
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for finding in visible {
                draw_source(ui, finding, total, state, &mut requests);
            }
        });
    requests
}

/// Répartition par catégorie ; la légende sert de filtre.
fn draw_categories(
    ui: &mut egui::Ui,
    findings: &[SourceFinding],
    total: u64,
    state: &mut SourcesViewState,
) {
    let mut shares: Vec<(SourceCategory, u64)> = CATEGORIES
        .iter()
        .filter_map(|&category| {
            let sizes = findings.iter().filter(|f| f.category == category);
            let bytes = sizes.map(|f| f.allocated_bytes).sum();
            (bytes > 0).then_some((category, bytes))
        })
        .collect();
    shares.sort_by_key(|&(_, bytes)| std::cmp::Reverse(bytes));
    // Un nouveau scan peut faire disparaître la catégorie filtrée, et avec elle son filtre.
    if let Some(selected) = state.selected_category
        && !shares.iter().any(|&(category, _)| category == selected)
    {
        state.selected_category = None;
    }

    let segments: Vec<(&str, u64, Color32)> = shares
        .iter()
        .map(|&(category, bytes)| (category.label_fr(), bytes, category_color(category)))
        .collect();
    segmented_bar(ui, &segments);
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let all = state.selected_category.is_none();
        if filter_chip(ui, all, "Toutes", &format_bytes(total), None).clicked() {
            state.selected_category = None;
        }
        for (category, bytes) in shares {
            let selected = state.selected_category == Some(category);
            let dot = Some(category_color(category));
            let size = format_bytes(bytes);
            if filter_chip(ui, selected, category.label_fr(), &size, dot).clicked() {
                state.selected_category = (!selected).then_some(category);
            }
        }
    });
    ui.add_space(8.0);
}

fn draw_source(
    ui: &mut egui::Ui,
    finding: &SourceFinding,
    total: u64,
    state: &mut SourcesViewState,
    requests: &mut Vec<CleanupRequest>,
) {
    let expanded = state.expanded.as_deref() == Some(&finding.id);
    let share = finding.allocated_bytes as f32 / total.max(1) as f32;

    let (row, response) = table_row(ui, ROW_HEIGHT, &COLUMNS, expanded, Sense::click());
    row.cell(ui, 0, Align::Min, |ui| {
        let chevron = if expanded {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        paint_icon(ui, chevron, 10.0, TEXT_MUTED);
        status_dot(ui, category_color(finding.category));
        truncated(ui, RichText::new(&finding.name).color(TEXT_PRIMARY));
    });
    row.cell(ui, 1, Align::Min, |ui| {
        usage_bar(ui, share, 90.0, ACCENT);
        ui.label(
            mono(format!("{:.0} %", share * 100.0))
                .size(11.0)
                .color(TEXT_MUTED),
        );
    });
    row.cell(ui, 2, Align::Max, |ui| {
        ui.label(mono(format_bytes(finding.allocated_bytes)));
    });
    row.cell(ui, 3, Align::Max, |ui| {
        let targets = cleanup_requests(finding, None);
        if !targets.is_empty() && quiet_button(ui, "Nettoyer").clicked() {
            *requests = targets;
        }
    });
    if response.clicked() {
        state.expanded = (!expanded).then(|| finding.id.clone());
    }
    if expanded {
        draw_details(ui, finding, requests);
    }
}

fn draw_details(ui: &mut egui::Ui, finding: &SourceFinding, requests: &mut Vec<CleanupRequest>) {
    let help = source_help_info(&finding.id);
    let margin = Margin {
        left: DETAIL_INDENT,
        right: 0,
        top: 4,
        bottom: 14,
    };
    egui::Frame::new().inner_margin(margin).show(ui, |ui| {
        let paragraph = |ui: &mut egui::Ui, text: &str| {
            ui.scope(|ui| {
                ui.set_max_width(760.0);
                ui.add(Label::new(RichText::new(text).color(TEXT_SECONDARY)).wrap());
            });
        };
        paragraph(ui, help.what_it_is);
        paragraph(ui, help.delete_impact);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            ui.label(
                RichText::new(help.safety_label)
                    .small()
                    .color(help.safety_color),
            );
            metric(ui, "Programme", &finding.program);
            if finding.apparent_bytes != finding.allocated_bytes {
                metric(ui, "Apparent", &format_bytes(finding.apparent_bytes));
            }
        });
        if let Some(notes) = &finding.notes {
            ui.add(Label::new(RichText::new(notes).small().color(TEXT_MUTED)).wrap());
        }
        ui.add_space(6.0);

        for item in finding.items.iter().take(MAX_ITEMS) {
            let columns = &COLUMNS;
            let (row, _) = table_row(ui, ITEM_HEIGHT, columns, false, Sense::hover());
            row.cell(ui, 0, Align::Min, |ui| {
                let label = truncated(ui, RichText::new(&item.label).color(TEXT_SECONDARY));
                if let Some(path) = &item.path {
                    label.on_hover_text(path.display().to_string());
                }
            });
            row.cell(ui, 2, Align::Max, |ui| {
                ui.label(mono(format_bytes(item.allocated_bytes)).color(TEXT_SECONDARY));
            });
            row.cell(ui, 3, Align::Max, |ui| {
                // Une source d'un seul élément se nettoie depuis sa propre ligne.
                let targets = cleanup_requests(finding, item.path.as_deref());
                if finding.items.len() > 1
                    && targets.iter().any(|request| request.path.is_some())
                    && quiet_button(ui, "Nettoyer").clicked()
                {
                    *requests = targets;
                }
            });
        }
        let hidden = finding.items.len().saturating_sub(MAX_ITEMS);
        if hidden > 0 {
            ui.label(
                RichText::new(format!("et {hidden} autres"))
                    .small()
                    .color(TEXT_MUTED),
            );
        }
    });
}

/// Demandes qui nettoient `finding`, ou son seul élément `only`.
///
/// Une action système n'accepte aucun chemin ; une action sur un chemin vise chaque élément.
fn cleanup_requests(finding: &SourceFinding, only: Option<&Path>) -> Vec<CleanupRequest> {
    let Some(id) = finding
        .action_id
        .as_deref()
        .and_then(CleanupActionId::parse)
    else {
        return Vec::new();
    };
    let request = |path: Option<PathBuf>| CleanupRequest {
        action_id: id.as_str().to_string(),
        path,
        ..Default::default()
    };
    match id {
        CleanupActionId::RestartProcessInfo => Vec::new(),
        _ if !id.takes_path() => vec![request(None)],
        _ => finding
            .items
            .iter()
            .filter_map(|item| item.path.as_deref())
            .filter(|path| only.is_none_or(|only| *path == only))
            .filter(|path| {
                id != CleanupActionId::Qcow2Compact
                    || path.extension().is_some_and(|ext| ext == "qcow2")
            })
            .map(|path| request(Some(path.to_path_buf())))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_known_sources_have_dedicated_help_info() {
        const KNOWN_IDS: [&str; 16] = [
            "cargo_targets",
            "cargo_rustup_cache",
            "other_dev_caches",
            "pacman_cache",
            "aur_builds",
            "pacman_orphans",
            "systemd_journal",
            "systemd_coredump",
            "btrfs_snapshots",
            "open_deleted",
            "browsers",
            "flatpak",
            "docker",
            "podman",
            "virtual_machines",
            "trash",
        ];

        let fallback = source_help_info("unknown_test_id");
        for id in KNOWN_IDS {
            let info = source_help_info(id);
            assert!(!info.what_it_is.is_empty(), "missing description for {id}");
            assert!(!info.delete_impact.is_empty(), "missing impact for {id}");
            assert_ne!(
                info.what_it_is, fallback.what_it_is,
                "source {id} fell back to generic help"
            );
        }
    }

    fn finding(action: &str, paths: &[&str]) -> SourceFinding {
        SourceFinding {
            id: "test".into(),
            name: "Test".into(),
            program: "test".into(),
            category: SourceCategory::Dev,
            allocated_bytes: 1,
            apparent_bytes: 1,
            paths: Vec::new(),
            items: paths
                .iter()
                .map(|path| hdg_disk_sources::SourceDetailItem {
                    label: (*path).into(),
                    path: Some(path.into()),
                    allocated_bytes: 1,
                    apparent_bytes: 1,
                })
                .collect(),
            recommended_action: None,
            action_id: Some(action.into()),
            confidence: hdg_disk_core::Confidence::Certain,
            requires_root: false,
            notes: None,
        }
    }

    #[test]
    fn cleaning_a_source_covers_every_item_and_only_valid_targets() {
        let paths = |action: &str, items: &[&str], only: Option<&str>| -> Vec<Option<PathBuf>> {
            cleanup_requests(&finding(action, items), only.map(Path::new))
                .into_iter()
                .map(|request| request.path)
                .collect()
        };
        let targets = ["/a/target", "/b/target"];
        assert_eq!(
            paths("cargo_clean_project", &targets, None),
            targets.map(|path| Some(path.into()))
        );
        assert_eq!(
            paths("cargo_clean_project", &targets, Some("/b/target")),
            [Some("/b/target".into())]
        );
        assert_eq!(paths("journal_vacuum", &["/var/log/journal"], None), [None]);
        assert_eq!(
            paths("qcow2_compact", &["/vm", "/vm/a.qcow2"], None),
            [Some("/vm/a.qcow2".into())]
        );
        assert!(paths("restart_process_info", &["/x"], None).is_empty());
        assert!(paths("inconnue", &["/x"], None).is_empty());
    }
}

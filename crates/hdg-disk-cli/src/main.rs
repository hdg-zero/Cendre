//! Interface en ligne de commande `hdg-disk`.

#[macro_use]
mod output;
mod volumes;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;

use hdg_disk_core::{
    DirSummary, NodeId, ScanError, ScanOptions, ScannerBackend, export_ncdu_json, format_bar,
    format_bytes, format_optional_bytes, format_rate, format_signed_bytes, scan, scan_open_deleted,
};
use hdg_disk_helper::{HelperClient, load_observed_creators};
use hdg_disk_index::{
    HistoryStore, IndexPaths, load_attribution_cache, load_pacman_db_smart, save_pacman_cache,
};
use hdg_disk_sources::{
    ActionLog, CleanupRequest, DetectorContext, LiveIoMonitor, PacmanDb, SystemCommandRunner,
    analyze_tree, execute_action, list_catalog, run_all_detectors, simulate_action,
};

#[derive(Parser, Debug)]
#[command(
    name = "hdg-disk",
    version,
    about = "Gestionnaire de stockage pour Arch Linux : analyse, nettoyage, volumes et santé des disques",
    after_help = "Codes de sortie : 0 succès, 1 erreur, nettoyage en échec ou disque défaillant, 2 arguments invalides."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum BackendArg {
    Statx,
    Jwalk,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Scanne un répertoire ou système de fichiers
    Scan {
        /// Chemin racine à analyser
        #[arg(default_value = ".")]
        path: PathBuf,

        /// Rester sur le même système de fichiers (équivalent du -x)
        #[arg(short = 'x', long = "one-file-system", default_value_t = true, action = clap::ArgAction::Set)]
        one_file_system: bool,

        /// Nombre de threads de parcours
        #[arg(short = 't', long)]
        threads: Option<usize>,

        /// Moteur de parcours
        #[arg(long, value_enum, default_value_t = BackendArg::Statx)]
        backend: BackendArg,

        /// Ignore ce répertoire et son contenu (répétable, relatif au répertoire courant)
        #[arg(long, value_name = "CHEMIN")]
        exclude: Vec<PathBuf>,

        /// Sortie JSON : totaux et répertoires classés
        #[arg(long, conflicts_with = "json_ncdu")]
        json: bool,

        /// Exporte l'arbre au format JSON compatible ncdu sur stdout
        #[arg(long)]
        json_ncdu: bool,

        /// Sauvegarde l'instantané zstd et l'historique redb (scan complet uniquement)
        #[arg(long, conflicts_with = "exclude")]
        save: bool,

        /// Nombre maximal de répertoires affichés
        #[arg(long, default_value_t = 20)]
        top: usize,

        /// Profondeur maximale du classement des répertoires
        #[arg(long, default_value_t = 3)]
        depth: usize,
    },

    /// Affiche le tableau de bord des sources Arch détectées
    Sources {
        /// Chemin racine (pour les détections contextuelles)
        #[arg(default_value = "/")]
        path: PathBuf,

        /// Sortie JSON
        #[arg(long)]
        json: bool,
    },

    /// Attribue l'espace disque par programme (5 couches)
    Programs {
        /// Chemin racine à scanner et attribuer
        #[arg(default_value = "/")]
        path: PathBuf,

        /// Rester sur le même système de fichiers
        #[arg(short = 'x', long = "one-file-system", default_value_t = true, action = clap::ArgAction::Set)]
        one_file_system: bool,

        /// Utilise le dernier instantané en cache sans rescanner
        #[arg(long)]
        cached: bool,

        /// Nombre maximal de programmes affichés
        #[arg(long, default_value_t = 25)]
        top: usize,

        /// Sortie JSON
        #[arg(long)]
        json: bool,
    },

    /// Affiche ce qui a grossi depuis le scan précédent
    Growth {
        /// Chemin racine suivi
        #[arg(default_value = "/")]
        path: PathBuf,

        /// Nombre maximal d'entrées affichées
        #[arg(long, default_value_t = 20)]
        top: usize,

        /// Sortie JSON
        #[arg(long)]
        json: bool,
    },

    /// Rafraîchit l'index pacman local (appelé par le hook libalpm)
    RefreshPacmanIndex,

    /// Liste les fichiers supprimés encore ouverts par un processus
    OpenDeleted {
        /// Sortie JSON
        #[arg(long)]
        json: bool,
    },

    /// Simule ou exécute une action de nettoyage sûre (whitelist)
    Clean {
        /// Identifiant de l'action (voir --list)
        action: Option<String>,

        /// Liste les actions autorisées du catalogue
        #[arg(long)]
        list: bool,

        /// Simule uniquement (par défaut tant que --execute n'est pas passé)
        #[arg(long)]
        dry_run: bool,

        /// Exécute réellement l'action après affichage de la commande exacte
        #[arg(long)]
        execute: bool,

        /// Ne demande pas de confirmation interactive
        #[arg(short = 'y', long)]
        yes: bool,

        /// Chemin cible (ex: projet cargo ou dossier cache)
        #[arg(long)]
        path: Option<PathBuf>,

        /// Versions conservées par paquet (paccache_keep2 uniquement, 2 par défaut)
        #[arg(long)]
        keep: Option<u32>,

        /// Suppression définitive au lieu de la corbeille XDG
        #[arg(long)]
        permanent: bool,
    },

    /// Liste les disques et leurs volumes
    Volumes {
        /// Sortie JSON
        #[arg(long)]
        json: bool,
    },

    /// Monte un volume
    Mount {
        /// Périphérique, étiquette ou UUID
        volume: String,

        /// Monte en lecture seule
        #[arg(long)]
        read_only: bool,
    },

    /// Démonte un volume
    Unmount {
        /// Périphérique, étiquette, UUID ou point de montage
        volume: String,
    },

    /// Déverrouille un volume chiffré et monte son contenu
    ///
    /// La phrase secrète est demandée au clavier, ou lue sur l'entrée standard si elle est redirigée.
    Unlock {
        /// Périphérique ou UUID du volume chiffré
        volume: String,
    },

    /// Démonte et verrouille un volume chiffré
    Lock {
        /// Périphérique ou UUID du volume chiffré
        volume: String,
    },

    /// Libère tous les volumes d'un disque amovible, puis l'éteint
    Eject {
        /// Disque, ou l'un de ses volumes
        drive: String,
    },

    /// Affiche la santé SMART des disques
    Health {
        /// Disque, ou l'un de ses volumes (tous par défaut)
        drive: Option<String>,

        /// Relit les données du disque, quitte à le réveiller
        #[arg(long)]
        refresh: bool,

        /// Sortie JSON
        #[arg(long)]
        json: bool,
    },

    /// Affiche les débits d'écriture en direct (cgroups v2, /proc/<pid>/io, fanotify)
    Live {
        /// Intervalle en secondes entre les relevés
        #[arg(short = 'i', long, default_value_t = 2)]
        interval: u64,

        /// Nombre de relevés à effectuer (0 = continu jusqu'à Ctrl+C)
        #[arg(short = 'n', long, default_value_t = 5)]
        count: usize,
    },
}

/// Résultat de `hdg-disk scan --json`.
#[derive(Serialize)]
struct ScanSummary<'a> {
    root_path: &'a Path,
    allocated_bytes: u64,
    apparent_bytes: u64,
    duration_ms: u64,
    total_inodes: u64,
    hardlinks_deduped: u64,
    errors: &'a [ScanError],
    directories: Vec<DirSummary>,
}

/// Le scanner compare des chemins canoniques ; un chemin inexistant est une faute de frappe.
fn resolve_excludes(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    paths
        .iter()
        .map(|path| {
            std::fs::canonicalize(path)
                .with_context(|| format!("--exclude {} introuvable", path.display()))
        })
        .collect()
}

/// Termine sans bruit quand le lecteur ferme le tube (`hdg-disk … | head`), au lieu de paniquer.
fn restore_default_sigpipe() {
    // SAFETY : appelé au début de `main`, avant tout autre thread ; SIG_DFL n'installe aucun code.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            err!("Erreur : {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    restore_default_sigpipe();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let idx_paths = IndexPaths::default_user();

    match cli.command {
        Commands::Scan {
            path,
            one_file_system,
            threads,
            backend,
            exclude,
            json,
            json_ncdu,
            save,
            top,
            depth,
        } => {
            let mut opts = ScanOptions::new(path);
            opts.one_file_system = one_file_system;
            opts.exclude_paths = resolve_excludes(&exclude)?;
            if let Some(t) = threads {
                opts.threads = t;
            }
            opts.backend = match backend {
                BackendArg::Statx => ScannerBackend::Statx,
                BackendArg::Jwalk => ScannerBackend::Jwalk,
            };

            let mut tree = scan(&opts, None)?;
            if save {
                let pacman = load_pacman_db_smart(&idx_paths);
                let (_, report) = analyze_tree(&mut tree, &pacman, &load_observed_creators());
                idx_paths.save_scan(&tree, &report)?;
            }

            if json_ncdu {
                let stdout = std::io::stdout();
                export_ncdu_json(&tree, stdout.lock())?;
                return Ok(());
            }

            let root = tree.get(NodeId::ROOT).expect("racine présente");
            if json {
                let summary = ScanSummary {
                    root_path: &tree.root_path,
                    allocated_bytes: root.allocated_bytes,
                    apparent_bytes: root.apparent_bytes,
                    duration_ms: tree.scan_duration_ms,
                    total_inodes: tree.total_inodes,
                    hardlinks_deduped: tree.hardlinks_deduped,
                    errors: &tree.errors,
                    directories: tree.top_directories(depth, top),
                };
                println!("{}", serde_json::to_string_pretty(&summary)?);
                return Ok(());
            }
            out!(
                "hdg-disk — {} ({} en {} ms | {} inodes, {} liens durs dédupliqués, {} erreurs)",
                tree.root_path.display(),
                format_bytes(root.allocated_bytes),
                tree.scan_duration_ms,
                tree.total_inodes,
                tree.hardlinks_deduped,
                tree.errors.len(),
            );
            out!(
                "Alloué : {} | Apparent : {}\n",
                format_bytes(root.allocated_bytes),
                format_bytes(root.apparent_bytes),
            );

            let dirs = tree.top_directories(depth, top);
            let total = root.allocated_bytes.max(1) as f64;
            out!(
                "{:<12} {:<12} {:<6} {:<20} Chemin",
                "Alloué",
                "Apparent",
                "Part",
                "Barre"
            );
            for d in dirs {
                let ratio = d.allocated_bytes as f64 / total;
                out!(
                    "{:<12} {:<12} {:>5.1}% {} {}",
                    format_bytes(d.allocated_bytes),
                    format_bytes(d.apparent_bytes),
                    ratio * 100.0,
                    format_bar(ratio, 18),
                    d.path
                );
            }
        }
        Commands::Sources { path, json } => {
            let pacman = load_pacman_db_smart(&idx_paths);
            let runner = SystemCommandRunner::default();
            let ctx = DetectorContext::system(path, &pacman, None, &runner);
            let findings = run_all_detectors(&ctx);

            if json {
                println!("{}", serde_json::to_string_pretty(&findings)?);
                return Ok(());
            }

            let total: u64 = findings.iter().map(|f| f.allocated_bytes).sum();
            out!(
                "Sources Arch détectées : {} ({} au total)\n",
                findings.len(),
                format_bytes(total)
            );
            out!(
                "{:<12} {:<14} {:<34} Action",
                "Alloué",
                "Catégorie",
                "Source"
            );
            for f in &findings {
                out!(
                    "{:<12} {:<14} {:<34} {}",
                    format_bytes(f.allocated_bytes),
                    f.category.label_fr(),
                    f.name,
                    f.recommended_action.as_deref().unwrap_or("-"),
                );
            }
        }
        Commands::Programs {
            path,
            one_file_system,
            cached,
            top,
            json,
        } => {
            let canonical = std::fs::canonicalize(&path).unwrap_or(path);
            let attr_cache_path = idx_paths.attribution_path_for(&canonical);
            let report = if cached && attr_cache_path.exists() {
                load_attribution_cache(&attr_cache_path)
                    .context("lecture du cache d'attribution")?
            } else if cached {
                bail!(
                    "aucun instantané en cache pour {0} : exécutez `hdg-disk scan {0} --save`",
                    canonical.display()
                );
            } else {
                let mut opts = ScanOptions::new(canonical.clone());
                opts.one_file_system = one_file_system;
                let mut tree = scan(&opts, None)?;
                let pacman = load_pacman_db_smart(&idx_paths);
                analyze_tree(&mut tree, &pacman, &load_observed_creators()).1
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }

            out!(
                "Attribution par programme — {} ({} alloués | {} orphelins)\n",
                canonical.display(),
                format_bytes(report.total_allocated_bytes),
                format_bytes(report.orphan_bytes),
            );
            out!(
                "{:<12} {:<7} {:<20} {:<10} Programme",
                "Alloué",
                "Part",
                "Couche",
                "Confiance"
            );
            let total = report.total_allocated_bytes.max(1) as f64;
            for p in report.programs.iter().take(top) {
                let pct = p.allocated_bytes as f64 / total * 100.0;
                out!(
                    "{:<12} {:>5.1}%  {:<20} {:<10} {}",
                    format_bytes(p.allocated_bytes),
                    pct,
                    p.layer.label_fr(),
                    p.confidence.label_fr(),
                    p.name
                );
            }
            if report.orphan_bytes > 0 {
                let pct = report.orphan_bytes as f64 / total * 100.0;
                out!(
                    "{:<12} {:>5.1}%  {:<20} {:<10} Orphelin",
                    format_bytes(report.orphan_bytes),
                    pct,
                    "Orphelin",
                    "Orphelin",
                );
            }
        }
        Commands::Growth { path, top, json } => {
            let canonical = std::fs::canonicalize(&path).unwrap_or(path);
            let history = HistoryStore::open(&idx_paths.history_db_path)?;
            let Some((old, new, summary)) = history.growth_since_previous(&canonical)? else {
                bail!(
                    "historique insuffisant pour {} : au moins 2 `hdg-disk scan --save` requis",
                    canonical.display()
                );
            };

            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
                return Ok(());
            }

            out!(
                "Croissance sur {} : scan #{} -> #{} ({})\n",
                canonical.display(),
                old.scan_id,
                new.scan_id,
                format_signed_bytes(summary.dir_diff.total_delta_allocated),
            );
            out!("Par programme :");
            for od in summary.owner_diffs.iter().take(top) {
                out!(
                    "  {:<28} {:<20} {:>12} (maintenant {})",
                    od.owner,
                    od.layer.label_fr(),
                    format_signed_bytes(od.delta_allocated),
                    format_bytes(od.new_allocated),
                );
            }
            out!("\nPar répertoire :");
            for dd in summary.dir_diff.entries.iter().take(top) {
                out!(
                    "  {:>12}  {} (maintenant {})",
                    format_signed_bytes(dd.delta_allocated),
                    dd.path,
                    format_bytes(dd.new_allocated),
                );
            }
        }
        Commands::RefreshPacmanIndex => {
            let db = PacmanDb::load_default();
            let target = if unsafe { libc::geteuid() } == 0 {
                &idx_paths.system_pacman_cache_path
            } else {
                &idx_paths.pacman_cache_path
            };
            save_pacman_cache(&db, target)?;
            out!(
                "Index pacman rafraîchi ({}) : {} paquets, {} chemins, {} orphelins.",
                target.display(),
                db.packages.len(),
                db.path_to_pkg.len(),
                db.find_orphans().len()
            );
        }
        Commands::OpenDeleted { json } => {
            let report = scan_open_deleted();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
                return Ok(());
            }
            out!(
                "Fichiers supprimés encore ouverts : {} ({}, {} PIDs illisibles sans root)",
                report.files.len(),
                format_bytes(report.total_allocated_bytes),
                report.unreadable_pids
            );
            for f in report.files.iter().take(30) {
                out!(
                    "  PID {:<7} {:<16} {:<10} {}",
                    f.pid,
                    f.comm,
                    format_bytes(f.allocated_bytes),
                    f.path
                );
            }
        }
        Commands::Clean {
            action,
            list,
            dry_run,
            execute,
            yes,
            path,
            keep,
            permanent,
        } => {
            if list || action.is_none() {
                out!(
                    "{:<24} {:<12} {:<10} {:<6} Description",
                    "Action",
                    "Niveau",
                    "Réversible",
                    "Root"
                );
                for spec in list_catalog() {
                    out!(
                        "{:<24} {:<12} {:<10} {:<6} {}",
                        spec.id_str,
                        spec.safety.label_fr(),
                        if spec.reversible { "Oui" } else { "Non" },
                        if spec.requires_root { "Oui" } else { "Non" },
                        spec.description
                    );
                }
                return Ok(());
            }

            let action_id = action.expect("vérifié ci-dessus");
            let req = CleanupRequest {
                action_id,
                path,
                keep_count: keep,
                permanent,
            };
            let pacman = load_pacman_db_smart(&idx_paths);
            let sim = simulate_action(&req, &pacman)?;

            out!("Action   : {} [{}]", sim.title, sim.safety.label_fr());
            out!("Commande : {}", sim.exact_command);
            out!(
                "{} : {} | Réversible : {} | Root requis : {}",
                if sim.moves_to_trash {
                    "Récupérable au vidage"
                } else {
                    "Gain est."
                },
                format_optional_bytes(sim.estimated_bytes),
                if sim.reversible { "Oui" } else { "Non" },
                if sim.requires_root { "Oui" } else { "Non" },
            );
            if !sim.details.trim().is_empty() {
                out!("Détails  :\n{}", sim.details.trim());
            }
            if let Some(warn) = &sim.active_process_warning {
                out!("ALERTE   : {warn}");
            }

            if dry_run || !execute {
                out!("\n(Simulation uniquement — ajoutez `--execute` pour appliquer)");
                return Ok(());
            }

            if !yes {
                use std::io::Write;
                print!("\nConfirmer l'exécution ? [o/N] ");
                std::io::stdout().flush()?;
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                let a = answer.trim().to_lowercase();
                if a != "o" && a != "oui" && a != "y" && a != "yes" {
                    out!("Annulé.");
                    return Ok(());
                }
            }

            let res = if sim.requires_root && unsafe { libc::geteuid() } != 0 {
                let client = HelperClient::connect(false)?;
                client.execute(&req)?
            } else {
                let log = ActionLog::default_user();
                execute_action(&req, &pacman, &log)?
            };

            out!(
                "\nRésultat : {} (espace libéré : {})\n{}",
                if res.success { "Succès" } else { "Échec" },
                format_optional_bytes(res.bytes_freed),
                res.message
            );
            if let Some(warning) = &res.audit_warning {
                err!("ALERTE   : {warning}");
            }
            if !res.success {
                std::process::exit(1);
            }
        }
        Commands::Volumes { json } => volumes::list(json)?,
        Commands::Mount { volume, read_only } => volumes::mount(&volume, read_only)?,
        Commands::Unmount { volume } => volumes::unmount(&volume)?,
        Commands::Unlock { volume } => volumes::unlock(&volume)?,
        Commands::Lock { volume } => volumes::lock(&volume)?,
        Commands::Eject { drive } => volumes::eject(&drive)?,
        Commands::Health {
            drive,
            refresh,
            json,
        } => volumes::health(drive.as_deref(), refresh, json)?,
        Commands::Live { interval, count } => {
            let mut monitor = LiveIoMonitor::new();
            let _ = monitor.sample();
            let helper = HelperClient::connect(false).ok();
            let mut last_seq = 0u64;

            let iterations = if count == 0 { usize::MAX } else { count };
            for i in 0..iterations {
                std::thread::sleep(std::time::Duration::from_secs(interval.max(1)));
                let snap = monitor.sample();
                out!(
                    "=== Relevé #{} (cgroups: {}, procs: {}, illisibles: {}) ===",
                    i + 1,
                    snap.cgroups.len(),
                    snap.procs.len(),
                    snap.unreadable_procs
                );
                out!("Top applications (cgroups v2) :");
                for cg in snap.cgroups.iter().take(8) {
                    out!(
                        "  {:<24} W: {:<12} R: {:<12} (cumul W: {})",
                        cg.name,
                        format_rate(cg.write_bytes_per_sec),
                        format_rate(cg.read_bytes_per_sec),
                        format_bytes(cg.write_bytes_total),
                    );
                }
                out!("Top processus (/proc/<pid>/io) :");
                for pr in snap.procs.iter().take(8) {
                    out!(
                        "  PID {:<7} {:<16} W: {:<12} R: {:<12}",
                        pr.pid,
                        pr.comm,
                        format_rate(pr.write_bytes_per_sec),
                        format_rate(pr.read_bytes_per_sec),
                    );
                }
                if let Some(ref client) = helper
                    && let Ok(events) = client.recent_fanotify_events(last_seq)
                    && let Some(last) = events.last()
                {
                    last_seq = last.seq;
                    out!("Événements fanotify récents :");
                    for ev in events.iter().rev().take(10).rev() {
                        out!("  [{}] {} ({}) -> {}", ev.kind, ev.comm, ev.owner, ev.path);
                    }
                }
                out!();
            }
        }
    }

    Ok(())
}

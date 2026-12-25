//! Plan d'exécution typé : la simulation l'affiche, l'exécution le lance.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use hdg_disk_core::{format_bytes, home_dir, parse_size};

use super::CleanupRequest;
use super::catalog::CleanupActionId;
use super::protect::{active_warning_for_path, is_protected_path};
use super::trash::{empty_trash, home_trash_dir, move_to_xdg_trash, remove_any};
use crate::command::{CommandOutput, CommandRunner, PARSABLE_LOCALE, SystemCommandRunner};
use crate::detectors::measure_dir_fs;
use crate::pacman::PacmanDb;

const PACMAN_CACHE_DIR: &str = "/var/cache/pacman/pkg";
const JOURNAL_DIR: &str = "/var/log/journal";
const COREDUMP_DIR: &str = "/var/lib/systemd/coredump";
const COREDUMP_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const JOURNAL_MAX_BYTES: u64 = 500 * 1024 * 1024;
const PACCACHE_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_PACKAGE_VERSIONS: u32 = 2;

/// Commande externe et ses arguments, sans interprétation par un shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CommandSpec {
    program: &'static str,
    args: Vec<OsString>,
}

impl CommandSpec {
    fn new<I, S>(program: &'static str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    fn run(&self) -> Result<(bool, String)> {
        // Sans entrée standard, un outil qui poserait une question échoue au lieu de bloquer.
        let out = Command::new(self.program)
            .args(&self.args)
            .env("LC_ALL", PARSABLE_LOCALE)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("impossible d'exécuter {}", self.program))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let message = format!("{}\n{}", stdout.trim(), stderr.trim());
        Ok((out.status.success(), message.trim().to_string()))
    }
}

impl fmt::Display for CommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.program)?;
        for arg in &self.args {
            write!(f, " {}", shell_quote(arg))?;
        }
        Ok(())
    }
}

/// Opération unique affichée en simulation puis exécutée à l'identique.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Operation {
    /// Commandes enchaînées, arrêtées au premier échec.
    Commands(Vec<CommandSpec>),
    MoveToTrash(PathBuf),
    Delete(PathBuf),
    EmptyTrash(PathBuf),
    PurgeCoredumps,
    /// Rien à lancer : le message explique pourquoi.
    Nothing(&'static str),
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Commands(commands) => {
                for (idx, command) in commands.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(" && ")?;
                    }
                    write!(f, "{command}")?;
                }
                Ok(())
            }
            Self::MoveToTrash(path) => write!(f, "corbeille-xdg {}", shell_quote(path)),
            Self::Delete(path) => write!(f, "rm -rf {}", shell_quote(path)),
            Self::EmptyTrash(trash) => {
                let trash = shell_quote(trash);
                write!(f, "rm -rf {trash}/files/* {trash}/info/*")
            }
            Self::PurgeCoredumps => {
                write!(
                    f,
                    "find {COREDUMP_DIR} -maxdepth 1 -type f -mtime +7 -delete"
                )
            }
            Self::Nothing(message) => write!(f, "aucune commande ({message})"),
        }
    }
}

/// Résultat brut d'un plan exécuté.
pub(super) struct Outcome {
    pub success: bool,
    /// `None` quand l'espace libéré n'a pas pu être mesuré.
    pub bytes_freed: Option<u64>,
    pub message: String,
}

/// Plan validé d'une demande de nettoyage.
pub(super) struct ActionPlan {
    id: CleanupActionId,
    pub operation: Operation,
    /// Répertoire mesuré avant et après pour connaître l'espace libéré.
    measured: Option<PathBuf>,
    /// Taille connue d'avance quand aucun répertoire ne peut être mesuré.
    known_size: Option<u64>,
    details: String,
    /// Raison qui interdit l'exécution : outil manquant ou programme ouvert.
    pub blocker: Option<String>,
}

impl ActionPlan {
    /// Valide la demande et construit l'opération. Ne modifie rien.
    pub fn build(id: CleanupActionId, req: &CleanupRequest, pacman: &PacmanDb) -> Result<Self> {
        if req.keep_count.is_some() && id != CleanupActionId::PaccacheKeep2 {
            bail!(
                "le nombre d'éléments à conserver ne s'applique pas à {}",
                id.as_str()
            );
        }
        let target = if id.takes_path() {
            let path = req
                .path
                .as_deref()
                .with_context(|| format!("un chemin cible est requis pour {}", id.as_str()))?;
            if is_protected_path(path, pacman) {
                bail!("chemin protégé par hdg-disk : {}", path.display());
            }
            Some(path)
        } else {
            None
        };

        let mut plan = Self::describe(id, req, target, pacman)?;
        plan.blocker = plan
            .missing_tool()
            .or_else(|| target.and_then(active_warning_for_path));
        Ok(plan)
    }

    fn describe(
        id: CleanupActionId,
        req: &CleanupRequest,
        target: Option<&Path>,
        pacman: &PacmanDb,
    ) -> Result<Self> {
        let commands = |list: Vec<CommandSpec>| Operation::Commands(list);
        let single = |program, args: &[&str]| {
            Operation::Commands(vec![CommandSpec::new(program, args.iter().copied())])
        };
        let target_path = || target.map(Path::to_path_buf).unwrap_or_default();

        let (operation, measured, details): (Operation, Option<PathBuf>, String) = match id {
            CleanupActionId::PaccacheKeep2 => {
                let keep = req.keep_count.unwrap_or(DEFAULT_PACKAGE_VERSIONS);
                if keep == 0 {
                    bail!("au moins une version de chaque paquet doit être conservée");
                }
                (
                    commands(vec![
                        CommandSpec::new("paccache", [format!("-rk{keep}")]),
                        CommandSpec::new("paccache", ["-ruk0"]),
                    ]),
                    Some(PACMAN_CACHE_DIR.into()),
                    format!(
                        "Conserve {keep} version(s) par paquet installé et purge les paquets désinstallés"
                    ),
                )
            }
            CleanupActionId::AurCachePurge => {
                let (operation, cache) = if tool_in_path("paru") {
                    (single("paru", &["-Sccd", "--noconfirm"]), ".cache/paru")
                } else {
                    (single("yay", &["-Sc", "--noconfirm"]), ".cache/yay")
                };
                (
                    operation,
                    Some(home_dir().join(cache)),
                    "Purge du cache de builds AUR".into(),
                )
            }
            CleanupActionId::JournalVacuum => (
                single("journalctl", &["--vacuum-size=500M"]),
                Some(JOURNAL_DIR.into()),
                "Conserve les 500 Mio les plus récents".into(),
            ),
            CleanupActionId::CoredumpClean => (
                Operation::PurgeCoredumps,
                Some(COREDUMP_DIR.into()),
                "Suppression des coredumps de plus de 7 jours".into(),
            ),
            CleanupActionId::CargoCleanProject => {
                let path = target_path();
                let project = match path.parent() {
                    Some(parent) if path.ends_with("target") => parent,
                    _ => &path,
                };
                let manifest = project.join("Cargo.toml");
                (
                    commands(vec![CommandSpec::new(
                        "cargo",
                        [
                            OsString::from("clean"),
                            "--manifest-path".into(),
                            manifest.into(),
                        ],
                    )]),
                    Some(path),
                    "Supprime les artefacts de compilation du projet".into(),
                )
            }
            CleanupActionId::CargoGc => (
                single("cargo-cache", &["cache", "-a"]),
                Some(home_dir().join(".cargo/registry")),
                "Nettoyage du cache Cargo".into(),
            ),
            CleanupActionId::UserCacheTrash | CleanupActionId::MoveToTrash => {
                let path = target_path();
                let (operation, details) = if req.permanent {
                    (Operation::Delete(path), "Suppression sans retour possible")
                } else {
                    (
                        Operation::MoveToTrash(path),
                        "L'espace n'est récupéré qu'au vidage de la corbeille",
                    )
                };
                (
                    operation,
                    target.map(Path::to_path_buf),
                    details.to_string(),
                )
            }
            CleanupActionId::FlatpakUnused => (
                single("flatpak", &["uninstall", "--unused", "-y"]),
                None,
                "Supprime les runtimes Flatpak orphelins".into(),
            ),
            CleanupActionId::DockerPrune => (
                single("docker", &["system", "prune", "-f"]),
                None,
                "Supprime conteneurs arrêtés, réseaux et images dangling".into(),
            ),
            CleanupActionId::PodmanPrune => (
                single("podman", &["system", "prune", "-f"]),
                None,
                "Supprime conteneurs arrêtés et images inutilisées Podman".into(),
            ),
            CleanupActionId::PacmanOrphansRemove => {
                let orphans = pacman.find_orphans();
                let operation = if orphans.is_empty() {
                    Operation::Nothing("aucun paquet orphelin")
                } else {
                    let names = orphans.iter().map(|p| p.name.as_str());
                    commands(vec![CommandSpec::new(
                        "pacman",
                        ["-Rns", "--noconfirm"].into_iter().chain(names),
                    )])
                };
                return Ok(Self {
                    id,
                    operation,
                    measured: None,
                    known_size: Some(orphans.iter().map(|p| p.installed_size).sum()),
                    details: format!(
                        "{} paquet(s) requis par aucun autre, même optionnellement",
                        orphans.len()
                    ),
                    blocker: None,
                });
            }
            CleanupActionId::SnapperDeleteOld => (
                single("snapper", &["cleanup", "number"]),
                None,
                "Nombre conservé : NUMBER_LIMIT de la configuration snapper".into(),
            ),
            CleanupActionId::Qcow2Compact => {
                let source = target_path();
                let compact = source.with_extension("compact.qcow2");
                if fs::symlink_metadata(&compact).is_ok() {
                    bail!("{} existe déjà", compact.display());
                }
                (
                    commands(vec![CommandSpec::new(
                        "qemu-img",
                        [
                            OsString::from("convert"),
                            "-O".into(),
                            "qcow2".into(),
                            "-c".into(),
                            source.into(),
                            compact.into(),
                        ],
                    )]),
                    None,
                    "Vérifiez que la VM est arrêtée ; l'original reste intact".into(),
                )
            }
            CleanupActionId::TrashEmpty => {
                let trash = home_trash_dir();
                (
                    Operation::EmptyTrash(trash.clone()),
                    Some(trash),
                    "Vidage définitif de la corbeille personnelle".into(),
                )
            }
            CleanupActionId::RestartProcessInfo => (
                Operation::Nothing("redémarrez le programme concerné"),
                None,
                "L'espace sera libéré à la fermeture du descripteur".into(),
            ),
        };

        Ok(Self {
            id,
            operation,
            measured,
            known_size: None,
            details,
            blocker: None,
        })
    }

    fn missing_tool(&self) -> Option<String> {
        let Operation::Commands(commands) = &self.operation else {
            return None;
        };
        let program = commands
            .iter()
            .map(|c| c.program)
            .find(|program| !tool_in_path(program))?;
        Some(format!(
            "Outil '{program}' introuvable{}",
            install_hint(program)
        ))
    }

    /// Espace que l'opération devrait traiter, ou `None` s'il ne peut pas être établi.
    pub fn estimate(&self) -> Option<u64> {
        if self.blocker.is_some() {
            return None;
        }
        match (self.id, &self.operation) {
            (CleanupActionId::PaccacheKeep2, Operation::Commands(commands)) => {
                paccache_candidates_size(commands)
            }
            (CleanupActionId::JournalVacuum, _) => {
                allocated_size(Path::new(JOURNAL_DIR)).map(|s| s.saturating_sub(JOURNAL_MAX_BYTES))
            }
            (CleanupActionId::CoredumpClean, _) => {
                let old = files_older_than(Path::new(COREDUMP_DIR), COREDUMP_MAX_AGE).ok()?;
                old.iter().map(|path| allocated_size(path)).sum()
            }
            // Ces outils ne purgent qu'une partie du répertoire mesuré, sans l'annoncer.
            (CleanupActionId::CargoGc, _) => None,
            (CleanupActionId::AurCachePurge, Operation::Commands(commands))
                if commands[0].program == "yay" =>
            {
                None
            }
            _ => self
                .known_size
                .or_else(|| self.measured.as_deref().and_then(allocated_size)),
        }
    }

    pub fn moves_to_trash(&self) -> bool {
        matches!(self.operation, Operation::MoveToTrash(_))
    }

    /// Détails affichés en simulation, complétés par le mode à blanc de l'outil s'il existe.
    pub fn details(&self) -> String {
        let Operation::Commands(commands) = &self.operation else {
            return self.details.clone();
        };
        let preview = match (self.id, commands.first()) {
            _ if self.blocker.is_some() => None,
            (CleanupActionId::PaccacheKeep2, Some(command)) => {
                let keep = command.args[0].to_string_lossy().replacen("-r", "-d", 1);
                Some(CommandSpec::new("paccache", [keep]))
            }
            (CleanupActionId::CargoCleanProject, Some(command)) => {
                let mut dry_run = command.clone();
                dry_run.args.push("--dry-run".into());
                Some(dry_run)
            }
            _ => None,
        };
        match preview.map(|command| command.run()) {
            Some(Ok((_, output))) if !output.is_empty() => format!("{}\n{output}", self.details),
            Some(Err(err)) => format!("{}\nSimulation impossible : {err:#}", self.details),
            _ => self.details.clone(),
        }
    }

    /// Exécute l'opération, sauf si une raison l'interdit.
    pub fn run(&self) -> Result<Outcome> {
        if let Some(blocker) = &self.blocker {
            bail!("{blocker}");
        }
        let before = self.measured.as_deref().and_then(allocated_size);
        let (success, message) = self.run_operation()?;
        let bytes_freed = match self.id {
            _ if self.moves_to_trash() => Some(0),
            CleanupActionId::Qcow2Compact | CleanupActionId::RestartProcessInfo => Some(0),
            CleanupActionId::DockerPrune | CleanupActionId::PodmanPrune => {
                parse_reclaimed_space(&message)
            }
            _ => match (before, &self.measured) {
                (Some(before), Some(dir)) => {
                    allocated_size(dir).map(|after| before.saturating_sub(after))
                }
                _ => self.known_size.filter(|_| success),
            },
        };
        let message = match before {
            Some(size) if self.moves_to_trash() => {
                format!("{message} ({} récupérables au vidage)", format_bytes(size))
            }
            _ => message,
        };
        Ok(Outcome {
            success,
            bytes_freed,
            message,
        })
    }

    fn run_operation(&self) -> Result<(bool, String)> {
        let message = match &self.operation {
            Operation::Commands(commands) => return run_all(commands),
            Operation::MoveToTrash(path) => {
                let trashed = move_to_xdg_trash(path)?;
                format!("Déplacé vers la corbeille : {}", trashed.display())
            }
            Operation::Delete(path) => {
                remove_any(path)?;
                format!("Supprimé définitivement : {}", path.display())
            }
            Operation::EmptyTrash(trash) => {
                empty_trash(trash)?;
                "Corbeille vidée".into()
            }
            Operation::PurgeCoredumps => {
                let removed = purge_older_than(Path::new(COREDUMP_DIR), COREDUMP_MAX_AGE)?;
                format!("{removed} coredump(s) de plus de 7 jours supprimé(s)")
            }
            Operation::Nothing(message) => (*message).to_string(),
        };
        Ok((true, message))
    }
}

/// Lance les commandes dans l'ordre et s'arrête au premier échec.
fn run_all(commands: &[CommandSpec]) -> Result<(bool, String)> {
    let mut messages = Vec::new();
    for command in commands {
        let (success, message) = command.run()?;
        messages.push(message);
        if !success {
            return Ok((false, messages.join("\n").trim().to_string()));
        }
    }
    Ok((true, messages.join("\n").trim().to_string()))
}

/// Supprime les fichiers réguliers de `dir` plus vieux que `max_age` ; retourne leur nombre.
fn purge_older_than(dir: &Path, max_age: Duration) -> Result<usize> {
    let old = files_older_than(dir, max_age)?;
    for path in &old {
        remove_any(path)?;
    }
    Ok(old.len())
}

fn files_older_than(dir: &Path, max_age: Duration) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("lecture de {}", dir.display())),
    };
    let cutoff = SystemTime::now() - max_age;
    let mut old = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_file() && meta.modified()? < cutoff {
            old.push(path);
        }
    }
    Ok(old)
}

/// Taille allouée de `path`, ou `None` si une partie est illisible.
fn allocated_size(path: &Path) -> Option<u64> {
    let (allocated, _, denied) = measure_dir_fs(path);
    (!denied).then_some(allocated)
}

/// Taille réelle des paquets que `commands` supprimeraient, obtenue par leur mode à blanc.
fn paccache_candidates_size(commands: &[CommandSpec]) -> Option<u64> {
    let runner = SystemCommandRunner::with_timeout(PACCACHE_TIMEOUT);
    let mut candidates = HashSet::new();
    for command in commands {
        let removal = command.args[0].to_str()?;
        let out = runner
            .run(command.program, &[&removal.replacen("-r", "-dvv", 1)])
            .ok()
            .filter(CommandOutput::success)?;
        candidates.extend(parse_paccache_candidates(&out.stdout));
    }
    candidates.iter().map(|path| allocated_size(path)).sum()
}

/// Chemins listés par `paccache -dvv`, un par ligne.
fn parse_paccache_candidates(output: &str) -> impl Iterator<Item = PathBuf> {
    output
        .lines()
        .filter(|line| line.starts_with('/'))
        .map(PathBuf::from)
}

/// Lit `Total reclaimed space: 1.2GB`, dernière ligne de `docker|podman system prune`.
fn parse_reclaimed_space(output: &str) -> Option<u64> {
    output
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("Total reclaimed space:"))
        .and_then(|size| parse_size(size.trim()))
}

fn tool_in_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

fn install_hint(program: &str) -> &'static str {
    match program {
        "paccache" => " : installez le paquet 'pacman-contrib' (sudo pacman -S pacman-contrib)",
        "snapper" => " : installez le paquet 'snapper' (sudo pacman -S snapper)",
        "docker" => " : installez le paquet 'docker' (sudo pacman -S docker)",
        "podman" => " : installez le paquet 'podman' (sudo pacman -S podman)",
        "flatpak" => " : installez le paquet 'flatpak' (sudo pacman -S flatpak)",
        "qemu-img" => " : installez le paquet 'qemu-img' (sudo pacman -S qemu-img)",
        "cargo-cache" => {
            " : Cargo purge lui-même son cache depuis la version 1.88. Pour une purge manuelle : cargo install cargo-cache"
        }
        _ => " dans PATH",
    }
}

/// Protège un argument affiché pour qu'il puisse être copié dans un shell.
fn shell_quote(arg: impl AsRef<OsStr>) -> String {
    let text = arg.as_ref().to_string_lossy();
    let is_safe = |c: char| c.is_alphanumeric() || "-_./=:,+@%".contains(c);
    if !text.is_empty() && text.chars().all(is_safe) {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(req: &CleanupRequest) -> Result<ActionPlan> {
        let id = CleanupActionId::parse(&req.action_id).unwrap();
        ActionPlan::build(id, req, &PacmanDb::default())
    }

    #[test]
    fn keep_count_drives_paccache_and_is_rejected_elsewhere() {
        let mut req = CleanupRequest {
            action_id: "paccache_keep2".into(),
            keep_count: Some(3),
            ..Default::default()
        };
        let plan = build(&req).unwrap();
        assert_eq!(
            plan.operation.to_string(),
            "paccache -rk3 && paccache -ruk0"
        );

        req.keep_count = Some(0);
        assert!(build(&req).is_err());

        req.action_id = "snapper_delete_old".into();
        req.keep_count = Some(5);
        assert!(build(&req).is_err());
        req.keep_count = None;
        assert_eq!(
            build(&req).unwrap().operation.to_string(),
            "snapper cleanup number"
        );
    }

    #[test]
    fn path_actions_require_a_target() {
        for action in ["move_to_trash", "cargo_clean_project", "qcow2_compact"] {
            let req = CleanupRequest {
                action_id: action.into(),
                ..Default::default()
            };
            assert!(build(&req).is_err(), "{action} sans chemin");
        }
    }

    #[test]
    fn commands_stop_at_first_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("lancé");
        let commands = [
            CommandSpec::new("false", [""; 0]),
            CommandSpec::new("touch", [&marker]),
        ];
        assert!(!run_all(&commands).unwrap().0);
        assert!(!marker.exists());
    }

    #[test]
    fn purge_keeps_recent_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, recent) = (tmp.path().join("old"), tmp.path().join("recent"));
        fs::write(&old, b"x").unwrap();
        fs::write(&recent, b"x").unwrap();
        let past = SystemTime::now() - 2 * COREDUMP_MAX_AGE;
        fs::File::open(&old).unwrap().set_modified(past).unwrap();

        assert_eq!(purge_older_than(tmp.path(), COREDUMP_MAX_AGE).unwrap(), 1);
        assert!(!old.exists() && recent.exists());
    }

    #[test]
    fn tool_outputs_are_parsed() {
        let docker = "Deleted Images:\nsha256:ab\n\nTotal reclaimed space: 1.5GB";
        assert_eq!(parse_reclaimed_space(docker), Some(1_500_000_000));
        assert_eq!(parse_reclaimed_space("Total reclaimed space: 0B"), Some(0));
        assert_eq!(parse_reclaimed_space("erreur"), None);

        let paccache = "==> Candidate packages:\n/c/a-1-1-any.pkg.tar.zst\n/c/a-2-1-any.pkg.tar.zst\n\n==> finished dry run: 2 candidates";
        assert_eq!(parse_paccache_candidates(paccache).count(), 2);
    }

    #[test]
    fn displayed_arguments_are_shell_safe() {
        let op = Operation::Delete("/tmp/l'été; ls".into());
        assert_eq!(op.to_string(), r"rm -rf '/tmp/l'\''été; ls'");
    }
}

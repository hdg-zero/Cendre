//! Exécution de commandes externes en lecture, avec délai maximal.

use std::fmt;
use std::io::{ErrorKind, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
/// Messages en anglais, donc analysables, sans perdre les noms de fichiers en UTF-8.
pub(crate) const PARSABLE_LOCALE: &str = "C.UTF-8";
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Sortie d'une commande externe terminée.
#[derive(Debug, Clone, Default)]
pub struct CommandOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status_code == 0
    }
}

/// Raison pour laquelle une commande n'a rendu aucune sortie exploitable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    NotFound,
    TimedOut(Duration),
    Failed(String),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("commande introuvable"),
            Self::TimedOut(limit) => write!(f, "délai de {} s dépassé", limit.as_secs()),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for CommandError {}

/// Exécuteur de commandes externes injectable pour les tests.
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, CommandError>;
}

/// Exécution réelle, en locale neutre pour que la sortie reste analysable.
#[derive(Debug, Clone, Copy)]
pub struct SystemCommandRunner {
    timeout: Duration,
}

impl SystemCommandRunner {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl Default for SystemCommandRunner {
    fn default() -> Self {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }
}

impl CommandRunner for SystemCommandRunner {
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput, CommandError> {
        let mut child = Command::new(program)
            .args(args)
            .env("LC_ALL", PARSABLE_LOCALE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| match err.kind() {
                ErrorKind::NotFound => CommandError::NotFound,
                _ => CommandError::Failed(err.to_string()),
            })?;
        let stdout = read_in_background(child.stdout.take());
        let stderr = read_in_background(child.stderr.take());

        let deadline = Instant::now() + self.timeout;
        let timed_out = CommandError::TimedOut(self.timeout);
        let Some(status) = wait_until(&mut child, deadline)? else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(timed_out);
        };
        // Un petit-enfant peut garder les tubes ouverts : la lecture respecte le même délai.
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let stdout = stdout.recv_timeout(remaining().max(POLL_INTERVAL));
        let stderr = stderr.recv_timeout(remaining().max(POLL_INTERVAL));
        match (stdout, stderr) {
            (Ok(stdout), Ok(stderr)) => Ok(CommandOutput {
                status_code: status.code().unwrap_or(-1),
                stdout,
                stderr,
            }),
            _ => Err(timed_out),
        }
    }
}

/// Lit un tube pendant l'exécution : un tube plein bloquerait la commande.
fn read_in_background(pipe: Option<impl Read + Send + 'static>) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    rx
}

fn wait_until(child: &mut Child, deadline: Instant) -> Result<Option<ExitStatus>, CommandError> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) if Instant::now() >= deadline => return Ok(None),
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(err) => return Err(CommandError::Failed(err.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_output_is_read_without_blocking() {
        let out = SystemCommandRunner::default()
            .run(
                "sh",
                &["-c", "head -c 500000 /dev/zero; echo fin >&2; exit 3"],
            )
            .unwrap();
        assert_eq!(out.stdout.len(), 500_000);
        assert_eq!(out.stderr, "fin\n");
        assert_eq!(out.status_code, 3);
    }

    #[test]
    fn timeout_and_missing_program_are_distinct() {
        let runner = SystemCommandRunner::with_timeout(Duration::from_millis(100));
        for script in ["exec sleep 5", "sleep 5 & exit 0"] {
            let start = Instant::now();
            let err = runner.run("sh", &["-c", script]).unwrap_err();
            assert_eq!(err, CommandError::TimedOut(Duration::from_millis(100)));
            assert!(start.elapsed() < Duration::from_secs(2), "{script}");
        }
        assert_eq!(
            runner.run("hdg-disk-absent", &[]).unwrap_err(),
            CommandError::NotFound
        );
    }
}

//! Démon D-Bus privilégié `hdg-disk-helper` + surveillance `fanotify` optionnelle.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use clap::Parser;

use hdg_disk_helper::dbus_service::{BUS_NAME, DiskHelperService, FanotifyEventLog, OBJECT_PATH};
use hdg_disk_helper::fanotify::FanotifyWatcher;

#[derive(Parser, Debug)]
#[command(
    name = "hdg-disk-helper",
    version,
    about = "Service D-Bus privilégié (Polkit) et démon fanotify optionnel pour hdg-disk"
)]
struct Args {
    /// Écouter sur le bus système (défaut en production)
    #[arg(long, default_value_t = true, conflicts_with = "session")]
    system: bool,

    /// Écouter sur le bus session utilisateur (tests locaux sans Polkit)
    #[arg(long)]
    session: bool,

    /// Active la surveillance fanotify du système de fichiers (ou via HDG_DISK_FANOTIFY=1/true)
    #[arg(
        long,
        env = "HDG_DISK_FANOTIFY",
        default_value_t = false,
        num_args = 0..=1,
        default_missing_value = "true",
        action = clap::ArgAction::Set,
        value_parser = clap::builder::BoolishValueParser::new()
    )]
    fanotify_daemon: bool,

    /// Racine du système de fichiers à surveiller avec fanotify (ou via HDG_DISK_WATCH_PATH)
    #[arg(long, env = "HDG_DISK_WATCH_PATH", default_value = "/")]
    watch_path: PathBuf,

    /// Exécute directement une action système whitelistée (mode one-shot via pkexec)
    #[arg(long)]
    exec_whitelisted: Option<String>,

    /// Paramètre `keep_count` optionnel pour `--exec-whitelisted`
    #[arg(long)]
    keep_count: Option<u32>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();

    if let Some(action_id) = args.exec_whitelisted.as_deref() {
        let params_json = match args.keep_count {
            Some(k) => serde_json::json!({ "keep_count": k }).to_string(),
            None => "{}".to_string(),
        };
        let out = DiskHelperService::execute_whitelisted(action_id, &params_json)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        println!("{out}");
        return Ok(());
    }

    let fanotify_log = Arc::new(Mutex::new(FanotifyEventLog {
        enabled: args.fanotify_daemon,
        ..Default::default()
    }));
    let stop_flag = Arc::new(AtomicBool::new(false));

    let watcher_thread = args.fanotify_daemon.then(|| {
        let watcher = FanotifyWatcher::new(
            args.watch_path.clone(),
            Arc::clone(&fanotify_log),
            Arc::clone(&stop_flag),
        );
        let log = Arc::clone(&fanotify_log);
        std::thread::spawn(move || {
            if let Err(err) = watcher.run() {
                tracing::error!("fanotify arrêté : {err:#}");
            }
            // L'état rendu aux clients suit la surveillance réelle, pas la configuration.
            log.lock().expect("fanotify log mutex").enabled = false;
        })
    });

    let enforce_polkit = !args.session && args.system;
    let service = DiskHelperService::new(enforce_polkit, fanotify_log);

    let builder = if args.session {
        zbus::connection::Builder::session()
    } else {
        zbus::connection::Builder::system()
    };

    let _conn = builder
        .name(BUS_NAME)
        .serve_at(OBJECT_PATH, service)
        .build()
        .await?;

    tracing::info!(
        "hdg-disk-helper prêt sur {} ({}, fanotify={})",
        OBJECT_PATH,
        if args.session { "session" } else { "system" },
        args.fanotify_daemon
    );

    wait_for_shutdown_signal().await?;
    stop_flag.store(true, Ordering::Relaxed);
    if let Some(watcher) = watcher_thread {
        // Laisse au démon le temps d'enregistrer les derniers créateurs observés.
        let _ = tokio::task::spawn_blocking(move || watcher.join()).await;
    }
    Ok(())
}

async fn wait_for_shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate())?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => res?,
            _ = sigterm.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_boolish_fanotify_and_oneshot_args() {
        let bare =
            Args::try_parse_from(["hdg-disk-helper", "--system", "--fanotify-daemon"]).unwrap();
        assert!(bare.fanotify_daemon);

        let a0 =
            Args::try_parse_from(["hdg-disk-helper", "--system", "--fanotify-daemon=0"]).unwrap();
        assert!(!a0.fanotify_daemon);

        let a1 =
            Args::try_parse_from(["hdg-disk-helper", "--system", "--fanotify-daemon=1"]).unwrap();
        assert!(a1.fanotify_daemon);

        let af = Args::try_parse_from(["hdg-disk-helper", "--fanotify-daemon=false"]).unwrap();
        assert!(!af.fanotify_daemon);

        let at = Args::try_parse_from(["hdg-disk-helper", "--fanotify-daemon=true"]).unwrap();
        assert!(at.fanotify_daemon);

        let oneshot = Args::try_parse_from([
            "hdg-disk-helper",
            "--exec-whitelisted",
            "paccache_keep2",
            "--keep-count",
            "2",
        ])
        .unwrap();
        assert_eq!(oneshot.exec_whitelisted.as_deref(), Some("paccache_keep2"));
        assert_eq!(oneshot.keep_count, Some(2));
    }
}

//! Commandes de volumes et de santé des disques.

use std::io::{IsTerminal, stdin};

use anyhow::{Context, Result, bail};
use hdg_disk_core::{format_bar, format_bytes};
use hdg_disk_volumes::{Client, Drive, Health, HealthStatus, StorageState, Volume, VolumeContent};
use serde::Serialize;
use zeroize::Zeroizing;

pub fn list(json: bool) -> Result<()> {
    let state = Client::connect()?.state()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&state)?);
        return Ok(());
    }
    if state.drives.is_empty() && state.other_volumes.is_empty() {
        out!("Aucun disque publié par UDisks2.");
    }
    for drive in &state.drives {
        out!("{}", drive_title(drive));
        for volume in &drive.volumes {
            print_volume(volume, 1);
        }
        out!();
    }
    if !state.other_volumes.is_empty() {
        out!("Autres volumes");
        for volume in &state.other_volumes {
            print_volume(volume, 1);
        }
    }
    Ok(())
}

pub fn mount(query: &str, read_only: bool) -> Result<()> {
    let client = Client::connect()?;
    let state = client.state()?;
    let path = client.mount(state.find_volume(query)?, read_only)?;
    out!("Monté sur {}", path.display());
    Ok(())
}

pub fn unmount(query: &str) -> Result<()> {
    let client = Client::connect()?;
    let state = client.state()?;
    let volume = state.find_volume(query)?;
    client.unmount(volume)?;
    out!("{} démonté", volume.display_name());
    Ok(())
}

pub fn unlock(query: &str) -> Result<()> {
    let client = Client::connect()?;
    let state = client.state()?;
    let volume = state.find_volume(query)?;
    if !matches!(volume.content, VolumeContent::Encrypted { unlocked: None }) {
        bail!("{} n'est pas un volume verrouillé", volume.display_name());
    }
    match client.unlock(volume, read_passphrase(volume)?)? {
        Some(path) => out!("Déverrouillé et monté sur {}", path.display()),
        None => out!("Déverrouillé"),
    }
    Ok(())
}

pub fn lock(query: &str) -> Result<()> {
    let client = Client::connect()?;
    let state = client.state()?;
    let volume = state.find_volume(query)?;
    client.lock(volume)?;
    out!("{} verrouillé", volume.display_name());
    Ok(())
}

pub fn eject(query: &str) -> Result<()> {
    let client = Client::connect()?;
    let state = client.state()?;
    let drive = state.find_drive(query)?;
    client.eject(drive)?;
    out!("{} peut être retiré", drive.name);
    Ok(())
}

/// Santé d'un disque pour la sortie JSON.
#[derive(Serialize)]
struct DriveHealth<'a> {
    name: &'a str,
    device: Option<&'a std::path::Path>,
    health: Option<&'a Health>,
}

/// Affiche la santé des disques et termine avec le code 1 si l'un d'eux est défaillant.
pub fn health(query: Option<&str>, refresh: bool, json: bool) -> Result<()> {
    let client = Client::connect()?;
    let mut state = client.state()?;
    if refresh {
        for drive in selected(&state, query)? {
            if query.is_none() && !drive.smart {
                continue;
            }
            // Un échec sur un disque ne doit pas masquer les autres.
            if let Err(err) = client.refresh_health(drive) {
                err!("ALERTE   : {err:#}");
            }
        }
        state = client.state()?;
    }
    let drives = selected(&state, query)?;

    if json {
        let report: Vec<_> = drives
            .iter()
            .map(|drive| DriveHealth {
                name: &drive.name,
                device: drive.device.as_deref(),
                health: drive.health.as_ref(),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for drive in &drives {
            print_health(drive);
        }
    }

    let failing = |drive: &&Drive| {
        drive
            .health
            .as_ref()
            .is_some_and(|health| health.status == HealthStatus::Failing)
    };
    if drives.iter().any(failing) {
        std::process::exit(1);
    }
    Ok(())
}

fn selected<'a>(state: &'a StorageState, query: Option<&str>) -> Result<Vec<&'a Drive>> {
    match query {
        Some(query) => Ok(vec![state.find_drive(query)?]),
        None => Ok(state.drives.iter().collect()),
    }
}

fn read_passphrase(volume: &Volume) -> Result<Zeroizing<String>> {
    if stdin().is_terminal() {
        let prompt = format!("Phrase secrète de {} : ", volume.display_name());
        return rpassword::prompt_password(prompt)
            .map(Zeroizing::new)
            .context("lecture de la phrase secrète");
    }
    let mut line = Zeroizing::new(String::new());
    stdin().read_line(&mut line)?;
    let length = line.trim_end_matches(['\r', '\n']).len();
    line.truncate(length);
    Ok(line)
}

fn drive_title(drive: &Drive) -> String {
    let mut title = format!(
        "{} | {} | {}",
        drive.name,
        drive.kind.label_fr(),
        if drive.media_available {
            format_bytes(drive.size)
        } else {
            "vide".into()
        }
    );
    if let Some(health) = &drive.health {
        title.push_str(&format!(
            " | santé : {}",
            health.status.label_fr().to_lowercase()
        ));
        if let Some(celsius) = health.temperature_celsius {
            title.push_str(&format!(", {celsius:.0} °C"));
        }
    }
    title
}

fn print_volume(volume: &Volume, depth: usize) {
    let status = match &volume.content {
        VolumeContent::Filesystem {
            mount_points,
            usage,
        } if !mount_points.is_empty() => {
            let paths: Vec<_> = mount_points
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            let usage = usage.map_or(String::new(), |usage| {
                let ratio = f64::from(usage.ratio());
                format!("{} {:.0} % | ", format_bar(ratio, 10), ratio * 100.0)
            });
            format!("{usage}{}", paths.join(", "))
        }
        VolumeContent::Filesystem { .. } => "non monté".into(),
        VolumeContent::Encrypted { unlocked: None } => "verrouillé".into(),
        VolumeContent::Encrypted { .. } => "déverrouillé".into(),
        VolumeContent::Swap { active: true } => "swap actif".into(),
        VolumeContent::Swap { active: false } => "swap inactif".into(),
        VolumeContent::Other => "sans système de fichiers".into(),
    };
    out!(
        "{:indent$}{:<width$} {:<12} {:<12} {:>10}  {status}",
        "",
        volume.device.display().to_string(),
        volume.label.as_deref().unwrap_or("-"),
        volume.format.as_deref().unwrap_or("-"),
        format_bytes(volume.size),
        indent = depth * 2,
        width = 24 - depth * 2,
    );
    if let VolumeContent::Encrypted {
        unlocked: Some(inner),
    } = &volume.content
    {
        print_volume(inner, depth + 1);
    }
}

fn print_health(drive: &Drive) {
    let Some(health) = &drive.health else {
        let reason = if drive.smart {
            "jamais lue : ajoutez --refresh"
        } else {
            "non publiée par ce disque"
        };
        out!("{}\n  Santé          {reason}\n", drive.name);
        return;
    };
    out!("{}", drive.name);
    let row = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            out!("  {label:<14} {value}");
        }
    };
    row("Santé", Some(health.status.label_fr().into()));
    for warning in &health.warnings {
        row("", Some(warning.clone()));
    }
    row(
        "Température",
        health.temperature_celsius.map(|t| format!("{t:.0} °C")),
    );
    row("Usure", health.wear_percent.map(|w| format!("{w} %")));
    row("Réserve", health.spare_percent.map(|s| format!("{s} %")));
    row("Écrit", health.bytes_written.map(format_bytes));
    row(
        "En service",
        health.power_on_hours.map(|h| format!("{h} h")),
    );
    row("Démarrages", health.power_cycles.map(|n| n.to_string()));
    row(
        "Arrêts brutaux",
        health.unsafe_shutdowns.map(|n| n.to_string()),
    );
    row("Secteurs HS", health.bad_sectors.map(|n| n.to_string()));
    row("Lu le", local_time(health.updated_at));
    out!();
}

fn local_time(seconds: u64) -> Option<String> {
    let timestamp = jiff::Timestamp::from_second(seconds.try_into().ok()?).ok()?;
    let local = timestamp.to_zoned_datetime(jiff::tz::TimeZone::system());
    Some(local.strftime("%Y-%m-%d %H:%M").to_string())
}

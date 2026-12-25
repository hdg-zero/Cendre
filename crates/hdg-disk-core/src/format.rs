//! Utilitaires de formatage lisible (tailles, débits, barres, noms).

use std::borrow::Cow;

/// Formate un nombre d'octets en unités binaires (o, Kio, Mio, Gio, Tio).
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["o", "Kio", "Mio", "Gio", "Tio"];
    if bytes < 1024 {
        return format!("{bytes} o");
    }
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if val >= 100.0 {
        format!("{val:.0} {}", UNITS[idx])
    } else if val >= 10.0 {
        format!("{val:.1} {}", UNITS[idx])
    } else {
        format!("{val:.2} {}", UNITS[idx])
    }
}

/// Formate une taille éventuellement inconnue.
pub fn format_optional_bytes(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "inconnu".to_string(), format_bytes)
}

/// Lit une taille écrite par un outil externe (`1.5G`, `2.5GB`, `1 GiB`).
///
/// `GB` est décimal (docker, podman) ; `G` et `GiB` sont binaires (systemd, coreutils).
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let value: f64 = text[..split].parse().ok()?;
    let unit = text[split..].trim().to_ascii_uppercase();
    if unit.is_empty() || unit == "B" {
        return Some(value as u64);
    }
    let (prefix, suffix) = unit.split_at_checked(1)?;
    let exponent = ["K", "M", "G", "T"].iter().position(|p| *p == prefix)? as i32 + 1;
    let base: f64 = match suffix {
        "B" => 1000.0,
        "" | "IB" => 1024.0,
        _ => return None,
    };
    Some((value * base.powi(exponent)) as u64)
}

/// Formate un delta signé (`+1.25 Gio`, `-420 Mio`).
pub fn format_signed_bytes(delta: i64) -> String {
    if delta == 0 {
        return "0 o".to_string();
    }
    let sign = if delta > 0 { '+' } else { '-' };
    format!("{sign}{}", format_bytes(delta.unsigned_abs()))
}

/// Formate un débit en octets/seconde.
pub fn format_rate(bytes_per_sec: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_sec))
}

/// Dessine une barre ASCII proportionnelle.
pub fn format_bar(ratio: f64, width: usize) -> String {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = (clamped * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

/// Texte sans caractère de contrôle, sauf les sauts de ligne, donc sûr à écrire dans un terminal.
///
/// Un nom de fichier peut contenir des séquences d'échappement.
pub fn printable(text: &str) -> Cow<'_, str> {
    let is_unsafe = |c: char| c.is_control() && c != '\n';
    if text.contains(is_unsafe) {
        Cow::Owned(text.replace(is_unsafe, "\u{fffd}"))
    } else {
        Cow::Borrowed(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_units() {
        assert_eq!(format_bytes(512), "512 o");
        assert_eq!(format_bytes(1024), "1.00 Kio");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 Mio");
        assert_eq!(format_optional_bytes(None), "inconnu");
        assert_eq!(format_signed_bytes(-2048), "-2.00 Kio");
        assert_eq!(format_rate(1024 * 1024), "1.00 Mio/s");
    }

    #[test]
    fn sizes_of_external_tools_are_parsed() {
        assert_eq!(parse_size("1.5G"), Some(3 << 29));
        assert_eq!(parse_size("2.5GB"), Some(2_500_000_000));
        assert_eq!(parse_size("1 GiB"), Some(1 << 30));
        assert_eq!(parse_size("12kB"), Some(12_000));
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("8 parsecs"), None);
        assert_eq!(parse_size(""), None);
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        assert_eq!(printable("a\u{1b}[2J\nb"), "a\u{fffd}[2J\nb");
        assert_eq!(printable("été.txt"), "été.txt");
    }
}

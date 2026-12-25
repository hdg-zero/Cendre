//! Répertoire personnel de l'utilisateur.

use std::path::{Path, PathBuf};

/// `$HOME`, sinon celui de la base des utilisateurs.
///
/// Sans l'un ni l'autre, `/` : un repli vers `/tmp` écrirait dans un dossier ouvert à tous.
pub fn home_dir() -> PathBuf {
    std::env::home_dir()
        .filter(|home| home.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Répertoire de base XDG : la variable `var` si elle est absolue, sinon `fallback` dans `$HOME`.
pub fn xdg_dir(var: &str, fallback: impl AsRef<Path>) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home_dir().join(fallback))
}

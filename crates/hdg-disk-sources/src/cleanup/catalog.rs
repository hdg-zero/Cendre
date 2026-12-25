//! Catalogue fermé des actions de nettoyage.

use serde::{Deserialize, Serialize};

/// Niveau de prudence d'une action de nettoyage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafetyLevel {
    Safe,
    Confirm,
    Info,
}

impl SafetyLevel {
    pub fn label_fr(self) -> &'static str {
        match self {
            Self::Safe => "Sûr",
            Self::Confirm => "À confirmer",
            Self::Info => "Information",
        }
    }
}

/// Identifiants fermés (whitelist) des actions de nettoyage autorisées.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupActionId {
    PaccacheKeep2,
    AurCachePurge,
    JournalVacuum,
    CoredumpClean,
    CargoCleanProject,
    CargoGc,
    UserCacheTrash,
    FlatpakUnused,
    DockerPrune,
    PodmanPrune,
    PacmanOrphansRemove,
    SnapperDeleteOld,
    Qcow2Compact,
    TrashEmpty,
    MoveToTrash,
    RestartProcessInfo,
}

impl CleanupActionId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PaccacheKeep2 => "paccache_keep2",
            Self::AurCachePurge => "aur_cache_purge",
            Self::JournalVacuum => "journal_vacuum",
            Self::CoredumpClean => "coredump_clean",
            Self::CargoCleanProject => "cargo_clean_project",
            Self::CargoGc => "cargo_gc",
            Self::UserCacheTrash => "user_cache_trash",
            Self::FlatpakUnused => "flatpak_unused",
            Self::DockerPrune => "docker_prune",
            Self::PodmanPrune => "podman_prune",
            Self::PacmanOrphansRemove => "pacman_orphans_remove",
            Self::SnapperDeleteOld => "snapper_delete_old",
            Self::Qcow2Compact => "qcow2_compact",
            Self::TrashEmpty => "trash_empty",
            Self::MoveToTrash => "move_to_trash",
            Self::RestartProcessInfo => "restart_process_info",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "paccache_keep2" => Some(Self::PaccacheKeep2),
            "aur_cache_purge" => Some(Self::AurCachePurge),
            "journal_vacuum" => Some(Self::JournalVacuum),
            "coredump_clean" => Some(Self::CoredumpClean),
            "cargo_clean_project" => Some(Self::CargoCleanProject),
            "cargo_gc" => Some(Self::CargoGc),
            "user_cache_trash" => Some(Self::UserCacheTrash),
            "flatpak_unused" => Some(Self::FlatpakUnused),
            "docker_prune" => Some(Self::DockerPrune),
            "podman_prune" => Some(Self::PodmanPrune),
            "pacman_orphans_remove" => Some(Self::PacmanOrphansRemove),
            "snapper_delete_old" => Some(Self::SnapperDeleteOld),
            "qcow2_compact" => Some(Self::Qcow2Compact),
            "trash_empty" => Some(Self::TrashEmpty),
            "move_to_trash" => Some(Self::MoveToTrash),
            "restart_process_info" => Some(Self::RestartProcessInfo),
            _ => None,
        }
    }

    /// Actions qui opèrent sur un chemin fourni par l'appelant.
    pub fn takes_path(self) -> bool {
        matches!(
            self,
            Self::CargoCleanProject | Self::UserCacheTrash | Self::MoveToTrash | Self::Qcow2Compact
        )
    }

    /// Vrai si l'action fait disparaître son chemin cible ; le compactage qcow2 garde l'original.
    pub fn removes_target(self) -> bool {
        self.takes_path() && self != Self::Qcow2Compact
    }

    /// Actions système sans chemin libre autorisées dans le helper root (`hdg-disk-helper`).
    pub fn allowed_in_root_helper(self) -> bool {
        matches!(
            self,
            Self::PaccacheKeep2
                | Self::JournalVacuum
                | Self::CoredumpClean
                | Self::DockerPrune
                | Self::PacmanOrphansRemove
                | Self::SnapperDeleteOld
        )
    }
}

/// Description statique d'une entrée du catalogue de nettoyage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupActionSpec {
    pub id: CleanupActionId,
    pub id_str: String,
    pub title: String,
    pub description: String,
    pub safety: SafetyLevel,
    pub reversible: bool,
    pub requires_root: bool,
}

/// Catalogue complet des actions de nettoyage sûres.
pub fn list_catalog() -> Vec<CleanupActionSpec> {
    vec![
        CleanupActionSpec {
            id: CleanupActionId::PaccacheKeep2,
            id_str: "paccache_keep2".into(),
            title: "Nettoyer le cache pacman".into(),
            description:
                "Conserve les 2 dernières versions (réglable avec --keep) et purge les paquets désinstallés"
                    .into(),
            safety: SafetyLevel::Safe,
            reversible: false,
            requires_root: true,
        },
        CleanupActionSpec {
            id: CleanupActionId::AurCachePurge,
            id_str: "aur_cache_purge".into(),
            title: "Purger le cache de builds AUR".into(),
            description: "Nettoie les caches paru/yay".into(),
            safety: SafetyLevel::Safe,
            reversible: false,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::JournalVacuum,
            id_str: "journal_vacuum".into(),
            title: "Réduire le journal systemd à 500 Mio".into(),
            description: "Exécute journalctl --vacuum-size=500M".into(),
            safety: SafetyLevel::Safe,
            reversible: false,
            requires_root: true,
        },
        CleanupActionSpec {
            id: CleanupActionId::CoredumpClean,
            id_str: "coredump_clean".into(),
            title: "Supprimer les coredumps > 7 jours".into(),
            description: "Purge /var/lib/systemd/coredump anciens".into(),
            safety: SafetyLevel::Safe,
            reversible: false,
            requires_root: true,
        },
        CleanupActionSpec {
            id: CleanupActionId::CargoCleanProject,
            id_str: "cargo_clean_project".into(),
            title: "Nettoyer un target/ Cargo".into(),
            description: "Exécute cargo clean sur le projet cible"
                .into(),
            safety: SafetyLevel::Safe,
            reversible: false,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::CargoGc,
            id_str: "cargo_gc".into(),
            title: "Purger le cache global Cargo".into(),
            description: "Exécute cargo-cache s'il est installé ; inutile depuis Cargo 1.88, qui purge son cache seul".into(),
            safety: SafetyLevel::Safe,
            reversible: false,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::UserCacheTrash,
            id_str: "user_cache_trash".into(),
            title: "Mettre un cache utilisateur à la corbeille".into(),
            description: "Vérifie que l'application est fermée puis déplace vers la corbeille XDG"
                .into(),
            safety: SafetyLevel::Safe,
            reversible: true,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::FlatpakUnused,
            id_str: "flatpak_unused".into(),
            title: "Supprimer les runtimes Flatpak inutilisés".into(),
            description: "Exécute flatpak uninstall --unused -y".into(),
            safety: SafetyLevel::Confirm,
            reversible: false,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::DockerPrune,
            id_str: "docker_prune".into(),
            title: "Pruner Docker (images/build cache inutilisés)".into(),
            description: "Exécute docker system prune -f".into(),
            safety: SafetyLevel::Confirm,
            reversible: false,
            requires_root: true,
        },
        CleanupActionSpec {
            id: CleanupActionId::PodmanPrune,
            id_str: "podman_prune".into(),
            title: "Pruner Podman".into(),
            description: "Exécute podman system prune -f".into(),
            safety: SafetyLevel::Confirm,
            reversible: false,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::PacmanOrphansRemove,
            id_str: "pacman_orphans_remove".into(),
            title: "Désinstaller les paquets orphelins pacman".into(),
            description: "Exécute pacman -Rns sur les paquets orphelins détectés".into(),
            safety: SafetyLevel::Confirm,
            reversible: false,
            requires_root: true,
        },
        CleanupActionSpec {
            id: CleanupActionId::SnapperDeleteOld,
            id_str: "snapper_delete_old".into(),
            title: "Appliquer la rétention snapper".into(),
            description: "Exécute snapper cleanup number selon NUMBER_LIMIT de chaque configuration".into(),
            safety: SafetyLevel::Confirm,
            reversible: false,
            requires_root: true,
        },
        CleanupActionSpec {
            id: CleanupActionId::Qcow2Compact,
            id_str: "qcow2_compact".into(),
            title: "Compacter une image qcow2".into(),
            description: "Compacte via qemu-img convert (VM arrêtée, copie conservée)".into(),
            safety: SafetyLevel::Confirm,
            reversible: true,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::TrashEmpty,
            id_str: "trash_empty".into(),
            title: "Vider la corbeille utilisateur".into(),
            description: "Supprime définitivement ~/.local/share/Trash/{files,info}".into(),
            safety: SafetyLevel::Confirm,
            reversible: false,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::MoveToTrash,
            id_str: "move_to_trash".into(),
            title: "Mettre un chemin marqué à la corbeille".into(),
            description: "Déplacement réversible vers la corbeille XDG (sauf --permanent)".into(),
            safety: SafetyLevel::Safe,
            reversible: true,
            requires_root: false,
        },
        CleanupActionSpec {
            id: CleanupActionId::RestartProcessInfo,
            id_str: "restart_process_info".into(),
            title: "Fichier supprimé encore ouvert (info)".into(),
            description: "Aucune suppression : redémarrer le processus qui tient le descripteur"
                .into(),
            safety: SafetyLevel::Info,
            reversible: true,
            requires_root: false,
        },
    ]
}

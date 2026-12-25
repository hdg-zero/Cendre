//! Interface D-Bus fermée `io.github.hdg_zero.Disk` (actions système whitelistées uniquement, sans chemin libre).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use hdg_disk_index::{IndexPaths, load_observed_creators_file, visible_creators};
use hdg_disk_sources::{
    ActionLog, CleanupActionId, CleanupRequest, DetectorContext, PacmanDb, SystemCommandRunner,
    execute_action, list_catalog, run_all_detectors, simulate_action,
};
use serde::{Deserialize, Serialize};

use crate::polkit::{ACTION_CLEANUP, ACTION_READ_ROOT, check_polkit_authorization};

pub const BUS_NAME: &str = "io.github.hdg_zero.Disk";
pub const OBJECT_PATH: &str = "/io/github/hdg_zero/Disk";

/// Événement fanotify sérialisable transmis sur D-Bus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FanotifyEventDto {
    pub seq: u64,
    pub timestamp: i64,
    pub uid: u32,
    pub pid: u32,
    pub comm: String,
    pub owner: String,
    pub path: String,
    pub kind: String,
}

/// Tampon circulaire partagé entre le démon fanotify et le service D-Bus.
#[derive(Debug, Default)]
pub struct FanotifyEventLog {
    pub enabled: bool,
    pub next_seq: u64,
    pub overflow_count: u64,
    pub events: Vec<FanotifyEventDto>,
}

impl FanotifyEventLog {
    pub fn push(&mut self, mut ev: FanotifyEventDto) {
        self.next_seq += 1;
        ev.seq = self.next_seq;
        self.events.push(ev);
        if self.events.len() > 256 {
            let drain = self.events.len() - 256;
            self.events.drain(0..drain);
        }
    }

    pub fn since(&self, since_seq: u64) -> Vec<FanotifyEventDto> {
        self.events
            .iter()
            .filter(|e| e.seq > since_seq)
            .cloned()
            .collect()
    }
}

/// Service D-Bus `io.github.hdg_zero.Disk`.
pub struct DiskHelperService {
    pub enforce_polkit: bool,
    pub fanotify_log: Arc<Mutex<FanotifyEventLog>>,
}

impl DiskHelperService {
    pub fn new(enforce_polkit: bool, fanotify_log: Arc<Mutex<FanotifyEventLog>>) -> Self {
        Self {
            enforce_polkit,
            fanotify_log,
        }
    }

    /// Extrait l'émetteur D-Bus et vérifie si l'appel nécessite une autorisation Polkit.
    pub fn validate_sender_presence(
        enforce_polkit: bool,
        sender: Option<&str>,
    ) -> zbus::fdo::Result<Option<&str>> {
        if !enforce_polkit {
            return Ok(sender);
        }
        let s = sender.ok_or_else(|| {
            zbus::fdo::Error::AccessDenied("émetteur D-Bus inconnu (Polkit requis)".into())
        })?;
        Ok(Some(s))
    }

    async fn ensure_authorized(
        &self,
        conn: &zbus::Connection,
        header: &zbus::message::Header<'_>,
        action_id: &str,
    ) -> zbus::fdo::Result<()> {
        let sender_opt = header.sender().map(|s| s.as_str());
        let Some(sender) = Self::validate_sender_presence(self.enforce_polkit, sender_opt)? else {
            return Ok(());
        };
        if !self.enforce_polkit {
            return Ok(());
        }
        let ok = check_polkit_authorization(conn, sender, action_id)
            .await
            .map_err(|e| zbus::fdo::Error::AccessDenied(format!("Polkit indisponible : {e}")))?;
        if !ok {
            return Err(zbus::fdo::Error::AccessDenied(
                "autorisation Polkit refusée".into(),
            ));
        }
        Ok(())
    }

    /// Valide qu'une requête destinée au helper root fait partie de la liste blanche système
    /// et ne contient aucun chemin libre.
    pub fn parse_helper_request(
        action_id: &str,
        params_json: &str,
    ) -> Result<CleanupRequest, String> {
        let id = CleanupActionId::parse(action_id)
            .ok_or_else(|| format!("action non whitelistée : {action_id}"))?;
        if !id.allowed_in_root_helper() {
            return Err(format!(
                "action réservée à l'espace utilisateur (interdite dans le helper root) : {action_id}"
            ));
        }
        let mut req: CleanupRequest = if params_json.trim().is_empty() {
            CleanupRequest::default()
        } else {
            serde_json::from_str(params_json).map_err(|e| format!("JSON invalide : {e}"))?
        };
        if req.path.is_some() {
            return Err("aucun chemin libre n'est accepté par le helper root".to_string());
        }
        req.action_id = action_id.to_string();
        Ok(req)
    }

    /// Point d'entrée pur (testable sans bus D-Bus) pour valider & simuler une action système.
    pub fn simulate_whitelisted(action_id: &str, params_json: &str) -> Result<String, String> {
        let req = Self::parse_helper_request(action_id, params_json)?;
        let pacman = PacmanDb::load_default();
        let sim = simulate_action(&req, &pacman).map_err(|e| format!("{e:#}"))?;
        serde_json::to_string(&sim).map_err(|e| e.to_string())
    }

    /// Point d'entrée pur pour exécuter une action système whitelistée.
    pub fn execute_whitelisted(action_id: &str, params_json: &str) -> Result<String, String> {
        let req = Self::parse_helper_request(action_id, params_json)?;
        let pacman = PacmanDb::load_default();
        let log = ActionLog::system();
        let res = execute_action(&req, &pacman, &log).map_err(|e| format!("{e:#}"))?;
        serde_json::to_string(&res).map_err(|e| e.to_string())
    }
}

/// Exécute un travail long hors des fils qui servent le bus : les autres appels restent servis.
async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> zbus::fdo::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| zbus::fdo::Error::Failed(format!("action interrompue : {e}")))
}

#[zbus::interface(name = "io.github.hdg_zero.Disk")]
impl DiskHelperService {
    async fn ping(&self) -> String {
        format!("hdg-disk-helper {}", env!("CARGO_PKG_VERSION"))
    }

    async fn list_allowed_actions(&self) -> String {
        let root_actions: Vec<_> = list_catalog()
            .into_iter()
            .filter(|spec| spec.id.allowed_in_root_helper())
            .collect();
        serde_json::to_string(&root_actions).unwrap_or_else(|_| "[]".into())
    }

    async fn simulate_action(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        action_id: &str,
        params_json: &str,
    ) -> zbus::fdo::Result<String> {
        self.ensure_authorized(conn, &header, ACTION_READ_ROOT)
            .await?;
        let (action_id, params_json) = (action_id.to_owned(), params_json.to_owned());
        run_blocking(move || Self::simulate_whitelisted(&action_id, &params_json))
            .await?
            .map_err(zbus::fdo::Error::InvalidArgs)
    }

    async fn execute_action(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        action_id: &str,
        params_json: &str,
    ) -> zbus::fdo::Result<String> {
        self.ensure_authorized(conn, &header, ACTION_CLEANUP)
            .await?;
        let (action_id, params_json) = (action_id.to_owned(), params_json.to_owned());
        run_blocking(move || Self::execute_whitelisted(&action_id, &params_json))
            .await?
            .map_err(zbus::fdo::Error::Failed)
    }

    async fn get_root_source_stats(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<String> {
        self.ensure_authorized(conn, &header, ACTION_READ_ROOT)
            .await?;
        run_blocking(|| {
            let pacman = PacmanDb::load_default();
            let runner = SystemCommandRunner::default();
            let ctx = DetectorContext::system(PathBuf::from("/"), &pacman, None, &runner);
            serde_json::to_string(&run_all_detectors(&ctx))
        })
        .await?
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn get_recent_fanotify_events(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        since_seq: u64,
    ) -> zbus::fdo::Result<String> {
        self.ensure_authorized(conn, &header, ACTION_READ_ROOT)
            .await?;
        let guard = self.fanotify_log.lock().expect("fanotify log mutex");
        let events = guard.since(since_seq);
        serde_json::to_string(&events).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Créateurs observés visibles par l'appelant. Sans Polkit : le filtrage repose sur l'UID
    /// fourni par le bus, que l'appelant ne peut pas falsifier.
    async fn get_observed_creators(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<String> {
        let sender = header
            .sender()
            .ok_or_else(|| zbus::fdo::Error::AccessDenied("émetteur D-Bus inconnu".into()))?;
        let uid = zbus::fdo::DBusProxy::new(conn)
            .await?
            .get_connection_unix_user(sender.to_owned().into())
            .await?;

        let path = IndexPaths::default_user().system_observed_path;
        if !path.exists() {
            return Ok("{}".into());
        }
        run_blocking(move || {
            let creators = load_observed_creators_file(&path)?;
            anyhow::Ok(serde_json::to_string(&visible_creators(creators, uid))?)
        })
        .await?
        .map_err(|e| zbus::fdo::Error::Failed(format!("{e:#}")))
    }

    async fn fanotify_status(&self) -> (bool, u64) {
        let guard = self.fanotify_log.lock().expect("fanotify log mutex");
        (guard.enabled, guard.overflow_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unlisted_and_free_path_actions_in_root_helper() {
        let err = DiskHelperService::simulate_whitelisted("arbitrary_shell", "{}").unwrap_err();
        assert!(err.contains("non whitelistée"));

        // Les actions à chemin libre doivent être strictement refusées par le helper root.
        let err_trash = DiskHelperService::simulate_whitelisted(
            "move_to_trash",
            r#"{"path":"/home/user/../../etc/shadow"}"#,
        )
        .unwrap_err();
        assert!(err_trash.contains("interdite dans le helper root"));

        let err_cache =
            DiskHelperService::simulate_whitelisted("user_cache_trash", r#"{"path":"/tmp/x"}"#)
                .unwrap_err();
        assert!(err_cache.contains("interdite dans le helper root"));

        // Même sur une action autorisée, un paramètre path injecté est rejeté.
        let err_path =
            DiskHelperService::execute_whitelisted("journal_vacuum", r#"{"path":"/etc/passwd"}"#)
                .unwrap_err();
        assert!(err_path.contains("aucun chemin libre"));

        let ok = DiskHelperService::simulate_whitelisted("journal_vacuum", "{}").unwrap();
        assert!(ok.contains("journalctl"));
    }

    #[test]
    fn polkit_requires_sender_when_enforced() {
        let err = DiskHelperService::validate_sender_presence(true, None).unwrap_err();
        assert!(matches!(err, zbus::fdo::Error::AccessDenied(_)));

        let ok = DiskHelperService::validate_sender_presence(true, Some(":1.42")).unwrap();
        assert_eq!(ok, Some(":1.42"));
    }
}

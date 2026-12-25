//! Détecteurs de sources Arch Linux, base pacman et attribution par programme en 5 couches.

pub mod attribution;
pub mod cleanup;
pub mod command;
pub mod detectors;
pub mod live_io;
pub mod markers;
pub mod pacman;
pub mod xdg;

pub use attribution::{AttributionReport, OwnerLayer, ProgramUsage, analyze_tree, attribute_tree};
pub use cleanup::{
    ActionLog, ActionLogEntry, CleanupActionId, CleanupActionSpec, CleanupRequest, DryRunResult,
    ExecutionResult, SafetyLevel, execute_action, is_process_running, is_protected_path,
    list_catalog, move_to_xdg_trash, simulate_action,
};
pub use command::{CommandError, CommandOutput, CommandRunner, SystemCommandRunner};
pub use detectors::{
    DetectorContext, SourceCategory, SourceDetailItem, SourceDetector, SourceFinding,
    run_all_detectors,
};
pub use live_io::{
    CgroupIoRate, LiveIoMonitor, LiveIoSnapshot, ProcIoRate, normalize_cgroup_app_name,
    parse_cgroup_io_stat, parse_proc_io,
};
pub use markers::{ProjectMarker, detect_project_marker};
pub use pacman::{PackageInfo, PacmanDb};
pub use xdg::{AliasTable, XdgResolution, XdgResolver, save_user_alias, user_alias_path};

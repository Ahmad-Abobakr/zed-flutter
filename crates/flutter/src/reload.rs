//! Save-triggered reload policy, debouncing and reload status.
//!
//! The debouncer is a pure state machine driven by an explicit millisecond
//! clock. That keeps the policy deterministic in tests and lets the UI layer
//! decide how to schedule its timer (`smol::Timer`, GPUI task, etc.).

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::settings::HotReloadOnSave;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReloadKind {
    HotReload,
    HotRestart,
}

impl ReloadKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::HotReload => "Hot Reload",
            Self::HotRestart => "Hot Restart",
        }
    }

    pub fn full_restart(self) -> bool {
        matches!(self, Self::HotRestart)
    }
}

/// Policy decision for a file save in a running Flutter session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveAction {
    Ignore,
    Reload,
    Restart,
}

impl SaveAction {
    pub fn from_policy(policy: HotReloadOnSave) -> Self {
        match policy {
            HotReloadOnSave::Off | HotReloadOnSave::ManualOnly => Self::Ignore,
            HotReloadOnSave::Reload => Self::Reload,
            HotReloadOnSave::Restart => Self::Restart,
        }
    }

    pub fn kind(self) -> Option<ReloadKind> {
        match self {
            Self::Ignore => None,
            Self::Reload => Some(ReloadKind::HotReload),
            Self::Restart => Some(ReloadKind::HotRestart),
        }
    }
}

/// Decide whether saving `path` with the given policy should trigger a reload.
///
/// Only Dart source files inside the project (and outside generated/tool
/// directories) participate in reload-on-save. `pubspec.yaml` edits require a
/// full `pub get` + restart and are deliberately left manual.
pub fn action_for_save(
    policy: HotReloadOnSave,
    path: &Path,
    project_root: Option<&Path>,
) -> SaveAction {
    if !is_reload_relevant_path(path, project_root) {
        return SaveAction::Ignore;
    }
    SaveAction::from_policy(policy)
}

/// True for editable `.dart` files under the project, excluding build output,
/// generated tool state and hidden directories.
pub fn is_reload_relevant_path(path: &Path, project_root: Option<&Path>) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("dart") {
        return false;
    }

    let relative = match project_root {
        Some(root) => match path.strip_prefix(root) {
            Ok(rel) => rel,
            Err(_) => {
                // The workspace may contain several roots; only reject files
                // clearly outside an arbitrary root when a root is known.
                if path.is_absolute() && root.is_absolute() {
                    return false;
                }
                path
            }
        },
        None => path,
    };

    let excluded = ["build", ".dart_tool", ".fvm", ".git", ".zed", "ios/Pods", "macos/Pods"];
    let normalized = relative.to_string_lossy().replace('\\', "/");
    if normalized.split('/').any(|component| component.starts_with('.')) {
        return false;
    }
    !excluded.iter().any(|ex| {
        normalized == *ex
            || normalized.starts_with(&format!("{ex}/"))
            || normalized.contains(&format!("/{ex}/"))
    })
}

/// What the UI should render for the current reload state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadStatus {
    Idle,
    Pending { kind: ReloadKind, due_in_ms: u64 },
    Running { kind: ReloadKind },
    Succeeded { kind: ReloadKind, message: String },
    Failed { kind: ReloadKind, message: String },
    /// The flutter run process exited unexpectedly; the session needs a
    /// restart before reloads can be issued again.
    Disconnected { reason: String },
}

impl ReloadStatus {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Pending { .. } | Self::Running { .. })
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Pending { .. } => "Reload queued",
            Self::Running { kind } => kind.label(),
            Self::Succeeded { .. } => "Reloaded",
            Self::Failed { .. } => "Reload failed",
            Self::Disconnected { .. } => "Disconnected",
        }
    }
}

/// Coalescing trailing-edge debouncer for hot reload / hot restart.
///
/// * Saves within the debounce window collapse into one action.
/// * A restart submitted during the same window upgrades a pending reload.
/// * Actions arriving while another action is in flight are queued and run
///   once the current one completes; they never overlap.
#[derive(Debug, Clone)]
pub struct ReloadDebouncer {
    debounce_ms: u64,
    pending: Option<PendingAction>,
    in_flight: Option<ReloadKind>,
}

#[derive(Debug, Clone, Copy)]
struct PendingAction {
    kind: ReloadKind,
    due_at_ms: u64,
}

impl ReloadDebouncer {
    pub fn new(debounce: Duration) -> Self {
        Self::with_debounce_ms(debounce.as_millis().min(u128::from(u64::MAX)) as u64)
    }

    pub fn with_debounce_ms(debounce_ms: u64) -> Self {
        Self {
            debounce_ms: debounce_ms.min(10_000),
            pending: None,
            in_flight: None,
        }
    }

    pub fn debounce_ms(&self) -> u64 {
        self.debounce_ms
    }

    pub fn set_debounce_ms(&mut self, debounce_ms: u64) {
        self.debounce_ms = debounce_ms.min(10_000);
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn pending_kind(&self) -> Option<ReloadKind> {
        self.pending.map(|p| p.kind)
    }

    pub fn pending_deadline_ms(&self) -> Option<u64> {
        self.pending.map(|p| p.due_at_ms)
    }

    /// Record a save-triggered reload request at `now_ms`.
    pub fn request(&mut self, kind: ReloadKind, now_ms: u64) {
        let due_at_ms = now_ms.saturating_add(self.debounce_ms);
        self.pending = Some(match self.pending {
            Some(existing) => PendingAction {
                // A full restart subsumes a hot reload.
                kind: merge_kinds(existing.kind, kind),
                due_at_ms,
            },
            None => PendingAction { kind, due_at_ms },
        });
    }

    /// Return the action to execute now, if the debounce window has elapsed
    /// and nothing is currently running.
    pub fn poll(&mut self, now_ms: u64) -> Option<ReloadKind> {
        if self.in_flight.is_some() {
            return None;
        }
        let pending = self.pending?;
        if now_ms < pending.due_at_ms {
            return None;
        }
        self.pending = None;
        self.in_flight = Some(pending.kind);
        Some(pending.kind)
    }

    /// Mark the in-flight action as finished (regardless of success). A queued
    /// trailing action, if any, becomes eligible once its deadline passes.
    pub fn complete(&mut self) {
        self.in_flight = None;
    }

    /// Drop pending work (for example when the session stops) without
    /// disturbing an action already in flight.
    pub fn cancel_pending(&mut self) {
        self.pending = None;
    }

    /// Force the pending action to be due immediately (manual trigger / stop).
    pub fn flush_pending(&mut self) {
        if let Some(pending) = self.pending.as_mut() {
            pending.due_at_ms = 0;
        }
    }

    /// Status snapshot for UI, given the current clock.
    pub fn status(&self, now_ms: u64) -> ReloadStatus {
        if let Some(kind) = self.in_flight {
            return ReloadStatus::Running { kind };
        }
        if let Some(pending) = self.pending {
            return ReloadStatus::Pending {
                kind: pending.kind,
                due_in_ms: pending.due_at_ms.saturating_sub(now_ms),
            };
        }
        ReloadStatus::Idle
    }
}

fn merge_kinds(existing: ReloadKind, incoming: ReloadKind) -> ReloadKind {
    match (existing, incoming) {
        (ReloadKind::HotRestart, _) | (_, ReloadKind::HotRestart) => ReloadKind::HotRestart,
        _ => ReloadKind::HotReload,
    }
}

/// Result payload returned by the Flutter daemon for `app.restart`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationResult {
    #[serde(default)]
    pub code: i32,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub fatal: bool,
}

impl OperationResult {
    pub fn is_ok(&self) -> bool {
        self.code == 0
    }

    pub fn success_message(&self, kind: ReloadKind) -> String {
        if self.message.trim().is_empty() {
            kind.label().to_string()
        } else {
            self.message.trim().to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn policy_maps_to_save_actions() {
        assert_eq!(SaveAction::from_policy(HotReloadOnSave::Off), SaveAction::Ignore);
        assert_eq!(
            SaveAction::from_policy(HotReloadOnSave::ManualOnly),
            SaveAction::Ignore
        );
        assert_eq!(SaveAction::from_policy(HotReloadOnSave::Reload), SaveAction::Reload);
        assert_eq!(
            SaveAction::from_policy(HotReloadOnSave::Restart),
            SaveAction::Restart
        );
    }

    #[test]
    fn only_project_dart_sources_trigger_save_actions() {
        let root = PathBuf::from("/work/app");
        let main = PathBuf::from("/work/app/lib/main.dart");
        assert_eq!(
            action_for_save(HotReloadOnSave::Reload, &main, Some(&root)),
            SaveAction::Reload
        );
        assert_eq!(
            action_for_save(HotReloadOnSave::Reload, Path::new("/work/app/pubspec.yaml"), Some(&root)),
            SaveAction::Ignore
        );
        assert_eq!(
            action_for_save(
                HotReloadOnSave::Reload,
                Path::new("/work/app/build/foo.dart"),
                Some(&root)
            ),
            SaveAction::Ignore
        );
        assert_eq!(
            action_for_save(
                HotReloadOnSave::Reload,
                Path::new("/work/app/.dart_tool/flutter_build/x.dart"),
                Some(&root)
            ),
            SaveAction::Ignore
        );
        assert_eq!(
            action_for_save(
                HotReloadOnSave::Reload,
                Path::new("/work/other/lib/x.dart"),
                Some(&root)
            ),
            SaveAction::Ignore
        );
        assert_eq!(
            action_for_save(HotReloadOnSave::Off, &main, Some(&root)),
            SaveAction::Ignore
        );
        assert_eq!(
            action_for_save(HotReloadOnSave::ManualOnly, &main, Some(&root)),
            SaveAction::Ignore
        );
    }

    #[test]
    fn burst_of_saves_debounces_into_single_reload() {
        let mut debouncer = ReloadDebouncer::with_debounce_ms(300);
        debouncer.request(ReloadKind::HotReload, 1_000);
        debouncer.request(ReloadKind::HotReload, 1_100);
        debouncer.request(ReloadKind::HotReload, 1_250);

        // Trailing-edge: the last save at 1250 pushes the deadline to 1550.
        assert_eq!(debouncer.poll(1_200), None);
        assert_eq!(debouncer.poll(1_549), None);
        assert_eq!(debouncer.status(1_549).is_busy(), true);
        assert_eq!(debouncer.poll(1_550), Some(ReloadKind::HotReload));
        // Only once.
        assert_eq!(debouncer.poll(2_000), None);
        assert!(debouncer.is_in_flight());
        debouncer.complete();
        assert_eq!(debouncer.poll(2_000), None);
        assert_eq!(debouncer.status(2_000), ReloadStatus::Idle);
    }

    #[test]
    fn restart_upgrades_pending_reload_in_same_window() {
        let mut debouncer = ReloadDebouncer::with_debounce_ms(200);
        debouncer.request(ReloadKind::HotReload, 100);
        debouncer.request(ReloadKind::HotRestart, 150);
        assert_eq!(debouncer.pending_kind(), Some(ReloadKind::HotRestart));
        assert_eq!(debouncer.pending_deadline_ms(), Some(350));

        // A later reload does not downgrade a pending full restart.
        debouncer.request(ReloadKind::HotReload, 200);
        assert_eq!(debouncer.pending_kind(), Some(ReloadKind::HotRestart));
        assert_eq!(debouncer.poll(400), Some(ReloadKind::HotRestart));

        let mut debouncer = ReloadDebouncer::with_debounce_ms(200);
        debouncer.request(ReloadKind::HotRestart, 100);
        debouncer.request(ReloadKind::HotReload, 150);
        assert_eq!(debouncer.poll(350), Some(ReloadKind::HotRestart));
    }

    #[test]
    fn saves_during_in_flight_reload_queue_one_follow_up() {
        let mut debouncer = ReloadDebouncer::with_debounce_ms(250);
        debouncer.request(ReloadKind::HotReload, 0);
        assert_eq!(debouncer.poll(250), Some(ReloadKind::HotReload));

        // Save while the first reload is running.
        debouncer.request(ReloadKind::HotReload, 300);
        debouncer.request(ReloadKind::HotRestart, 350);
        // Cannot overlap even after the debounce deadline passes.
        assert_eq!(debouncer.poll(10_000), None);
        assert_eq!(debouncer.status(400).short_label(), "Hot Reload");

        // Completing the first action releases the queued (already due) one.
        debouncer.complete();
        assert_eq!(debouncer.poll(10_000), Some(ReloadKind::HotRestart));
        debouncer.complete();
        assert_eq!(debouncer.poll(20_000), None);
    }

    #[test]
    fn cancel_and_flush_pending() {
        let mut debouncer = ReloadDebouncer::with_debounce_ms(500);
        debouncer.request(ReloadKind::HotReload, 0);
        debouncer.cancel_pending();
        assert_eq!(debouncer.poll(1_000), None);

        debouncer.request(ReloadKind::HotReload, 0);
        debouncer.flush_pending();
        assert_eq!(debouncer.poll(0), Some(ReloadKind::HotReload));
        debouncer.complete();
        debouncer.request(ReloadKind::HotReload, 5_000);
        assert!(matches!(
            debouncer.status(5_000),
            ReloadStatus::Pending { due_in_ms: 500, .. }
        ));
    }

    #[test]
    fn operation_result_parses_daemon_payload() {
        let ok: OperationResult = serde_json::from_str(r#"{"code":0,"message":""}"#).unwrap();
        assert!(ok.is_ok());
        assert_eq!(ok.success_message(ReloadKind::HotReload), "Hot Reload");

        let failed: OperationResult =
            serde_json::from_str(r#"{"code":1,"message":"compile error","fatal":true}"#).unwrap();
        assert!(!failed.is_ok());
        assert!(failed.fatal);
        assert_eq!(failed.success_message(ReloadKind::HotRestart), "compile error");
    }
}

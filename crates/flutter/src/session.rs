//! Flutter run session: process launch, machine-protocol request correlation,
//! app lifecycle events, reload debouncing and disconnect recovery.
//!
//! [`SessionState`] is a pure state machine driven by protocol messages and an
//! explicit millisecond clock. [`FlutterSession`] wires it to a real
//! `flutter run --machine` child process.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::devices::Device;
use crate::logs::{PackageConfig, entry_from_app_log};
use crate::process::{CommandSpec, ProcessEvent, RunningProcess};
use crate::protocol::{
    AppIdParams, CallServiceExtensionParams, DaemonEvent, DaemonMessage, LineDecoder,
    ProtocolError, RequestId, RestartParams, encode_error_response, encode_response,
    format_error, methods,
};
use crate::reload::{
    OperationResult, ReloadDebouncer, ReloadKind, ReloadStatus, action_for_save,
};
use crate::sdk::FlutterSdk;
use crate::settings::HotReloadOnSave;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    #[default]
    Debug,
    Profile,
    Release,
}

impl RunMode {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Debug => "--debug",
            Self::Profile => "--profile",
            Self::Release => "--release",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Profile => "profile",
            Self::Release => "release",
        }
    }
}

/// Everything needed to spawn `flutter run --machine` for a project.
#[derive(Debug, Clone)]
pub struct FlutterRunSpec {
    pub sdk: FlutterSdk,
    pub project_root: PathBuf,
    pub device_id: Option<String>,
    /// `--target`, defaults to Flutter's `lib/main.dart`.
    pub target: Option<String>,
    pub flavor: Option<String>,
    pub mode: RunMode,
    pub start_paused: bool,
    pub route: Option<String>,
    pub extra_args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl FlutterRunSpec {
    pub fn new(sdk: FlutterSdk, project_root: impl Into<PathBuf>) -> Self {
        Self {
            sdk,
            project_root: project_root.into(),
            device_id: None,
            target: None,
            flavor: None,
            mode: RunMode::Debug,
            start_paused: false,
            route: None,
            extra_args: Vec::new(),
            env: Vec::new(),
        }
    }

    pub fn device(mut self, device_id: impl Into<String>) -> Self {
        self.device_id = Some(device_id.into());
        self
    }

    pub fn target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }

    pub fn mode(mut self, mode: RunMode) -> Self {
        self.mode = mode;
        self
    }

    /// Command-line arguments after the `flutter` executable.
    pub fn flutter_args(&self) -> Vec<String> {
        let mut args = vec!["run".to_string(), "--machine".to_string()];
        if let Some(device_id) = self.device_id.as_ref().filter(|d| !d.is_empty()) {
            args.push("--device-id".into());
            args.push(device_id.clone());
        }
        if let Some(target) = self.target.as_ref().filter(|t| !t.is_empty()) {
            args.push("--target".into());
            args.push(target.clone());
        }
        if let Some(flavor) = self.flavor.as_ref().filter(|f| !f.is_empty()) {
            args.push("--flavor".into());
            args.push(flavor.clone());
        }
        args.push(self.mode.flag().to_string());
        if self.start_paused {
            args.push("--start-paused".into());
        }
        if let Some(route) = self.route.as_ref().filter(|r| !r.is_empty()) {
            args.push("--route".into());
            args.push(route.clone());
        }
        args.extend(self.extra_args.iter().cloned());
        args
    }

    pub fn command_spec(&self) -> CommandSpec {
        let mut spec = CommandSpec::new(&self.sdk.flutter_bin)
            .args(self.flutter_args())
            .cwd(&self.project_root);
        // Match `FlutterSdk::command` PATH handling so the bundled Dart wins.
        let mut path_entries = vec![self.sdk.root.join("bin")];
        if let Some(existing) = std::env::var_os("PATH") {
            path_entries.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(path_entries) {
            spec = spec.env("PATH", joined.to_string_lossy().into_owned());
        }
        spec = spec.env("FLUTTER_ROOT", self.sdk.root.to_string_lossy().into_owned());
        for (key, value) in &self.env {
            spec = spec.env(key.clone(), value.clone());
        }
        spec
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionPhase {
    /// Process spawned; waiting for `app.start` / `app.started`.
    Starting,
    /// Application is running and accepting reloads.
    Running,
    /// `app.stop` / `app.detach` was sent and we await confirmation/exit.
    Stopping,
    /// Stopped on request.
    Stopped,
    /// Process exited or app stopped unexpectedly; a new run is required.
    Disconnected { reason: String },
    /// Launch failed before the application started.
    Failed { message: String },
}

impl SessionPhase {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }

    pub fn is_disconnected(&self) -> bool {
        matches!(self, Self::Disconnected { .. } | Self::Failed { .. })
    }

    pub fn label(&self) -> String {
        match self {
            Self::Starting => "Starting".into(),
            Self::Running => "Running".into(),
            Self::Stopping => "Stopping".into(),
            Self::Stopped => "Stopped".into(),
            Self::Disconnected { .. } => "Disconnected".into(),
            Self::Failed { .. } => "Failed".into(),
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Disconnected { reason } => Some(reason),
            Self::Failed { message } => Some(message),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressState {
    pub message: String,
    pub percent: Option<u8>,
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestKind {
    Reload(ReloadKind),
    Stop,
    Detach,
    ServiceExtension(String),
    Other(String),
}

impl RequestKind {
    pub fn label(&self) -> &str {
        match self {
            Self::Reload(ReloadKind::HotReload) => "Hot Reload",
            Self::Reload(ReloadKind::HotRestart) => "Hot Restart",
            Self::Stop => "Stop",
            Self::Detach => "Detach",
            Self::ServiceExtension(method) | Self::Other(method) => method.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct PendingRequest {
    method: String,
    kind: RequestKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub phase: SessionPhase,
    pub app_id: Option<String>,
    pub device_id: Option<String>,
    pub project_dir: Option<PathBuf>,
    pub started: bool,
    pub supports_restart: bool,
    pub launch_mode: Option<String>,
    pub build_mode: Option<String>,
    pub debug_port: Option<u16>,
    pub vm_service_ws_uri: Option<String>,
    pub vm_service_base_uri: Option<String>,
    pub devtools_uri: Option<String>,
    pub dtd_uri: Option<String>,
    pub progress: Option<ProgressState>,
    pub reload_status: ReloadStatus,
}

impl SessionSnapshot {
    pub fn is_running(&self) -> bool {
        self.phase == SessionPhase::Running
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    PhaseChanged(SessionPhase),
    AppStarted {
        app_id: String,
    },
    DebugPort {
        port: Option<u16>,
        ws_uri: String,
        base_uri: Option<String>,
    },
    DevToolsUri(String),
    DtdUri(String),
    Progress(ProgressState),
    ReloadStatus(ReloadStatus),
    RequestCompleted {
        id: u64,
        method: String,
        kind: RequestKind,
        result: Value,
    },
    RequestFailed {
        id: u64,
        method: String,
        kind: RequestKind,
        error: String,
        disconnected: bool,
    },
    /// The Flutter tool sent a reverse request that must be answered.
    ReverseRequest {
        id: RequestId,
        method: String,
        params: Value,
    },
    /// Any daemon event that is not otherwise modeled (logs, device events…).
    Daemon(DaemonEvent),
    /// Raw stderr line from the `flutter run` process.
    Stderr(String),
    ProtocolError(String),
    Exited {
        code: Option<i32>,
        success: bool,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("Flutter session is not running")]
    NotRunning,
    #[error("Flutter session disconnected: {0}")]
    Disconnected(String),
    #[error("Flutter application has not started yet")]
    AppNotStarted,
    #[error("Flutter protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("failed to write to flutter run: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to launch flutter run: {0}")]
    Spawn(String),
}

/// Pure session state machine (no processes, clocks or UI).
#[derive(Debug, Clone)]
pub struct SessionState {
    phase: SessionPhase,
    app_id: Option<String>,
    device_id: Option<String>,
    project_dir: Option<PathBuf>,
    started: bool,
    supports_restart: bool,
    launch_mode: Option<String>,
    build_mode: Option<String>,
    debug_port: Option<u16>,
    vm_service_ws_uri: Option<String>,
    vm_service_base_uri: Option<String>,
    devtools_uri: Option<String>,
    dtd_uri: Option<String>,
    progress: Option<ProgressState>,
    reload_status: ReloadStatus,
    debouncer: ReloadDebouncer,
    next_request_id: u64,
    pending: BTreeMap<u64, PendingRequest>,
}

impl SessionState {
    pub fn new(debounce_ms: u64) -> Self {
        Self {
            phase: SessionPhase::Starting,
            app_id: None,
            device_id: None,
            project_dir: None,
            started: false,
            supports_restart: false,
            launch_mode: None,
            build_mode: None,
            debug_port: None,
            vm_service_ws_uri: None,
            vm_service_base_uri: None,
            devtools_uri: None,
            dtd_uri: None,
            progress: None,
            reload_status: ReloadStatus::Idle,
            debouncer: ReloadDebouncer::with_debounce_ms(debounce_ms),
            next_request_id: 0,
            pending: BTreeMap::new(),
        }
    }

    pub fn phase(&self) -> &SessionPhase {
        &self.phase
    }

    pub fn app_id(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    pub fn debouncer(&self) -> &ReloadDebouncer {
        &self.debouncer
    }

    pub fn set_debounce_ms(&mut self, debounce_ms: u64) {
        self.debouncer.set_debounce_ms(debounce_ms);
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn reload_status(&self) -> &ReloadStatus {
        &self.reload_status
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            phase: self.phase.clone(),
            app_id: self.app_id.clone(),
            device_id: self.device_id.clone(),
            project_dir: self.project_dir.clone(),
            started: self.started,
            supports_restart: self.supports_restart,
            launch_mode: self.launch_mode.clone(),
            build_mode: self.build_mode.clone(),
            debug_port: self.debug_port,
            vm_service_ws_uri: self.vm_service_ws_uri.clone(),
            vm_service_base_uri: self.vm_service_base_uri.clone(),
            devtools_uri: self.devtools_uri.clone(),
            dtd_uri: self.dtd_uri.clone(),
            progress: self.progress.clone(),
            reload_status: self.reload_status.clone(),
        }
    }

    /// Prepare this state machine for a fresh `flutter run` process.
    ///
    /// Any stale pending requests from the previous run are failed first. The
    /// configured debounce interval is preserved.
    pub fn begin_run(&mut self) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        let pending = std::mem::take(&mut self.pending);
        for (id, request) in pending {
            events.push(SessionEvent::RequestFailed {
                id,
                method: request.method,
                kind: request.kind,
                error: "Flutter session was restarted".into(),
                disconnected: true,
            });
        }

        let debounce_ms = self.debouncer.debounce_ms();
        self.phase = SessionPhase::Starting;
        self.app_id = None;
        self.device_id = None;
        self.project_dir = None;
        self.started = false;
        self.supports_restart = false;
        self.launch_mode = None;
        self.build_mode = None;
        self.debug_port = None;
        self.vm_service_ws_uri = None;
        self.vm_service_base_uri = None;
        self.devtools_uri = None;
        self.dtd_uri = None;
        self.progress = None;
        self.reload_status = ReloadStatus::Idle;
        self.debouncer = ReloadDebouncer::with_debounce_ms(debounce_ms);
        self.next_request_id = 0;

        events.push(SessionEvent::PhaseChanged(self.phase.clone()));
        events
    }

    fn ensure_alive(&self) -> Result<(), SessionError> {
        match &self.phase {
            SessionPhase::Starting | SessionPhase::Running => Ok(()),
            SessionPhase::Disconnected { reason } => {
                Err(SessionError::Disconnected(reason.clone()))
            }
            SessionPhase::Failed { message } => Err(SessionError::Disconnected(message.clone())),
            SessionPhase::Stopping | SessionPhase::Stopped => Err(SessionError::NotRunning),
        }
    }

    fn app_id_for_request(&self) -> Result<String, SessionError> {
        self.ensure_alive()?;
        self.app_id.clone().ok_or(SessionError::AppNotStarted)
    }

    fn insert_request(
        &mut self,
        method: &str,
        params: Option<&Value>,
        kind: RequestKind,
    ) -> Result<(u64, String), SessionError> {
        self.next_request_id += 1;
        let id = self.next_request_id;
        let line = crate::protocol::encode_request(id, method, params)?;
        self.pending.insert(
            id,
            PendingRequest {
                method: method.to_string(),
                kind,
            },
        );
        Ok((id, line))
    }

    /// Register an arbitrary request. Mostly useful for daemon methods and
    /// tests; higher-level callers should use the typed helpers below.
    pub fn register_request(
        &mut self,
        method: &str,
        params: Option<&Value>,
        kind: RequestKind,
    ) -> Result<(u64, String), SessionError> {
        self.ensure_alive()?;
        self.insert_request(method, params, kind)
    }

    pub fn request_reload(&mut self, kind: ReloadKind) -> Result<(u64, String), SessionError> {
        let app_id = self.app_id_for_request()?;
        let params = serde_json::to_value(RestartParams {
            app_id,
            full_restart: kind.full_restart(),
            pause: false,
            reason: Some("zed".into()),
            debounce: false,
        })
        .map_err(ProtocolError::from)?;
        let result = self.insert_request(methods::APP_RESTART, Some(&params), RequestKind::Reload(kind));
        if result.is_ok() {
            self.reload_status = ReloadStatus::Running { kind };
        }
        result
    }

    pub fn request_stop(&mut self) -> Result<(u64, String), SessionError> {
        let app_id = self.app_id_for_request()?;
        let params = serde_json::to_value(AppIdParams::new(app_id)).map_err(ProtocolError::from)?;
        let result = self.insert_request(methods::APP_STOP, Some(&params), RequestKind::Stop);
        if result.is_ok() {
            self.phase = SessionPhase::Stopping;
            self.debouncer.cancel_pending();
        }
        result
    }

    pub fn request_detach(&mut self) -> Result<(u64, String), SessionError> {
        let app_id = self.app_id_for_request()?;
        let params = serde_json::to_value(AppIdParams::new(app_id)).map_err(ProtocolError::from)?;
        let result = self.insert_request(methods::APP_DETACH, Some(&params), RequestKind::Detach);
        if result.is_ok() {
            self.phase = SessionPhase::Stopping;
            self.debouncer.cancel_pending();
        }
        result
    }

    pub fn request_service_extension(
        &mut self,
        method_name: &str,
        params: Map<String, Value>,
    ) -> Result<(u64, String), SessionError> {
        let app_id = self.app_id_for_request()?;
        let request = CallServiceExtensionParams {
            app_id,
            method_name: method_name.to_string(),
            params,
        };
        let value = serde_json::to_value(request).map_err(ProtocolError::from)?;
        self.insert_request(
            methods::APP_CALL_SERVICE_EXTENSION,
            Some(&value),
            RequestKind::ServiceExtension(method_name.to_string()),
        )
    }

    /// Debounced save handling. Returns the kind scheduled, if any.
    pub fn schedule_save(
        &mut self,
        policy: HotReloadOnSave,
        path: &Path,
        project_root: Option<&Path>,
        now_ms: u64,
    ) -> Option<ReloadKind> {
        if self.phase != SessionPhase::Running || self.app_id.is_none() {
            return None;
        }
        let action = action_for_save(policy, path, project_root);
        let kind = action.kind()?;
        self.debouncer.request(kind, now_ms);
        self.reload_status = self.debouncer.status(now_ms);
        Some(kind)
    }

    /// Emit the due debounced reload, if any. Returns the request id and encoded
    /// line that the caller must write to the Flutter process.
    pub fn tick(&mut self, now_ms: u64) -> Result<Option<(u64, String)>, SessionError> {
        if self.phase != SessionPhase::Running || self.app_id.is_none() {
            return Ok(None);
        }
        let status = self.debouncer.status(now_ms);
        if matches!(status, ReloadStatus::Pending { .. } | ReloadStatus::Running { .. }) {
            self.reload_status = status;
        }
        let Some(kind) = self.debouncer.poll(now_ms) else {
            return Ok(None);
        };
        match self.request_reload(kind) {
            Ok(pair) => {
                self.reload_status = ReloadStatus::Running { kind };
                Ok(Some(pair))
            }
            Err(err) => {
                self.debouncer.complete();
                self.reload_status = ReloadStatus::Failed {
                    kind,
                    message: err.to_string(),
                };
                Err(err)
            }
        }
    }

    /// Handle one decoded protocol message.
    pub fn handle_message(
        &mut self,
        message: DaemonMessage,
        now_ms: u64,
    ) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        match message {
            DaemonMessage::Response { id, result } => {
                self.handle_response(id, result, now_ms, &mut events);
            }
            DaemonMessage::Error { id, error, trace } => {
                self.handle_error_response(id, format_error(&error), trace, now_ms, &mut events);
            }
            DaemonMessage::Event { event, params } => {
                self.handle_event(&event, params, &mut events);
            }
            DaemonMessage::ReverseRequest { id, method, params } => {
                events.push(SessionEvent::ReverseRequest { id, method, params });
            }
            DaemonMessage::Unknown(_) => {}
        }
        events
    }

    fn handle_response(
        &mut self,
        id: RequestId,
        result: Value,
        now_ms: u64,
        events: &mut Vec<SessionEvent>,
    ) {
        let RequestId::Number(number) = id else {
            return;
        };
        let Some(pending) = self.pending.remove(&number) else {
            return;
        };

        match pending.kind {
            RequestKind::Reload(kind) => {
                self.debouncer.complete();
                let operation: OperationResult = serde_json::from_value(result.clone())
                    .unwrap_or_else(|_| OperationResult {
                        code: 1,
                        message: format!("unexpected app.restart result: {result}"),
                        fatal: false,
                    });
                if operation.is_ok() {
                    let message = operation.success_message(kind);
                    self.reload_status = ReloadStatus::Succeeded {
                        kind,
                        message: message.clone(),
                    };
                    events.push(SessionEvent::RequestCompleted {
                        id: number,
                        method: pending.method,
                        kind: RequestKind::Reload(kind),
                        result,
                    });
                } else {
                    let error = if operation.message.trim().is_empty() {
                        format!("{} failed with code {}", kind.label(), operation.code)
                    } else {
                        operation.message.clone()
                    };
                    self.reload_status = ReloadStatus::Failed {
                        kind,
                        message: error.clone(),
                    };
                    events.push(SessionEvent::RequestFailed {
                        id: number,
                        method: pending.method,
                        kind: RequestKind::Reload(kind),
                        error,
                        disconnected: false,
                    });
                }
                // A save may have queued another reload while this one ran.
                if self.debouncer.pending_kind().is_some() {
                    self.reload_status = self.debouncer.status(now_ms);
                }
                events.push(SessionEvent::ReloadStatus(self.reload_status.clone()));
            }
            RequestKind::Stop | RequestKind::Detach => {
                events.push(SessionEvent::RequestCompleted {
                    id: number,
                    method: pending.method,
                    kind: pending.kind,
                    result,
                });
                self.complete_stop(events);
            }
            kind => {
                events.push(SessionEvent::RequestCompleted {
                    id: number,
                    method: pending.method,
                    kind,
                    result,
                });
            }
        }
    }

    fn handle_error_response(
        &mut self,
        id: RequestId,
        error: String,
        _trace: Option<String>,
        now_ms: u64,
        events: &mut Vec<SessionEvent>,
    ) {
        let RequestId::Number(number) = id else {
            return;
        };
        let Some(pending) = self.pending.remove(&number) else {
            return;
        };

        match pending.kind {
            RequestKind::Reload(kind) => {
                self.debouncer.complete();
                self.reload_status = ReloadStatus::Failed {
                    kind,
                    message: error.clone(),
                };
                if self.debouncer.pending_kind().is_some() {
                    self.reload_status = self.debouncer.status(now_ms);
                }
                events.push(SessionEvent::RequestFailed {
                    id: number,
                    method: pending.method,
                    kind: RequestKind::Reload(kind),
                    error,
                    disconnected: false,
                });
                events.push(SessionEvent::ReloadStatus(self.reload_status.clone()));
            }
            RequestKind::Stop | RequestKind::Detach => {
                if self.phase == SessionPhase::Stopping {
                    self.phase = if self.started {
                        SessionPhase::Running
                    } else {
                        SessionPhase::Starting
                    };
                    events.push(SessionEvent::PhaseChanged(self.phase.clone()));
                }
                events.push(SessionEvent::RequestFailed {
                    id: number,
                    method: pending.method,
                    kind: pending.kind,
                    error,
                    disconnected: false,
                });
            }
            kind => {
                events.push(SessionEvent::RequestFailed {
                    id: number,
                    method: pending.method,
                    kind,
                    error,
                    disconnected: false,
                });
            }
        }
    }

    fn handle_event(&mut self, event: &str, params: Value, events: &mut Vec<SessionEvent>) {
        let parsed = DaemonEvent::parse(event, params);
        match parsed {
            DaemonEvent::AppStart(start) => {
                self.app_id = Some(start.app_id.clone());
                self.device_id = Some(start.device_id.clone());
                self.project_dir = start.directory.as_ref().map(PathBuf::from);
                self.supports_restart = start.supports_restart;
                self.launch_mode = start.launch_mode.clone();
                self.build_mode = start.mode.clone();
                events.push(SessionEvent::Daemon(DaemonEvent::AppStart(start)));
            }
            DaemonEvent::AppStarted { app_id } => {
                self.started = true;
                if self.phase == SessionPhase::Starting {
                    self.phase = SessionPhase::Running;
                    events.push(SessionEvent::PhaseChanged(self.phase.clone()));
                }
                events.push(SessionEvent::AppStarted { app_id });
            }
            DaemonEvent::AppDebugPort(port) => {
                if self.belongs_to_current_app(&port.app_id) {
                    self.debug_port = port.port;
                    self.vm_service_ws_uri = Some(port.ws_uri.clone());
                    self.vm_service_base_uri = port.base_uri.clone();
                    events.push(SessionEvent::DebugPort {
                        port: port.port,
                        ws_uri: port.ws_uri,
                        base_uri: port.base_uri,
                    });
                }
            }
            DaemonEvent::AppDevTools { app_id, uri } => {
                if self.belongs_to_current_app(&app_id) {
                    self.devtools_uri = Some(uri.clone());
                    events.push(SessionEvent::DevToolsUri(uri));
                }
            }
            DaemonEvent::AppDtd { app_id, uri } => {
                if self.belongs_to_current_app(&app_id) {
                    self.dtd_uri = Some(uri.clone());
                    events.push(SessionEvent::DtdUri(uri));
                }
            }
            DaemonEvent::AppProgress(progress) => {
                if self.belongs_to_current_app(&progress.app_id) {
                    let state = ProgressState {
                        message: progress.message.clone(),
                        percent: progress.percent(),
                        finished: progress.finished,
                    };
                    self.progress = Some(state.clone());
                    events.push(SessionEvent::Progress(state));
                }
            }
            DaemonEvent::AppLog { .. } => {
                events.push(SessionEvent::Daemon(parsed));
            }
            DaemonEvent::AppStop { app_id, error } => {
                if self.belongs_to_current_app(&app_id) {
                    self.handle_app_stop(error, events);
                }
            }
            other => events.push(SessionEvent::Daemon(other)),
        }
    }

    fn belongs_to_current_app(&self, app_id: &str) -> bool {
        match &self.app_id {
            Some(current) => app_id.is_empty() || current == app_id,
            None => false,
        }
    }

    fn clear_app_runtime(&mut self) {
        self.app_id = None;
        self.started = false;
        self.debug_port = None;
        self.vm_service_ws_uri = None;
        self.vm_service_base_uri = None;
        self.devtools_uri = None;
        self.dtd_uri = None;
        self.progress = None;
        self.debouncer.cancel_pending();
        self.debouncer.complete();
    }

    /// Transition to `Stopped`, satisfying stop/detach requests and failing any
    /// other in-flight work.
    fn complete_stop(&mut self, events: &mut Vec<SessionEvent>) {
        let pending = std::mem::take(&mut self.pending);
        for (id, request) in pending {
            match request.kind {
                RequestKind::Stop | RequestKind::Detach => {
                    events.push(SessionEvent::RequestCompleted {
                        id,
                        method: request.method,
                        kind: request.kind,
                        result: Value::Null,
                    });
                }
                kind => {
                    events.push(SessionEvent::RequestFailed {
                        id,
                        method: request.method,
                        kind,
                        error: "Flutter application stopped".into(),
                        disconnected: false,
                    });
                }
            }
        }
        self.phase = SessionPhase::Stopped;
        self.clear_app_runtime();
        self.reload_status = ReloadStatus::Idle;
        events.push(SessionEvent::PhaseChanged(self.phase.clone()));
        events.push(SessionEvent::ReloadStatus(self.reload_status.clone()));
    }

    fn handle_app_stop(&mut self, error: Option<String>, events: &mut Vec<SessionEvent>) {
        match self.phase.clone() {
            SessionPhase::Stopping => {
                self.complete_stop(events);
            }
            SessionPhase::Stopped | SessionPhase::Disconnected { .. } | SessionPhase::Failed { .. } => {
            }
            SessionPhase::Starting => {
                let reason = error.unwrap_or_else(|| "Flutter application stopped during startup".into());
                self.disconnect(reason, true, events);
            }
            SessionPhase::Running => {
                let reason = error.unwrap_or_else(|| "Flutter application stopped unexpectedly".into());
                self.disconnect(reason, false, events);
            }
        }
    }

    /// Handle process exit. Expected exits after `app.stop`/`kill` become
    /// `Stopped`; unexpected exits become `Disconnected` (or `Failed` before
    /// the app ever started) and fail every pending request.
    pub fn on_process_exit(&mut self, code: Option<i32>, success: bool) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        match self.phase.clone() {
            SessionPhase::Stopping => {
                self.complete_stop(&mut events);
            }
            SessionPhase::Stopped
            | SessionPhase::Disconnected { .. }
            | SessionPhase::Failed { .. } => {}
            SessionPhase::Starting => {
                let reason = format!(
                    "flutter run exited before the app started ({})",
                    describe_exit(code, success)
                );
                self.disconnect(reason, true, &mut events);
            }
            SessionPhase::Running => {
                let reason = format!(
                    "flutter run exited unexpectedly ({})",
                    describe_exit(code, success)
                );
                self.disconnect(reason, false, &mut events);
            }
        }
        events
    }

    fn disconnect(
        &mut self,
        reason: String,
        failed: bool,
        events: &mut Vec<SessionEvent>,
    ) {
        let new_phase = if failed {
            SessionPhase::Failed {
                message: reason.clone(),
            }
        } else {
            SessionPhase::Disconnected {
                reason: reason.clone(),
            }
        };
        let changed = self.phase != new_phase;
        self.phase = new_phase;
        self.app_id = None;
        self.started = false;
        self.debug_port = None;
        self.vm_service_ws_uri = None;
        self.vm_service_base_uri = None;
        self.devtools_uri = None;
        self.dtd_uri = None;
        self.progress = None;
        self.debouncer.cancel_pending();
        self.debouncer.complete();
        self.reload_status = ReloadStatus::Disconnected {
            reason: reason.clone(),
        };
        if changed {
            events.push(SessionEvent::PhaseChanged(self.phase.clone()));
        }
        events.push(SessionEvent::ReloadStatus(self.reload_status.clone()));

        let pending = std::mem::take(&mut self.pending);
        for (id, request) in pending {
            events.push(SessionEvent::RequestFailed {
                id,
                method: request.method,
                kind: request.kind,
                error: reason.clone(),
                disconnected: true,
            });
        }
    }
}

fn describe_exit(code: Option<i32>, success: bool) -> String {
    match (code, success) {
        (Some(0), true) => "exit code 0".into(),
        (Some(code), _) => format!("exit code {code}"),
        (None, true) => "terminated by signal".into(),
        (None, false) => "terminated".into(),
    }
}

/// A live `flutter run --machine` process coupled to [`SessionState`].
pub struct FlutterSession {
    state: SessionState,
    process: Option<RunningProcess>,
    decoder: LineDecoder,
    queued: VecDeque<SessionEvent>,
    started_at: Instant,
    package_config: Option<PackageConfig>,
}

impl FlutterSession {
    /// Spawn `flutter run --machine` according to `spec`.
    pub fn launch(spec: &FlutterRunSpec, debounce_ms: u64) -> Result<Self, SessionError> {
        let command = spec.command_spec();
        let process = RunningProcess::spawn(&command)
            .map_err(|err| SessionError::Spawn(format!("{}: {err}", command.display_command())))?;
        let package_config = PackageConfig::load(&spec.project_root).ok();
        Ok(Self {
            state: SessionState::new(debounce_ms),
            process: Some(process),
            decoder: LineDecoder::new(),
            queued: VecDeque::new(),
            started_at: Instant::now(),
            package_config,
        })
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut SessionState {
        &mut self.state
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.state.snapshot()
    }

    pub fn package_config(&self) -> Option<&PackageConfig> {
        self.package_config.as_ref()
    }

    pub fn now_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
    }

    /// Launch spec for a run target chosen from a device list.
    pub fn launch_for_device(
        spec: &FlutterRunSpec,
        device: &Device,
        debounce_ms: u64,
    ) -> Result<Self, SessionError> {
        let mut spec = spec.clone();
        spec.device_id = Some(device.id.clone());
        Self::launch(&spec, debounce_ms)
    }

    fn write_line(&mut self, line: String) -> Result<(), SessionError> {
        let Some(process) = self.process.as_ref() else {
            return Err(self.handle_missing_process());
        };
        match process.send_line(&line) {
            Ok(()) => Ok(()),
            Err(err) => {
                self.fail_process();
                Err(SessionError::Io(err))
            }
        }
    }

    fn handle_missing_process(&mut self) -> SessionError {
        match &self.state.phase {
            SessionPhase::Disconnected { reason } => {
                SessionError::Disconnected(reason.clone())
            }
            SessionPhase::Failed { message } => SessionError::Disconnected(message.clone()),
            _ => {
                let events = self.state.on_process_exit(None, false);
                self.queued.extend(events);
                match &self.state.phase {
                    SessionPhase::Disconnected { reason } => {
                        SessionError::Disconnected(reason.clone())
                    }
                    _ => SessionError::NotRunning,
                }
            }
        }
    }

    fn fail_process(&mut self) {
        let events = self.state.on_process_exit(None, false);
        self.queued.extend(events);
        self.process = None;
    }

    pub fn request_reload(&mut self, kind: ReloadKind) -> Result<u64, SessionError> {
        let (id, line) = self.state.request_reload(kind)?;
        self.write_line(line)?;
        Ok(id)
    }

    pub fn request_stop(&mut self) -> Result<u64, SessionError> {
        let (id, line) = self.state.request_stop()?;
        self.write_line(line)?;
        Ok(id)
    }

    pub fn request_detach(&mut self) -> Result<u64, SessionError> {
        let (id, line) = self.state.request_detach()?;
        self.write_line(line)?;
        Ok(id)
    }

    pub fn request_service_extension(
        &mut self,
        method_name: &str,
        params: Map<String, Value>,
    ) -> Result<u64, SessionError> {
        let (id, line) = self.state.request_service_extension(method_name, params)?;
        self.write_line(line)?;
        Ok(id)
    }

    pub fn schedule_save(
        &mut self,
        policy: HotReloadOnSave,
        path: &Path,
        project_root: Option<&Path>,
    ) -> Option<ReloadKind> {
        self.state
            .schedule_save(policy, path, project_root, self.now_ms())
    }

    /// Advance debounce timers and send any due reload request.
    pub fn tick(&mut self) -> Result<Option<u64>, SessionError> {
        self.tick_at(self.now_ms())
    }

    pub fn tick_at(&mut self, now_ms: u64) -> Result<Option<u64>, SessionError> {
        let Some((id, line)) = self.state.tick(now_ms)? else {
            return Ok(None);
        };
        self.write_line(line)?;
        Ok(Some(id))
    }

    /// Terminate the child process directly (window close, force stop).
    pub fn kill(&mut self) {
        if let Some(process) = self.process.as_ref() {
            let _ = process.kill();
        }
    }

    pub fn is_process_alive(&self) -> bool {
        self.process.is_some()
    }

    /// PID of the hosted `flutter run` child process, if still tracked.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().and_then(|process| process.pid())
    }

    /// Feed one background-process event into the state machine and queue the
    /// resulting session events.
    fn process_event(&mut self, event: ProcessEvent) {
        match event {
            ProcessEvent::Stdout(line) => {
                let now = self.now_ms();
                let chunk = format!("{line}\n");
                for message in self.decoder.feed(&chunk) {
                    match message {
                        Ok(message) => {
                            let events = self.state.handle_message(message, now);
                            self.respond_to_reverse_requests(&events);
                            self.queued.extend(events);
                        }
                        Err(err) => {
                            self.queued.push_back(SessionEvent::ProtocolError(err.to_string()));
                        }
                    }
                }
            }
            ProcessEvent::Stderr(line) => {
                self.queued.push_back(SessionEvent::Stderr(line));
            }
            ProcessEvent::Exited { code, success } => {
                let events = self.state.on_process_exit(code, success);
                self.queued.extend(events);
                self.queued.push_back(SessionEvent::Exited { code, success });
                self.process = None;
                self.decoder = LineDecoder::new();
            }
        }
    }

    fn respond_to_reverse_requests(&self, events: &[SessionEvent]) {
        let Some(process) = self.process.as_ref() else {
            return;
        };
        for event in events {
            if let SessionEvent::ReverseRequest { id, method, .. } = event {
                let response = if method == "app.exposeUrl" {
                    encode_response(id, Some(&serde_json::json!({"result": Value::Null})))
                } else {
                    encode_error_response(id, "reverse request not supported by Zed", None)
                };
                if let Ok(line) = response {
                    let _ = process.send_line(&line);
                }
            }
        }
    }

    /// Try to process one pending process event.
    /// Returns `true` if a process event was consumed.
    fn pump_once(&mut self, timeout: Option<Duration>) -> bool {
        let Some(process) = self.process.as_ref() else {
            return false;
        };
        let received = match timeout {
            Some(timeout) => match process.recv_timeout(timeout) {
                Ok(event) => Ok(Some(event)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(()),
            },
            None => match process.try_recv() {
                Ok(event) => Ok(Some(event)),
                Err(std::sync::mpsc::TryRecvError::Empty) => Ok(None),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(()),
            },
        };

        match received {
            Ok(Some(event)) => {
                self.process_event(event);
                true
            }
            Ok(None) => false,
            Err(()) => {
                // Event channel closed without an Exited event; treat as exit.
                let events = self.state.on_process_exit(None, false);
                self.queued.extend(events);
                self.queued.push_back(SessionEvent::Exited {
                    code: None,
                    success: false,
                });
                self.process = None;
                true
            }
        }
    }

    /// Wait up to `timeout` for the next session event.
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<SessionEvent> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(event) = self.queued.pop_front() {
                return Some(event);
            }
            if self.process.is_none() {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                // Final non-blocking poll before giving up.
                while self.pump_once(None) {}
                return self.queued.pop_front();
            }
            let remaining = deadline.saturating_duration_since(now).min(Duration::from_millis(50));
            if self.pump_once(Some(remaining)) && self.queued.is_empty() && self.process.is_none() {
                return None;
            }
        }
    }

    /// Process everything already available without blocking.
    pub fn drain_events(&mut self) -> Vec<SessionEvent> {
        while self.pump_once(None) {}
        self.queued.drain(..).collect()
    }

    /// Queue a stderr line as a log event (used by tests and external output
    /// forwarding).
    pub fn push_stderr(&mut self, line: impl Into<String>) {
        self.queued.push_back(SessionEvent::Stderr(line.into()));
    }

    /// Convert a raw `app.log` event into a parsed log entry using the
    /// project's package config. Returns `None` for non-log events.
    pub fn log_entry(&self, event: &DaemonEvent) -> Option<crate::logs::LogEntry> {
        match event {
            DaemonEvent::AppLog { app_id, log, error } => {
                let params = serde_json::json!({
                    "appId": app_id,
                    "log": log,
                    "error": error,
                });
                let root = self.state.snapshot().project_dir;
                entry_from_app_log(&params, self.package_config.as_ref(), root.as_deref())
            }
            _ => None,
        }
    }
}

impl Drop for FlutterSession {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::LineDecoder;

    fn event_message(event: &str, params: Value) -> DaemonMessage {
        DaemonMessage::Event {
            event: event.to_string(),
            params,
        }
    }

    fn response_message(id: u64, result: Value) -> DaemonMessage {
        DaemonMessage::Response {
            id: RequestId::Number(id),
            result,
        }
    }

    fn error_message(id: u64, error: &str) -> DaemonMessage {
        DaemonMessage::Error {
            id: RequestId::Number(id),
            error: Value::from(error),
            trace: None,
        }
    }

    fn start_running(state: &mut SessionState) {
        state.begin_run();
        state.handle_message(
            event_message(
                "app.start",
                serde_json::json!({
                    "appId": "app-1",
                    "deviceId": "linux",
                    "directory": "/work/icarus",
                    "supportsRestart": true,
                    "launchMode": "run",
                    "mode": "debug"
                }),
            ),
            0,
        );
        state.handle_message(
            event_message("app.started", serde_json::json!({"appId": "app-1"})),
            0,
        );
    }

    #[test]
    fn tracks_machine_protocol_lifecycle() {
        let mut state = SessionState::new(350);
        let events = state.begin_run();
        assert!(matches!(
            events.as_slice(),
            [SessionEvent::PhaseChanged(SessionPhase::Starting)]
        ));
        assert_eq!(state.snapshot().phase, SessionPhase::Starting);

        let events = state.handle_message(
            event_message(
                "app.start",
                serde_json::json!({
                    "appId": "app-1",
                    "deviceId": "linux",
                    "directory": "/work/icarus",
                    "supportsRestart": true,
                    "launchMode": "run",
                    "mode": "debug"
                }),
            ),
            10,
        );
        assert!(matches!(events.as_slice(), [SessionEvent::Daemon(DaemonEvent::AppStart(_))]));
        assert_eq!(state.app_id(), Some("app-1"));

        let events = state.handle_message(
            event_message("app.started", serde_json::json!({"appId": "app-1"})),
            20,
        );
        assert!(events.contains(&SessionEvent::PhaseChanged(SessionPhase::Running)));
        assert!(events.contains(&SessionEvent::AppStarted { app_id: "app-1".into() }));

        let events = state.handle_message(
            event_message(
                "app.debugPort",
                serde_json::json!({
                    "appId": "app-1",
                    "port": 4321,
                    "wsUri": "ws://127.0.0.1:4321/ws",
                    "baseUri": "http://127.0.0.1:4321/"
                }),
            ),
            30,
        );
        assert_eq!(
            events,
            vec![SessionEvent::DebugPort {
                port: Some(4321),
                ws_uri: "ws://127.0.0.1:4321/ws".into(),
                base_uri: Some("http://127.0.0.1:4321/".into()),
            }]
        );

        state.handle_message(
            event_message("app.devTools", serde_json::json!({"appId":"app-1","uri":"http://127.0.0.1:9100"})),
            40,
        );
        state.handle_message(
            event_message("app.dtd", serde_json::json!({"appId":"app-1","uri":"http://127.0.0.1:9200"})),
            40,
        );
        let events = state.handle_message(
            event_message(
                "app.progress",
                serde_json::json!({"appId":"app-1","id":"run","progressId":1,"message":"Building (45%)","finished":false}),
            ),
            50,
        );
        assert!(matches!(
            events.as_slice(),
            [SessionEvent::Progress(ProgressState { percent: Some(45), finished: false, .. })]
        ));

        let snap = state.snapshot();
        assert_eq!(snap.phase, SessionPhase::Running);
        assert!(snap.started);
        assert_eq!(snap.device_id.as_deref(), Some("linux"));
        assert_eq!(snap.project_dir.as_deref(), Some(Path::new("/work/icarus")));
        assert_eq!(snap.debug_port, Some(4321));
        assert_eq!(snap.vm_service_ws_uri.as_deref(), Some("ws://127.0.0.1:4321/ws"));
        assert_eq!(snap.vm_service_base_uri.as_deref(), Some("http://127.0.0.1:4321/"));
        assert_eq!(snap.devtools_uri.as_deref(), Some("http://127.0.0.1:9100"));
        assert_eq!(snap.dtd_uri.as_deref(), Some("http://127.0.0.1:9200"));
        assert_eq!(snap.build_mode.as_deref(), Some("debug"));
        assert!(snap.supports_restart);
        assert_eq!(snap.progress.as_ref().unwrap().percent, Some(45));
    }

    #[test]
    fn hot_reload_and_service_extension_correlate_responses() {
        let mut state = SessionState::new(350);
        start_running(&mut state);

        let (id, line) = state.request_reload(ReloadKind::HotReload).unwrap();
        assert_eq!(id, 1);
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed[0]["method"], "app.restart");
        assert_eq!(parsed[0]["params"]["appId"], "app-1");
        assert_eq!(parsed[0]["params"]["fullRestart"], false);
        assert_eq!(state.reload_status(), &ReloadStatus::Running { kind: ReloadKind::HotReload });

        let events = state.handle_message(
            response_message(1, serde_json::json!({"code": 0, "message": "Reloaded 1 of 640 libraries."})),
            100,
        );
        assert!(events.contains(&SessionEvent::RequestCompleted {
            id: 1,
            method: "app.restart".into(),
            kind: RequestKind::Reload(ReloadKind::HotReload),
            result: serde_json::json!({"code": 0, "message": "Reloaded 1 of 640 libraries."}),
        }));
        assert_eq!(
            state.reload_status(),
            &ReloadStatus::Succeeded {
                kind: ReloadKind::HotReload,
                message: "Reloaded 1 of 640 libraries.".into(),
            }
        );

        // Non-zero OperationResult code is reported as a failure while keeping
        // the connection alive.
        let (id, _) = state.request_reload(ReloadKind::HotRestart).unwrap();
        assert_eq!(id, 2);
        let events = state.handle_message(
            response_message(2, serde_json::json!({"code": 1, "message": "compile error"})),
            200,
        );
        assert!(events.iter().any(|event| matches!(
            event,
            SessionEvent::RequestFailed { id: 2, kind: RequestKind::Reload(ReloadKind::HotRestart), disconnected: false, error, .. } if error == "compile error"
        )));
        assert_eq!(
            state.reload_status(),
            &ReloadStatus::Failed {
                kind: ReloadKind::HotRestart,
                message: "compile error".into(),
            }
        );

        // Daemon-level error responses are failures too.
        let (id, _) = state.request_reload(ReloadKind::HotReload).unwrap();
        assert_eq!(id, 3);
        let events = state.handle_message(error_message(3, "app 'app-1' not found"), 300);
        assert!(events.iter().any(|event| matches!(
            event,
            SessionEvent::RequestFailed { id: 3, error, disconnected: false, .. } if error == "app 'app-1' not found"
        )));
        assert!(matches!(state.reload_status(), ReloadStatus::Failed { .. }));
        assert_eq!(state.pending_count(), 0);

        // Service extensions round-trip arbitrary JSON results.
        let mut params = Map::new();
        params.insert("objectGroup".into(), Value::from("inspector-1"));
        let (id, line) = state
            .request_service_extension("ext.flutter.inspector.getRootWidgetSummaryTree", params)
            .unwrap();
        assert_eq!(id, 4);
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed[0]["method"], "app.callServiceExtension");
        assert_eq!(parsed[0]["params"]["methodName"], "ext.flutter.inspector.getRootWidgetSummaryTree");
        assert_eq!(parsed[0]["params"]["params"]["objectGroup"], "inspector-1");
        let result = serde_json::json!({"result": "{\"description\":\"MyApp\"}"});
        let events = state.handle_message(response_message(4, result.clone()), 400);
        assert_eq!(
            events,
            vec![SessionEvent::RequestCompleted {
                id: 4,
                method: "app.callServiceExtension".into(),
                kind: RequestKind::ServiceExtension(
                    "ext.flutter.inspector.getRootWidgetSummaryTree".into()
                ),
                result,
            }]
        );
    }

    #[test]
    fn save_debounce_issues_hot_reload_then_restart() {
        let mut state = SessionState::new(300);
        start_running(&mut state);
        let root = Path::new("/work/icarus");
        let file = Path::new("/work/icarus/lib/main.dart");

        // Manual-only ignores saves.
        assert_eq!(
            state.schedule_save(HotReloadOnSave::ManualOnly, file, Some(root), 1_000),
            None
        );
        assert_eq!(state.tick(2_000).unwrap(), None);

        // Burst of saves coalesces into one trailing reload.
        assert_eq!(
            state.schedule_save(HotReloadOnSave::Reload, file, Some(root), 1_000),
            Some(ReloadKind::HotReload)
        );
        assert_eq!(
            state.schedule_save(HotReloadOnSave::Reload, file, Some(root), 1_100),
            Some(ReloadKind::HotReload)
        );
        assert_eq!(state.tick(1_350).unwrap(), None);
        assert!(matches!(
            state.reload_status(),
            ReloadStatus::Pending { due_in_ms: 50, .. }
        ));

        let (id, line) = state.tick(1_400).unwrap().unwrap();
        assert_eq!(id, 1);
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed[0]["params"]["fullRestart"], false);
        assert_eq!(state.reload_status(), &ReloadStatus::Running { kind: ReloadKind::HotReload });

        // A save while in flight queues a follow-up that does not overlap.
        assert_eq!(
            state.schedule_save(HotReloadOnSave::Restart, file, Some(root), 1_450),
            Some(ReloadKind::HotRestart)
        );
        assert_eq!(state.tick(1_500).unwrap(), None);

        state.handle_message(
            response_message(1, serde_json::json!({"code": 0, "message": ""})),
            1_500,
        );
        // Follow-up pending because its deadline (1750) has not passed yet.
        assert!(matches!(
            state.reload_status(),
            ReloadStatus::Pending { kind: ReloadKind::HotRestart, due_in_ms: 250 }
        ));

        let (id, line) = state.tick(1_750).unwrap().unwrap();
        assert_eq!(id, 2);
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed[0]["params"]["fullRestart"], true);

        // Non-relevant saves never schedule.
        assert_eq!(
            state.schedule_save(HotReloadOnSave::Reload, Path::new("/work/icarus/pubspec.yaml"), Some(root), 1_800),
            None
        );
    }

    #[test]
    fn disconnect_fails_pending_requests_and_relaunch_recovers() {
        let mut state = SessionState::new(200);
        start_running(&mut state);
        let (reload_id, _) = state.request_reload(ReloadKind::HotReload).unwrap();
        let (ext_id, _) = state
            .request_service_extension("ext.flutter.debugPaint", Map::new())
            .unwrap();
        assert_eq!(state.pending_count(), 2);

        let events = state.on_process_exit(Some(137), false);
        assert!(events.iter().any(|event| matches!(
            event,
            SessionEvent::PhaseChanged(SessionPhase::Disconnected { reason }) if reason.contains("137")
        )));
        for failed_id in [reload_id, ext_id] {
            assert!(events.iter().any(|event| matches!(
                event,
                SessionEvent::RequestFailed { id, disconnected: true, .. } if *id == failed_id
            )));
        }
        assert!(matches!(
            state.reload_status(),
            ReloadStatus::Disconnected { .. }
        ));

        let snapshot = state.snapshot();
        assert!(snapshot.phase.is_disconnected());
        assert_eq!(snapshot.app_id, None);
        assert_eq!(snapshot.vm_service_ws_uri, None);
        assert_eq!(state.pending_count(), 0);

        // Requests while disconnected fail fast instead of hanging.
        assert!(matches!(
            state.request_reload(ReloadKind::HotReload),
            Err(SessionError::Disconnected(_))
        ));
        assert!(matches!(
            state.request_service_extension("ext.flutter.debugPaint", Map::new()),
            Err(SessionError::Disconnected(_))
        ));
        assert!(state
            .schedule_save(HotReloadOnSave::Reload, Path::new("/work/icarus/lib/a.dart"), Some(Path::new("/work/icarus")), 1_000)
            .is_none());
        assert_eq!(state.tick(99_999).unwrap(), None);

        // Recovery: start a fresh run on the same state machine.
        let events = state.begin_run();
        assert_eq!(events, vec![SessionEvent::PhaseChanged(SessionPhase::Starting)]);
        assert_eq!(state.snapshot().phase, SessionPhase::Starting);
        assert!(state.reload_status() == &ReloadStatus::Idle);

        state.handle_message(
            event_message(
                "app.start",
                serde_json::json!({"appId":"app-2","deviceId":"linux","supportsRestart":true}),
            ),
            0,
        );
        state.handle_message(
            event_message("app.started", serde_json::json!({"appId":"app-2"})),
            0,
        );
        let (recovered_id, line) = state.request_reload(ReloadKind::HotRestart).unwrap();
        // Request ids restart at 1 for the new process.
        assert_eq!(recovered_id, 1);
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed[0]["params"]["appId"], "app-2");
        assert_eq!(parsed[0]["params"]["fullRestart"], true);

        state.handle_message(
            response_message(1, serde_json::json!({"code": 0, "message": "Restarted application."})),
            1_000,
        );
        assert_eq!(
            state.reload_status(),
            &ReloadStatus::Succeeded {
                kind: ReloadKind::HotRestart,
                message: "Restarted application.".into(),
            }
        );
    }

    #[test]
    fn exit_before_start_is_failed_and_recoverable() {
        let mut state = SessionState::new(200);
        let events = state.on_process_exit(Some(1), false);
        assert!(matches!(
            events.first(),
            Some(SessionEvent::PhaseChanged(SessionPhase::Failed { .. }))
        ));
        assert!(matches!(
            state.phase(),
            SessionPhase::Failed { message } if message.contains("before the app started")
        ));
        assert!(matches!(
            state.request_reload(ReloadKind::HotReload),
            Err(SessionError::Disconnected(_))
        ));
        state.begin_run();
        assert_eq!(state.phase(), &SessionPhase::Starting);
    }

    #[test]
    fn unexpected_app_stop_then_process_exit_reports_single_disconnect() {
        let mut state = SessionState::new(200);
        start_running(&mut state);
        let (id, _) = state.request_reload(ReloadKind::HotReload).unwrap();

        let events = state.handle_message(
            event_message("app.stop", serde_json::json!({"appId":"app-1","error":"lost connection"})),
            100,
        );
        assert!(matches!(
            events.first(),
            Some(SessionEvent::PhaseChanged(SessionPhase::Disconnected { reason })) if reason == "lost connection"
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            SessionEvent::RequestFailed { id: failed, disconnected: true, .. } if *failed == id
        )));

        // The subsequent process exit must not emit another disconnect.
        let events = state.on_process_exit(Some(0), true);
        assert!(events.is_empty());
    }

    #[test]
    fn explicit_stop_is_clean_and_ignores_following_exit() {
        let mut state = SessionState::new(200);
        start_running(&mut state);
        let (id, line) = state.request_stop().unwrap();
        assert_eq!(id, 1);
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(parsed[0]["method"], "app.stop");
        assert_eq!(state.phase(), &SessionPhase::Stopping);

        // Further requests are rejected while stopping.
        assert!(matches!(
            state.request_reload(ReloadKind::HotReload),
            Err(SessionError::NotRunning)
        ));

        let events = state.handle_message(response_message(1, Value::Null), 100);
        assert!(events.contains(&SessionEvent::PhaseChanged(SessionPhase::Stopped)));
        assert!(events.contains(&SessionEvent::RequestCompleted {
            id: 1,
            method: "app.stop".into(),
            kind: RequestKind::Stop,
            result: Value::Null,
        }));
        assert_eq!(state.snapshot().phase, SessionPhase::Stopped);
        assert!(state.on_process_exit(Some(0), true).is_empty());
    }

    #[test]
    fn app_stop_event_satisfies_pending_stop_request() {
        let mut state = SessionState::new(200);
        start_running(&mut state);
        let (id, _) = state.request_stop().unwrap();
        let events = state.handle_message(
            event_message("app.stop", serde_json::json!({"appId":"app-1"})),
            100,
        );
        assert!(events.contains(&SessionEvent::RequestCompleted {
            id,
            method: "app.stop".into(),
            kind: RequestKind::Stop,
            result: Value::Null,
        }));
        assert_eq!(state.snapshot().phase, SessionPhase::Stopped);
    }

    #[test]
    fn failed_stop_returns_to_running() {
        let mut state = SessionState::new(200);
        start_running(&mut state);
        let (id, _) = state.request_stop().unwrap();
        let events = state.handle_message(error_message(id, "stop failed"), 100);
        assert!(events.contains(&SessionEvent::PhaseChanged(SessionPhase::Running)));
        assert!(events.iter().any(|event| matches!(
            event,
            SessionEvent::RequestFailed { id: failed, error, .. } if *failed == id && error == "stop failed"
        )));
        assert_eq!(state.snapshot().phase, SessionPhase::Running);
    }

    #[test]
    fn line_decoder_and_state_handle_chunked_machine_output() {
        let mut decoder = LineDecoder::new();
        let mut state = SessionState::new(200);
        start_running(&mut state);
        let mut events = Vec::new();
        for chunk in [
            "[{\"event\":\"app.debugPort\",\"params\":{\"appId\":\"app-1\",\"port\":5555,",
            "\"wsUri\":\"ws://127.0.0.1:5555/ws\"}}]\n[{\"event\":\"app.log\",\"params\":",
            "{\"appId\":\"app-1\",\"log\":\"hello\"}}]\n",
        ] {
            for message in decoder.feed(chunk) {
                events.extend(state.handle_message(message.unwrap(), 10));
            }
        }
        assert!(events.iter().any(|event| matches!(
            event,
            SessionEvent::DebugPort { port: Some(5555), .. }
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            SessionEvent::Daemon(DaemonEvent::AppLog { log, .. }) if log == "hello"
        )));
        assert_eq!(state.snapshot().vm_service_ws_uri.as_deref(), Some("ws://127.0.0.1:5555/ws"));
    }

    #[test]
    fn run_spec_builds_flutter_run_machine_args() {
        let dir = tempfile::tempdir().unwrap();
        let sdk_root = dir.path().join("flutter");
        std::fs::create_dir_all(sdk_root.join("bin")).unwrap();
        std::fs::write(sdk_root.join("bin/flutter"), "#!/bin/sh\n").unwrap();
        let sdk = FlutterSdk::from_path(&sdk_root, crate::sdk::SdkSource::Settings).unwrap();

        let mut spec = FlutterRunSpec::new(sdk, dir.path())
            .device("linux")
            .target("lib/main.dart")
            .mode(RunMode::Profile);
        spec.start_paused = true;
        spec.flavor = Some("staging".into());
        spec.route = Some("/home".into());
        spec.extra_args = vec!["--dart-define=API=https://example.test".into()];

        let args = spec.flutter_args();
        assert_eq!(
            args,
            vec![
                "run",
                "--machine",
                "--device-id",
                "linux",
                "--target",
                "lib/main.dart",
                "--flavor",
                "staging",
                "--profile",
                "--start-paused",
                "--route",
                "/home",
                "--dart-define=API=https://example.test",
            ]
        );
        let command = spec.command_spec();
        assert_eq!(command.program, sdk_root.join("bin/flutter"));
        assert_eq!(command.cwd.as_deref(), Some(dir.path()));
        assert!(command.env.iter().any(|(k, v)| k == "FLUTTER_ROOT" && v.contains("flutter")));
    }

    #[cfg(unix)]
    #[test]
    fn launches_fake_flutter_process_and_completes_reload() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let sdk_root = dir.path().join("flutter");
        std::fs::create_dir_all(sdk_root.join("bin")).unwrap();
        let script = sdk_root.join("bin/flutter");
        std::fs::write(
            &script,
            r#"#!/bin/sh
printf '%s\n' '[{"event":"app.start","params":{"appId":"app-1","deviceId":"linux","directory":"'"$PWD"'","supportsRestart":true,"mode":"debug"}}]'
printf '%s\n' '[{"event":"app.started","params":{"appId":"app-1"}}]'
printf '%s\n' '[{"event":"app.debugPort","params":{"appId":"app-1","port":4321,"wsUri":"ws://127.0.0.1:4321/ws"}}]'
IFS= read -r line
printf '%s\n' '[{"id":1,"result":{"code":0,"message":"Reloaded."}}]'
IFS= read -r line || exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sdk = FlutterSdk::from_path(&sdk_root, crate::sdk::SdkSource::Settings).unwrap();

        let spec = FlutterRunSpec::new(sdk, &project).device("linux");
        let mut session = FlutterSession::launch(&spec, 100).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut finished = false;
        while Instant::now() < deadline && !finished {
            match session.recv_timeout(Duration::from_millis(200)) {
                Some(SessionEvent::PhaseChanged(SessionPhase::Running)) => {
                    let id = session.request_reload(ReloadKind::HotReload).unwrap();
                    assert_eq!(id, 1);
                }
                Some(SessionEvent::ReloadStatus(ReloadStatus::Succeeded { message, .. })) => {
                    assert_eq!(message, "Reloaded.");
                    finished = true;
                }
                Some(_) => {}
                None => break,
            }
        }
        assert!(finished, "reload did not complete; snapshot: {:?}", session.snapshot());
        assert_eq!(session.snapshot().vm_service_ws_uri.as_deref(), Some("ws://127.0.0.1:4321/ws"));
        // The fake process exits once stdin closes/when killed by Drop.
        session.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && session.is_process_alive() {
            if matches!(session.recv_timeout(Duration::from_millis(100)), None) {
                break;
            }
        }
    }
}

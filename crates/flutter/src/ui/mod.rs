//! GPUI integration for native Flutter tooling.
//!
//! The daemon/session and command implementations live in the core modules;
//! this module connects them to a workspace panel, status item and actions.

use std::collections::{HashMap, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement, Render,
    ScrollHandle, SharedString, Task, WeakEntity, Window, actions, prelude::*,
};
use task::{
    HideStrategy, RevealStrategy, RevealTarget, SaveStrategy, Shell, SpawnInTerminal, TaskId,
};
use ui::{
    Button, ButtonCommon, Clickable, Divider, DividerColor, IconButton, IconName, Label, LabelSize,
    Tooltip, prelude::*,
};
use workspace::dock::{DockPosition, PanelEvent};
use workspace::{HideStatusItem, ItemHandle, Panel, StatusItemView, Workspace};

mod icons;

use crate::devices::{Device, parse_devices, select_device};
use crate::devtools::devtools_from_vm_service;
use crate::diagnostics::doctor_command;
use crate::inspector::{
    CreationLocation, InspectorNode, InspectorToggle, extensions, object_group_params,
    parse_widget_tree, selection_by_id_params,
};
use crate::process::CommandSpec;
use crate::project::FlutterProject;
use crate::pub_actions::{PubAction, pub_command};
use crate::reload::{ReloadKind, is_reload_relevant_path};
use crate::sdk::{FlutterSdk, FlutterVersion, query_version, resolve};
use crate::session::{
    FlutterRunSpec, FlutterSession, RequestKind, SessionEvent, SessionPhase, SessionSnapshot,
};
use crate::settings::{FlutterDockPosition, FlutterSettings, HotReloadOnSave};

const MAX_LOG_LINES: usize = 300;
const INSPECTOR_OBJECT_GROUP: &str = "zed-flutter-inspector";

actions!(
    flutter,
    [
        /// Starts or reruns the current Flutter project.
        Run,
        /// Stops the running Flutter application.
        Stop,
        /// Hot reloads the running Flutter application.
        HotReload,
        /// Hot restarts the running Flutter application.
        HotRestart,
        /// Toggles the Flutter Inspector and DevTools panel.
        ToggleInspector,
        /// Opens Flutter DevTools in the system browser.
        OpenDevTools,
        /// Runs `flutter pub get` for the current project.
        PubGet,
        /// Runs `flutter pub upgrade` for the current project.
        PubUpgrade,
        /// Runs `flutter pub outdated` for the current project.
        PubOutdated,
        /// Runs `flutter doctor -v` for the current SDK.
        Doctor,
    ]
);

pub type SourceOpener = Arc<
    dyn Fn(&mut Workspace, PathBuf, u32, u32, &mut Window, &mut Context<Workspace>) + Send + Sync,
>;

pub type DockPositionSetter = Arc<dyn Fn(DockPosition, &mut App) + Send + Sync>;

struct SourceOpenerGlobal(SourceOpener);
impl gpui::Global for SourceOpenerGlobal {}

struct DockPositionSetterGlobal(DockPositionSetter);
impl gpui::Global for DockPositionSetterGlobal {}

pub fn set_source_opener(cx: &mut App, opener: SourceOpener) {
    cx.set_global(SourceOpenerGlobal(opener));
}

pub fn set_dock_position_setter(cx: &mut App, setter: DockPositionSetter) {
    cx.set_global(DockPositionSetterGlobal(setter));
}

#[derive(Clone)]
struct PendingSourceJump {
    row_key: SharedString,
    file_path: PathBuf,
    line: u32,
    column: u32,
    status_label: SharedString,
}

fn to_dock_position(position: FlutterDockPosition) -> DockPosition {
    match position {
        FlutterDockPosition::Left => DockPosition::Left,
        FlutterDockPosition::Right => DockPosition::Right,
        FlutterDockPosition::Bottom => DockPosition::Bottom,
    }
}

fn load_initial_dock_position(root: Option<&Path>) -> DockPosition {
    FlutterSettings::load(root)
        .map(|settings| to_dock_position(settings.dock))
        .unwrap_or(DockPosition::Left)
}

#[derive(Clone)]
struct FlattenedInspectorNode {
    row_key: SharedString,
    node_id: Option<String>,
    depth: usize,
    name: SharedString,
    description: SharedString,
    created_by_local_project: bool,
    creation_location: Option<CreationLocation>,
}

fn flatten_inspector_tree(
    node: &InspectorNode,
    depth: usize,
    path_key: &str,
    out: &mut Vec<FlattenedInspectorNode>,
) {
    let row_key: SharedString = node
        .id
        .as_deref()
        .map(str::to_owned)
        .unwrap_or_else(|| path_key.to_owned())
        .into();
    out.push(FlattenedInspectorNode {
        row_key,
        node_id: node.id.clone(),
        depth,
        name: node.name.clone().into(),
        description: node.description.clone().into(),
        created_by_local_project: node.created_by_local_project,
        creation_location: node.creation_location.clone(),
    });
    for (index, child) in node.children.iter().enumerate() {
        let child_key = format!("{path_key}.{index}");
        flatten_inspector_tree(child, depth + 1, &child_key, out);
    }
}

#[derive(Clone, Default)]
struct UiState {
    root: Option<PathBuf>,
    project: Option<FlutterProject>,
    sdk: Option<FlutterSdk>,
    version: Option<FlutterVersion>,
    devices: Vec<Device>,
    selected_device: Option<String>,
    snapshot: Option<SessionSnapshot>,
    inspector: Option<InspectorNode>,
    selected_inspector_node: Option<SharedString>,
    inspector_status: Option<SharedString>,
    inspector_toggles: HashMap<InspectorToggle, bool>,
    show_debug_toggles: bool,
    pending_source_jump: Option<PendingSourceJump>,
    logs: VecDeque<SharedString>,
    worker: Option<mpsc::Sender<WorkerCommand>>,
    command_busy: bool,
    /// When set, every log line is also appended to this file so a terminal
    /// tab can tail it live (see `FlutterPanel::run`).
    log_mirror_path: Option<PathBuf>,
    /// PID of the hosted `flutter run --machine` process, when running.
    worker_pid: Option<u32>,
    /// A `flutter run` process for this project was started outside the
    /// panel (for example in a terminal tab).
    external_run: bool,
}

type SharedState = Arc<Mutex<UiState>>;

enum WorkerCommand {
    Reload(ReloadKind),
    Stop,
    RefreshInspector,
    SelectNode(String),
    Toggle(InspectorToggle, bool),
    Save(PathBuf, HotReloadOnSave),
}

fn push_log(state: &mut UiState, message: impl Into<SharedString>) {
    let message = crate::logs::strip_ansi(&message.into().to_string());
    let mirror_path = state.log_mirror_path.clone();
    let mut pushed_any = false;
    for line in message.lines() {
        state.logs.push_back(line.to_owned().into());
        pushed_any = true;
        while state.logs.len() > MAX_LOG_LINES {
            state.logs.pop_front();
        }
    }
    if !pushed_any {
        state.logs.push_back(String::new().into());
    }
    if let Some(path) = mirror_path {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{message}");
        }
    }
}

/// File used to mirror hosted `flutter run` output into a terminal tab
/// (`tail -f`), so build progress and errors are visible live.
fn mirror_log_path(project_root: &Path) -> PathBuf {
    let name = project_root
        .file_name()
        .map(|name| {
            name.to_string_lossy()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect::<String>()
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "project".to_string());
    std::env::temp_dir().join(format!("zed-flutter-{name}-{}.log", std::process::id()))
}

fn snapshot_state(shared: &SharedState) -> UiState {
    shared.lock().map(|state| state.clone()).unwrap_or_default()
}

fn workspace_root(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    workspace
        .worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().as_ref().to_path_buf())
}

fn initial_state(workspace: &Workspace, cx: &App) -> UiState {
    let root = workspace_root(workspace, cx);
    let project = root
        .as_deref()
        .and_then(FlutterProject::find_root)
        .or_else(|| {
            root.as_deref()
                .and_then(|path| FlutterProject::detect(path).ok().flatten())
        });
    let settings = FlutterSettings::load(root.as_deref()).unwrap_or_default();
    let sdk = resolve(root.as_deref(), &settings).sdk;
    UiState {
        root,
        project,
        sdk,
        ..UiState::default()
    }
}

fn query_devices(sdk: &FlutterSdk, root: &Path) -> Result<(Vec<Device>, FlutterVersion), String> {
    let version = query_version(sdk)?;
    let mut command = sdk.command();
    command.args(["devices", "--machine"]).current_dir(root);
    let output = command
        .output()
        .map_err(|error| format!("Could not run `flutter devices --machine`: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() && stdout.trim().is_empty() {
        return Err(format!(
            "`flutter devices --machine` exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let devices = parse_devices(&stdout).map_err(|error| error.to_string())?;
    Ok((devices, version))
}

fn start_device_refresh(shared: SharedState, sdk: FlutterSdk, root: PathBuf) {
    thread::Builder::new()
        .name("zed-flutter-devices".into())
        .spawn(move || match query_devices(&sdk, &root) {
            Ok((devices, version)) => {
                if let Ok(mut state) = shared.lock() {
                    let preferred = state.selected_device.as_deref();
                    let selected =
                        select_device(&devices, preferred).map(|device| device.id.clone());
                    state.devices = devices;
                    state.selected_device = selected;
                    state.version = Some(version);
                    push_log(&mut state, "Flutter SDK and connected devices refreshed.");
                }
            }
            Err(error) => {
                if let Ok(mut state) = shared.lock() {
                    push_log(&mut state, error);
                }
            }
        })
        .ok();
}

pub struct FlutterStatusItem {
    workspace: WeakEntity<Workspace>,
    state: SharedState,
}

impl Render for FlutterStatusItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !FlutterSettings::load(None)
            .unwrap_or_default()
            .show_device_status_item
        {
            return div().hidden().into_any_element();
        }
        let state = snapshot_state(&self.state);
        let label = if let Some(device) = state
            .selected_device
            .as_deref()
            .and_then(|id| state.devices.iter().find(|device| device.id == id))
        {
            format!("Flutter · {}", device.name)
        } else if state.sdk.is_some() {
            "Flutter · no device".into()
        } else {
            "Flutter · SDK missing".into()
        };
        div()
            .child(
                Button::new("flutter-status", label)
                    .label_size(LabelSize::Small)
                    .start_icon(ui::Icon::new(IconName::Flutter))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(workspace) = this.workspace.upgrade() {
                            workspace.update(cx, |workspace, cx| {
                                workspace.reveal_panel::<FlutterPanel>(window, cx);
                            });
                        }
                    }))
                    .tooltip(Tooltip::text(
                        "Flutter project, device and session controls",
                    )),
            )
            .into_any_element()
    }
}

impl StatusItemView for FlutterStatusItem {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        // Visibility is controlled by the isolated flutter.show_device_status_item setting.
        None
    }
}

pub struct FlutterPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    dock_position: DockPosition,
    state: SharedState,
    output_scroll: ScrollHandle,
    last_output_log_len: usize,
    _poll_task: Option<Task<()>>,
}

impl FlutterPanel {
    pub fn load(workspace: &Workspace, cx: &mut App) -> Entity<Self> {
        let initial = initial_state(workspace, cx);
        let dock_position = load_initial_dock_position(initial.root.as_deref());
        let state = Arc::new(Mutex::new(initial));
        let workspace_handle = workspace.weak_handle();
        let panel = cx.new(|cx| Self {
            focus_handle: cx.focus_handle(),
            workspace: workspace_handle,
            dock_position,
            state: state.clone(),
            output_scroll: ScrollHandle::new(),
            last_output_log_len: 0,
            _poll_task: None,
        });
        let current = snapshot_state(&state);
        let mut watcher_roots = Vec::new();
        if let Some(root) = current.root.clone() {
            watcher_roots.push(root);
        }
        if let Some(project) = current.project.as_ref()
            && !watcher_roots.contains(&project.root)
        {
            watcher_roots.push(project.root.clone());
        }
        if !watcher_roots.is_empty() {
            start_external_run_watcher(state.clone(), watcher_roots);
        }
        if let (Some(sdk), Some(root)) = (current.sdk, current.root) {
            start_device_refresh(state, sdk, root);
        } else if let Ok(mut state) = state.lock() {
            push_log(
                &mut state,
                "Flutter SDK not found. Set flutter.sdk_path or make flutter available on PATH.",
            );
        }
        panel
    }

    fn send(&mut self, command: WorkerCommand, cx: &mut Context<Self>) {
        let sender = snapshot_state(&self.state).worker;
        match sender {
            Some(sender) => {
                if sender.send(command).is_err() {
                    if let Ok(mut state) = self.state.lock() {
                        state.worker = None;
                        push_log(
                            &mut state,
                            "Flutter process has disconnected; run it again.",
                        );
                    }
                }
            }
            None => {
                if let Ok(mut state) = self.state.lock() {
                    push_log(&mut state, "Start a Flutter app before using this command.");
                }
            }
        }
        cx.notify();
    }

    /// Runs `spec` in a terminal panel tab (replacing any previous tab with
    /// the same label) and reports completion into the panel output.
    fn spawn_terminal_command(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        spec: CommandSpec,
        label: &str,
        task_id: &str,
        on_complete: impl FnOnce(bool, &SharedState) + Send + 'static,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            push_log_locked(
                &self.state,
                format!("{label}: terminal panel is unavailable."),
            );
            on_complete(false, &self.state);
            return;
        };

        let spawn = SpawnInTerminal {
            id: TaskId(task_id.to_string()),
            full_label: label.to_string(),
            label: label.to_string(),
            command: Some(spec.program.to_string_lossy().into_owned()),
            args: spec.args.clone(),
            command_label: spec.display_command(),
            cwd: spec.cwd.clone(),
            env: spec.env.iter().cloned().collect(),
            use_new_terminal: false,
            allow_concurrent_runs: true,
            reveal: RevealStrategy::Always,
            reveal_target: RevealTarget::Dock,
            hide: HideStrategy::Never,
            shell: Shell::System,
            show_summary: true,
            show_command: true,
            show_rerun: true,
            save: SaveStrategy::None,
        };
        let shared = self.state.clone();
        let label = label.to_string();
        let task_status = workspace.update(cx, |workspace, cx| {
            workspace.spawn_in_terminal(spawn, window, cx)
        });
        cx.background_spawn(async move {
            let success = match task_status.await {
                Some(Ok(status)) if status.success() => {
                    push_log_locked(&shared, format!("{label} finished successfully."));
                    true
                }
                Some(Ok(status)) => {
                    push_log_locked(
                        &shared,
                        format!("{label} failed with exit code {:?}.", status.code()),
                    );
                    false
                }
                Some(Err(error)) => {
                    push_log_locked(
                        &shared,
                        format!("{label} failed to run in terminal: {error}"),
                    );
                    false
                }
                None => {
                    push_log_locked(
                        &shared,
                        format!("{label} was cancelled (terminal unavailable?)."),
                    );
                    false
                }
            };
            on_complete(success, &shared);
        })
        .detach();
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = snapshot_state(&self.state);
        if snapshot.worker.is_some() {
            push_log_locked(&self.state, "Flutter app is already starting or running.");
            cx.notify();
            return;
        }
        let (Some(root), Some(sdk)) = (snapshot.root.clone(), snapshot.sdk.clone()) else {
            push_log_locked(
                &self.state,
                "Open a Flutter project and configure a valid Flutter SDK first.",
            );
            cx.notify();
            return;
        };
        if snapshot.devices.is_empty() {
            push_log_locked(
                &self.state,
                "No connected Flutter devices found. Connect one, refresh devices, then run again.",
            );
            cx.notify();
            return;
        }

        let settings = FlutterSettings::load(Some(&root)).unwrap_or_default();
        let selected_device = snapshot
            .selected_device
            .as_deref()
            .and_then(|id| snapshot.devices.iter().find(|device| device.id == id))
            .or_else(|| select_device(&snapshot.devices, None));
        let Some(device) = selected_device.filter(|device| device.is_runnable()) else {
            push_log_locked(&self.state, "No runnable Flutter device is connected.");
            cx.notify();
            return;
        };
        let mut spec = FlutterRunSpec::new(sdk, root.clone()).device(device.id.clone());
        spec.start_paused = settings.start_paused;
        spec.extra_args = settings.run_args.clone();

        // Mirror hosted-session output into a file and open it in a
        // terminal tab (tail -f) so build progress, app logs, and errors
        // are visible live, like VS Code's Flutter debug console. The
        // hidden --machine session still drives reload/inspector.
        let mirror_path = mirror_log_path(&root);
        let _ = std::fs::write(&mirror_path, "");

        let (sender, receiver) = mpsc::channel();
        if let Ok(mut state) = self.state.lock() {
            state.worker = Some(sender);
            state.snapshot = None;
            state.inspector = None;
            state.log_mirror_path = Some(mirror_path.clone());
            state.external_run = false;
            push_log(
                &mut state,
                format!("Starting Flutter on {}…", device.label()),
            );
            push_log(
                &mut state,
                format!("$ {}", spec.command_spec().display_command()),
            );
        }
        let tail_spec = CommandSpec::new("tail")
            .args(["-n", "+1", "-f"])
            .arg(mirror_path.to_string_lossy().into_owned())
            .cwd(root.clone());
        self.spawn_terminal_command(
            window,
            cx,
            tail_spec,
            "Flutter: Run output",
            "flutter-run-output",
            |_, _| {},
        );
        push_log_locked(
            &self.state,
            "Opening terminal output tab (live tail of the Flutter run).",
        );
        cx.notify();
        let shared = self.state.clone();
        thread::Builder::new()
            .name("zed-flutter-run-session".into())
            .spawn(move || {
                run_session(
                    shared,
                    receiver,
                    spec,
                    settings.reload_debounce_ms,
                    settings.auto_open_inspector,
                )
            })
            .map_err(|error| {
                push_log_locked(
                    &self.state,
                    format!("Could not start Flutter worker: {error}"),
                )
            })
            .ok();
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        let state = snapshot_state(&self.state);
        if let (Some(sdk), Some(root)) = (state.sdk, state.root) {
            push_log_locked(&self.state, "Refreshing Flutter devices…");
            start_device_refresh(self.state.clone(), sdk, root);
        } else {
            push_log_locked(
                &self.state,
                "Flutter SDK not found. Check flutter.sdk_path or PATH.",
            );
        }
        cx.notify();
    }

    fn cycle_device(&mut self, cx: &mut Context<Self>) {
        if let Ok(mut state) = self.state.lock() {
            if state.devices.is_empty() {
                push_log(
                    &mut state,
                    "No connected devices. Use Refresh Devices after connecting one.",
                );
            } else {
                let current = state.selected_device.as_ref().and_then(|id| {
                    state
                        .devices
                        .iter()
                        .filter(|device| device.is_runnable())
                        .position(|device| &device.id == id)
                });
                let runnable_devices = state
                    .devices
                    .iter()
                    .filter(|device| device.is_runnable())
                    .cloned()
                    .collect::<Vec<_>>();
                if runnable_devices.is_empty() {
                    push_log(&mut state, "No runnable device is connected.");
                    cx.notify();
                    return;
                }
                let next = current
                    .map(|index| (index + 1) % runnable_devices.len())
                    .unwrap_or(0);
                let selected = runnable_devices[next].clone();
                state.selected_device = Some(selected.id.clone());
                push_log(&mut state, format!("Selected device: {}", selected.label()));
            }
        }
        cx.notify();
    }

    fn hot_reload(&mut self, cx: &mut Context<Self>) {
        self.send(WorkerCommand::Reload(ReloadKind::HotReload), cx);
    }

    fn hot_restart(&mut self, cx: &mut Context<Self>) {
        self.send(WorkerCommand::Reload(ReloadKind::HotRestart), cx);
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.send(WorkerCommand::Stop, cx);
    }

    fn inspect(&mut self, cx: &mut Context<Self>) {
        self.send(WorkerCommand::RefreshInspector, cx);
    }

    fn select_inspector_node(
        &mut self,
        node: FlattenedInspectorNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = snapshot_state(&self.state).root;
        let status_message = if let Some(location) = node.creation_location.as_ref() {
            if let Some(file_path) = location.file_path(root.as_deref()) {
                if let Some(workspace) = self.workspace.upgrade() {
                    if let Some(opener) = cx
                        .try_global::<SourceOpenerGlobal>()
                        .map(|global| global.0.clone())
                    {
                        let line = location.line;
                        let column = location.column;
                        workspace.update(cx, |workspace, cx| {
                            opener(workspace, file_path, line, column, window, cx);
                        });
                        Some(SharedString::from(location.location_label()))
                    } else {
                        Some(SharedString::from(format!(
                            "Source jump unavailable for {}",
                            location.location_label()
                        )))
                    }
                } else {
                    None
                }
            } else {
                Some(SharedString::from(format!(
                    "Unresolved source path for {}",
                    node.name
                )))
            }
        } else {
            Some(SharedString::from(format!(
                "No source location for {}",
                node.name
            )))
        };

        if let Ok(mut state) = self.state.lock() {
            state.selected_inspector_node = Some(node.row_key.clone());
            state.inspector_status = status_message;
        }
        if let Some(node_id) = node.node_id {
            if snapshot_state(&self.state).worker.is_some() {
                self.send(WorkerCommand::SelectNode(node_id), cx);
            }
        }
        cx.notify();
    }

    fn toggle_debug_toggles_section(&mut self, cx: &mut Context<Self>) {
        if let Ok(mut state) = self.state.lock() {
            state.show_debug_toggles = !state.show_debug_toggles;
        }
        cx.notify();
    }

    fn apply_pending_source_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let jump = if let Ok(mut state) = self.state.lock() {
            state.pending_source_jump.take()
        } else {
            None
        };
        let Some(jump) = jump else {
            return;
        };
        if let Ok(mut state) = self.state.lock() {
            state.selected_inspector_node = Some(jump.row_key);
            state.inspector_status = Some(jump.status_label);
        }
        if let Some(workspace) = self.workspace.upgrade() {
            if let Some(opener) = cx
                .try_global::<SourceOpenerGlobal>()
                .map(|global| global.0.clone())
            {
                workspace.update(cx, |workspace, cx| {
                    opener(
                        workspace,
                        jump.file_path,
                        jump.line,
                        jump.column,
                        window,
                        cx,
                    );
                });
            }
        }
        cx.notify();
    }

    fn toggle_inspector_extension(&mut self, toggle: InspectorToggle, cx: &mut Context<Self>) {
        let enabled = snapshot_state(&self.state)
            .inspector_toggles
            .get(&toggle)
            .copied()
            .unwrap_or(false);
        self.send(WorkerCommand::Toggle(toggle, !enabled), cx);
    }

    fn open_devtools(&mut self, cx: &mut Context<Self>) {
        let state = snapshot_state(&self.state);
        let url = state
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.devtools_uri.clone())
            .or_else(|| {
                state
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.vm_service_ws_uri.as_deref())
                    .and_then(devtools_from_vm_service)
            });
        match url {
            Some(url) => cx.open_url(&url),
            None => push_log_locked(
                &self.state,
                "DevTools is not available yet. Wait for the app to start.",
            ),
        }
        cx.notify();
    }

    fn run_pub(&mut self, action: PubAction, window: &mut Window, cx: &mut Context<Self>) {
        let state = snapshot_state(&self.state);
        let (Some(root), Some(sdk)) = (state.root, state.sdk) else {
            push_log_locked(&self.state, "Flutter SDK or project root is unavailable.");
            cx.notify();
            return;
        };
        if let Ok(mut state) = self.state.lock() {
            if state.command_busy {
                push_log(&mut state, "Another Flutter command is still running.");
                cx.notify();
                return;
            }
            state.command_busy = true;
            push_log(
                &mut state,
                format!("Running flutter pub {} in terminal…", action.subcommand()),
            );
        }
        let spec = pub_command(&sdk, action, &root, &[]);
        let label = format!("Flutter pub {}", action.subcommand());
        let task_id = format!("flutter-pub-{}", action.subcommand());
        let project_root = root.clone();
        self.spawn_terminal_command(
            window,
            cx,
            spec,
            &label,
            &task_id,
            move |success, shared| {
                if let Ok(mut state) = shared.lock() {
                    if success && action == PubAction::Get {
                        state.project = FlutterProject::detect(&project_root).ok().flatten();
                    }
                    state.command_busy = false;
                }
            },
        );
        cx.notify();
    }

    fn doctor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = snapshot_state(&self.state);
        let (Some(root), Some(sdk)) = (state.root, state.sdk) else {
            push_log_locked(&self.state, "Flutter SDK or project root is unavailable.");
            cx.notify();
            return;
        };
        if let Ok(mut state) = self.state.lock() {
            if state.command_busy {
                push_log(&mut state, "Another Flutter command is still running.");
                cx.notify();
                return;
            }
            state.command_busy = true;
            push_log(&mut state, "Running flutter doctor -v in terminal…");
        }
        let spec = doctor_command(&sdk, Some(&root));
        self.spawn_terminal_command(
            window,
            cx,
            spec,
            "Flutter Doctor",
            "flutter-doctor",
            |_, shared| {
                if let Ok(mut state) = shared.lock() {
                    state.command_busy = false;
                }
            },
        );
        cx.notify();
    }

    /// Called by the workspace buffer-save watcher registered in `zed.rs`.
    /// Buffer `Saved` events cover both manual saves and autosave.
    fn saved_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let root = snapshot_state(&self.state).root;
        let settings = root
            .as_deref()
            .and_then(|root| FlutterSettings::load(Some(root)).ok())
            .or_else(|| FlutterSettings::load(None).ok())
            .unwrap_or_default();
        let resolved_path = match (&root, path.is_relative()) {
            (Some(root), true) => root.join(&path),
            _ => path,
        };
        if !is_reload_relevant_path(&resolved_path, root.as_deref()) {
            return;
        }
        if snapshot_state(&self.state).worker.is_none() {
            return;
        }
        let policy = settings.hot_reload_on_save;
        self.send(WorkerCommand::Save(resolved_path, policy), cx);
    }

    fn install_poll_task(
        &mut self,
        window: &Window,
        status: WeakEntity<FlutterStatusItem>,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.weak_entity();
        self._poll_task = Some(cx.spawn_in(window, async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if panel
                    .update_in(cx, |panel, window, cx| {
                        panel.apply_pending_source_jump(window, cx);
                        // Keep the latest output visible instead of leaving
                        // the scroll position at the first log lines.
                        let log_len = panel
                            .state
                            .lock()
                            .map(|state| state.logs.len())
                            .unwrap_or(0);
                        if log_len != panel.last_output_log_len {
                            panel.last_output_log_len = log_len;
                            if log_len > 0 {
                                // Child 0 is the "Flutter Output" header.
                                panel.output_scroll.scroll_to_item(log_len);
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                if status.update_in(cx, |_, _, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }
}

fn push_log_locked(shared: &SharedState, message: impl Into<SharedString>) {
    if let Ok(mut state) = shared.lock() {
        push_log(&mut state, message);
    }
}

/// Detects a `flutter run` for this project started outside the panel
/// (for example in a terminal tab) and reflects it in the panel status.
/// Reload/inspector still require a panel-started run, because only the
/// hosted session owns the daemon protocol connection.
#[cfg(target_os = "linux")]
fn start_external_run_watcher(shared: SharedState, roots: Vec<PathBuf>) {
    let weak = Arc::downgrade(&shared);
    thread::Builder::new()
        .name("zed-flutter-external-run".into())
        .spawn(move || {
            let mut detected = false;
            loop {
                thread::sleep(Duration::from_secs(2));
                let Some(shared) = weak.upgrade() else {
                    break;
                };
                let (worker_pid, has_worker) = shared
                    .lock()
                    .map(|state| (state.worker_pid, state.worker.is_some()))
                    .unwrap_or((None, false));
                if has_worker {
                    detected = false;
                    continue;
                }
                let now_external = roots
                    .iter()
                    .any(|root| external_flutter_run_pid(root, worker_pid).is_some());
                if now_external == detected {
                    continue;
                }
                detected = now_external;
                if let Ok(mut state) = shared.lock()
                    && state.worker.is_none()
                {
                    state.external_run = detected;
                    if detected {
                        push_log(
                            &mut state,
                            "Detected a flutter run started outside the panel; \
                             its output is in that terminal (reload/inspector \
                             need a panel-started run).",
                        );
                    } else {
                        push_log(&mut state, "External flutter run stopped.");
                    }
                }
            }
        })
        .ok();
}

#[cfg(not(target_os = "linux"))]
fn start_external_run_watcher(_shared: SharedState, _roots: Vec<PathBuf>) {}

#[cfg(target_os = "linux")]
fn external_flutter_run_pid(project_root: &Path, exclude_pid: Option<u32>) -> Option<u32> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if Some(pid) == exclude_pid || pid == std::process::id() {
            continue;
        }
        let base = entry.path();
        let Ok(cmdline) = std::fs::read(base.join("cmdline")) else {
            continue;
        };
        if cmdline.is_empty() {
            continue;
        }
        let args: Vec<String> = cmdline
            .split(|byte| *byte == 0)
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        let Some(program) = args.first() else {
            continue;
        };
        let program_name = Path::new(program)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The flutter shell wrapper execs Dart running flutter_tools, so
        // match both shapes.
        let is_flutter_tool = program_name == "flutter"
            || (program_name.starts_with("dart")
                && args.iter().any(|arg| arg.contains("flutter_tools")));
        if !is_flutter_tool || !args.iter().any(|arg| arg == "run") {
            continue;
        }
        if let Ok(cwd) = std::fs::read_link(base.join("cwd"))
            && cwd == project_root
        {
            return Some(pid);
        }
    }
    None
}

fn run_session(
    shared: SharedState,
    commands: mpsc::Receiver<WorkerCommand>,
    spec: FlutterRunSpec,
    debounce_ms: u64,
    auto_open_inspector: bool,
) {
    let mut session = match FlutterSession::launch(&spec, debounce_ms) {
        Ok(session) => session,
        Err(error) => {
            if let Ok(mut state) = shared.lock() {
                push_log(&mut state, format!("Could not start Flutter: {error}"));
                state.worker = None;
            }
            return;
        }
    };
    if let Ok(mut state) = shared.lock() {
        state.snapshot = Some(session.snapshot());
        state.worker_pid = session.pid();
        push_log(
            &mut state,
            "Flutter run process started; waiting for app startup…",
        );
    }

    let mut stopping = false;
    let mut select_widget_mode = false;
    let mut selection_poll_in_flight = false;
    let mut last_selection_poll = Instant::now();
    let mut last_auto_jump_key: Option<String> = None;
    while session.is_process_alive() {
        while let Ok(command) = commands.try_recv() {
            match command {
                WorkerCommand::Reload(kind) => match session.request_reload(kind) {
                    Ok(_) => push_log_locked(&shared, format!("{} requested.", kind.label())),
                    Err(error) => {
                        push_log_locked(&shared, format!("{} failed: {error}", kind.label()))
                    }
                },
                WorkerCommand::Stop => {
                    stopping = true;
                    select_widget_mode = false;
                    if let Err(error) = session.request_stop() {
                        session.kill();
                        push_log_locked(
                            &shared,
                            format!("Stop request failed; terminated process: {error}"),
                        );
                    } else {
                        push_log_locked(&shared, "Stopping Flutter app…");
                    }
                }
                WorkerCommand::RefreshInspector => {
                    let params = object_group_params(INSPECTOR_OBJECT_GROUP, None);
                    if let Err(error) = session.request_service_extension(
                        extensions::INSPECTOR_GET_ROOT_WIDGET_SUMMARY_TREE,
                        params,
                    ) {
                        push_log_locked(&shared, format!("Inspector request failed: {error}"));
                    }
                }
                WorkerCommand::SelectNode(node_id) => {
                    let params = selection_by_id_params(INSPECTOR_OBJECT_GROUP, &node_id);
                    if let Err(error) = session.request_service_extension(
                        extensions::INSPECTOR_SET_SELECTION_BY_ID,
                        params,
                    ) {
                        push_log_locked(&shared, format!("Widget selection sync failed: {error}"));
                    }
                }
                WorkerCommand::Toggle(toggle, enabled) => {
                    if let Err(error) = session
                        .request_service_extension(toggle.extension_name(), toggle.params(enabled))
                    {
                        push_log_locked(
                            &shared,
                            format!("{} toggle failed: {error}", toggle.label()),
                        );
                    } else {
                        if toggle == InspectorToggle::SelectWidgetMode {
                            select_widget_mode = enabled;
                            selection_poll_in_flight = false;
                            if enabled {
                                last_selection_poll = Instant::now() - Duration::from_secs(1);
                            } else {
                                last_auto_jump_key = None;
                            }
                        }
                        if let Ok(mut state) = shared.lock() {
                            state.inspector_toggles.insert(toggle, enabled);
                            push_log(
                                &mut state,
                                format!(
                                    "{} {}",
                                    toggle.label(),
                                    if enabled { "enabled" } else { "disabled" }
                                ),
                            );
                        }
                    }
                }
                WorkerCommand::Save(path, policy) => {
                    if session
                        .schedule_save(policy, &path, Some(&spec.project_root))
                        .is_some()
                    {
                        push_log_locked(&shared, format!("Save queued for {}", path.display()));
                    }
                }
            }
        }

        if select_widget_mode
            && !stopping
            && session.snapshot().is_running()
            && !selection_poll_in_flight
            && last_selection_poll.elapsed() >= Duration::from_millis(400)
        {
            let params = object_group_params(INSPECTOR_OBJECT_GROUP, None);
            if session
                .request_service_extension(
                    extensions::INSPECTOR_GET_SELECTED_SUMMARY_WIDGET,
                    params,
                )
                .is_ok()
            {
                selection_poll_in_flight = true;
            }
            last_selection_poll = Instant::now();
        }

        if let Err(error) = session.tick() {
            push_log_locked(&shared, format!("Flutter session timer failed: {error}"));
        }
        let events = session.drain_events();
        for event in events {
            match &event {
                SessionEvent::AppStarted { .. } => {
                    push_log_locked(&shared, "Flutter app started.");
                    if auto_open_inspector {
                        let params = object_group_params(INSPECTOR_OBJECT_GROUP, None);
                        if let Err(error) = session.request_service_extension(
                            extensions::INSPECTOR_GET_ROOT_WIDGET_SUMMARY_TREE,
                            params,
                        ) {
                            push_log_locked(&shared, format!("Could not open Inspector: {error}"));
                        }
                    }
                }
                SessionEvent::Progress(progress) => {
                    push_log_locked(&shared, progress.message.clone());
                }
                SessionEvent::DevToolsUri(uri) => {
                    push_log_locked(&shared, format!("DevTools available: {uri}"));
                }
                SessionEvent::Stderr(line) => push_log_locked(&shared, line.clone()),
                SessionEvent::ProtocolError(error) => {
                    push_log_locked(&shared, format!("Flutter protocol: {error}"))
                }
                SessionEvent::RequestFailed {
                    kind,
                    method,
                    error,
                    ..
                } => {
                    if matches!(
                        kind,
                        RequestKind::ServiceExtension(name)
                            if name == extensions::INSPECTOR_GET_SELECTED_SUMMARY_WIDGET
                                || name == extensions::INSPECTOR_GET_SELECTED_WIDGET
                    ) {
                        selection_poll_in_flight = false;
                    } else {
                        push_log_locked(&shared, format!("{method} failed: {error}"));
                    }
                }
                SessionEvent::RequestCompleted {
                    kind: RequestKind::ServiceExtension(method),
                    result,
                    ..
                } if method == extensions::INSPECTOR_GET_SELECTED_SUMMARY_WIDGET
                    || method == extensions::INSPECTOR_GET_SELECTED_WIDGET =>
                {
                    selection_poll_in_flight = false;
                    if let Ok(node) = parse_widget_tree(result) {
                        let jump_key = match (&node.id, &node.creation_location) {
                            (Some(id), Some(loc)) => {
                                format!("{id}:{}:{}:{}", loc.file, loc.line, loc.column)
                            }
                            (None, Some(loc)) => {
                                format!("{}:{}:{}", loc.file, loc.line, loc.column)
                            }
                            (Some(id), None) => id.clone(),
                            (None, None) => node.name.clone(),
                        };
                        if last_auto_jump_key.as_deref() != Some(jump_key.as_str()) {
                            last_auto_jump_key = Some(jump_key.clone());
                            let row_key: SharedString =
                                node.id.clone().unwrap_or_else(|| jump_key.clone()).into();
                            if let Some(location) = node.creation_location.as_ref() {
                                if let Some(file_path) =
                                    location.file_path(Some(&spec.project_root))
                                {
                                    let status_label: SharedString =
                                        location.location_label().into();
                                    if let Ok(mut state) = shared.lock() {
                                        state.pending_source_jump = Some(PendingSourceJump {
                                            row_key,
                                            file_path,
                                            line: location.line,
                                            column: location.column,
                                            status_label,
                                        });
                                    }
                                }
                            } else if let Ok(mut state) = shared.lock() {
                                state.selected_inspector_node = Some(row_key);
                                state.inspector_status =
                                    Some(format!("No source location for {}", node.name).into());
                            }
                        }
                    }
                }
                SessionEvent::RequestCompleted {
                    kind: RequestKind::ServiceExtension(method),
                    result,
                    ..
                } if method == extensions::INSPECTOR_GET_ROOT_WIDGET_SUMMARY_TREE => {
                    match parse_widget_tree(result) {
                        Ok(tree) => {
                            if let Ok(mut state) = shared.lock() {
                                state.inspector = Some(tree);
                                push_log(&mut state, "Widget tree refreshed.");
                            }
                        }
                        Err(error) => push_log_locked(
                            &shared,
                            format!("Could not parse widget tree: {error}"),
                        ),
                    }
                }
                SessionEvent::RequestCompleted {
                    kind: RequestKind::Reload(kind),
                    result,
                    ..
                } => {
                    push_log_locked(&shared, format!("{} completed: {}", kind.label(), result));
                }
                SessionEvent::Exited { code, success } => {
                    push_log_locked(
                        &shared,
                        format!("Flutter process exited (code {code:?}, success={success})."),
                    );
                }
                SessionEvent::DebugPort { port, ws_uri, .. } => {
                    push_log_locked(&shared, format!("VM service on port {port:?}: {ws_uri}"));
                }
                SessionEvent::PhaseChanged(
                    phase @ (SessionPhase::Failed { .. } | SessionPhase::Disconnected { .. }),
                ) => {
                    push_log_locked(&shared, format!("Flutter session {}", phase.label()));
                }
                SessionEvent::Daemon(event) => {
                    if let Some(entry) = session.log_entry(event) {
                        push_log_locked(&shared, entry.message);
                    }
                }
                _ => {}
            }
        }
        if let Ok(mut state) = shared.lock() {
            state.snapshot = Some(session.snapshot());
        }
        if stopping
            && matches!(
                session.snapshot().phase,
                SessionPhase::Stopped | SessionPhase::Disconnected { .. }
            )
        {
            break;
        }
        thread::sleep(Duration::from_millis(35));
    }
    if let Ok(mut state) = shared.lock() {
        state.snapshot = Some(session.snapshot());
        state.worker = None;
        state.worker_pid = None;
        state.log_mirror_path = None;
    }
}

impl EventEmitter<PanelEvent> for FlutterPanel {}
impl Focusable for FlutterPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for FlutterPanel {
    fn persistent_name() -> &'static str {
        "FlutterPanel"
    }
    fn panel_key() -> &'static str {
        "flutter"
    }
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.dock_position
    }
    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }
    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        if self.dock_position == position {
            return;
        }
        self.dock_position = position;
        if let Some(setter) = cx
            .try_global::<DockPositionSetterGlobal>()
            .map(|global| global.0.clone())
        {
            setter(position, cx);
        }
        cx.notify();
    }
    fn default_size(&self, _: &Window, _: &App) -> gpui::Pixels {
        match self.dock_position {
            DockPosition::Left | DockPosition::Right => gpui::px(380.0),
            DockPosition::Bottom => gpui::px(280.0),
        }
    }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Flutter)
    }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Flutter Inspector")
    }
    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(ToggleInspector)
    }
    fn activation_priority(&self) -> u32 {
        8
    }
}

impl Render for FlutterPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = snapshot_state(&self.state);
        let running = state.worker.is_some();
        let device_label = state
            .selected_device
            .as_deref()
            .and_then(|id| state.devices.iter().find(|device| device.id == id))
            .map(Device::label)
            .unwrap_or_else(|| "No connected device".into());
        let sdk_label = state
            .version
            .as_ref()
            .map(FlutterVersion::summary)
            .unwrap_or_else(|| {
                state
                    .sdk
                    .as_ref()
                    .map(|sdk| format!("Flutter SDK · {}", sdk.root.display()))
                    .unwrap_or_else(|| "Flutter SDK not found".into())
            });
        let phase = state
            .snapshot
            .as_ref()
            .map(|snapshot| match &snapshot.phase {
                SessionPhase::Starting => "Starting".to_owned(),
                SessionPhase::Running => "Running".to_owned(),
                SessionPhase::Stopping => "Stopping".to_owned(),
                SessionPhase::Stopped => "Stopped".to_owned(),
                SessionPhase::Disconnected { reason } => format!("Disconnected: {reason}"),
                SessionPhase::Failed { message } => format!("Failed: {message}"),
            })
            .unwrap_or_else(|| {
                if running {
                    "Starting".into()
                } else if state.external_run {
                    "Running (started outside panel)".into()
                } else {
                    "Not running".into()
                }
            });
        let mut inspector_rows = Vec::new();
        if let Some(tree) = state.inspector.as_ref() {
            flatten_inspector_tree(tree, 0, "0", &mut inspector_rows);
        }
        let selected_row_key = state.selected_inspector_node.clone();
        let inspector_status = state.inspector_status.clone();
        let hover_bg = cx.theme().colors().element_hover;
        let selected_bg = cx.theme().colors().element_selected;
        let muted_text = cx.theme().colors().text_muted;
        let can_open_devtools = state.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.devtools_uri.is_some()
                || snapshot
                    .vm_service_ws_uri
                    .as_deref()
                    .and_then(devtools_from_vm_service)
                    .is_some()
        });
        let reload_status = state
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.reload_status.short_label())
            .unwrap_or("Idle");
        let toggles = [
            InspectorToggle::DebugPaint,
            InspectorToggle::DebugPaintBaselines,
            InspectorToggle::RepaintRainbow,
            InspectorToggle::PerformanceOverlay,
            InspectorToggle::InvertOversizedImages,
            InspectorToggle::SlowAnimations,
        ];

        let select_widget_enabled = state
            .inspector_toggles
            .get(&InspectorToggle::SelectWidgetMode)
            .copied()
            .unwrap_or(false);
        let is_running = state
            .snapshot
            .as_ref()
            .is_some_and(SessionSnapshot::is_running);
        let is_bottom_dock = self.dock_position == DockPosition::Bottom;
        let inspector_section = v_flex()
            .id("flutter-widget-tree")
            .min_w_0()
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .p_2()
            .gap_0p5()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .pb_1()
                    .child(
                        Label::new("Widget Inspector")
                            .size(LabelSize::Small)
                            .flex_shrink_0(),
                    )
                    .when_some(inspector_status, |this, status| {
                        this.child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .truncate()
                                .text_xs()
                                .text_color(muted_text)
                                .child(status),
                        )
                    }),
            )
            .when(inspector_rows.is_empty(), |this| {
                this.child(
                    Label::new("No widget tree yet. Start the app, then refresh the Inspector.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
            .children(inspector_rows.into_iter().enumerate().map(|(index, node)| {
                let is_selected = selected_row_key.as_ref() == Some(&node.row_key);
                let indent = px((node.depth.min(12) as f32) * 12.0);
                let location_label = node
                    .creation_location
                    .as_ref()
                    .map(CreationLocation::location_label);
                let tooltip_text: SharedString = match &location_label {
                    Some(loc) => format!("Jump to {loc}").into(),
                    None => "No source location available for this widget".into(),
                };
                let label_color = if is_selected || node.created_by_local_project {
                    Color::Default
                } else {
                    Color::Muted
                };
                let display_desc = (node.description != node.name && !node.description.is_empty())
                    .then(|| node.description.clone());
                let click_node = node.clone();
                h_flex()
                    .id(("flutter-inspector-row", index))
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .min_h(px(22.0))
                    .overflow_hidden()
                    .items_center()
                    .pl(indent + px(4.0))
                    .pr_2()
                    .py_0p5()
                    .gap_2()
                    .justify_between()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(is_selected, |this| this.bg(selected_bg))
                    .hover(move |style| style.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_inspector_node(click_node.clone(), window, cx);
                    }))
                    .tooltip(Tooltip::text(tooltip_text))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .items_center()
                            .gap_1()
                            .child(
                                div().min_w_0().overflow_hidden().child(
                                    Label::new(node.name)
                                        .size(LabelSize::Small)
                                        .color(label_color)
                                        .truncate(),
                                ),
                            )
                            .when_some(display_desc, |this, desc| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted_text)
                                        .child(format!("— {desc}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .min_w_0()
                            .max_w(px(140.0))
                            .truncate()
                            .text_xs()
                            .text_color(muted_text)
                            .when_some(location_label, |this, loc| this.child(loc)),
                    )
            }));
        let output_section = v_flex()
            .id("flutter-output")
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&self.output_scroll)
            .p_2()
            .gap_1()
            .when(is_bottom_dock, |this| {
                this.flex_1()
                    .h_full()
                    .border_l_1()
                    .border_color(cx.theme().colors().border)
            })
            .when(!is_bottom_dock, |this| this.h(px(150.)).min_h(px(90.)))
            .child(Label::new("Flutter Output").size(LabelSize::Small))
            .children(state.logs.iter().cloned().map(|line| {
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(muted_text)
                    .child(line)
            }));
        let body_section = if is_bottom_dock {
            h_flex()
                .min_w_0()
                .min_h_0()
                .flex_1()
                .overflow_hidden()
                .child(inspector_section)
                .child(output_section)
                .into_any_element()
        } else {
            v_flex()
                .min_w_0()
                .min_h_0()
                .flex_1()
                .overflow_hidden()
                .child(inspector_section)
                .child(Divider::horizontal().color(DividerColor::Border))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .p_2()
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            Button::new("flutter-pub-get", "Pub Get")
                                .label_size(LabelSize::Small)
                                .disabled(state.command_busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_pub(PubAction::Get, window, cx)
                                })),
                        )
                        .child(
                            Button::new("flutter-pub-upgrade", "Upgrade")
                                .label_size(LabelSize::Small)
                                .disabled(state.command_busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_pub(PubAction::Upgrade, window, cx)
                                })),
                        )
                        .child(
                            Button::new("flutter-pub-outdated", "Outdated")
                                .label_size(LabelSize::Small)
                                .disabled(state.command_busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.run_pub(PubAction::Outdated, window, cx)
                                })),
                        )
                        .child(
                            Button::new("flutter-doctor", "Doctor")
                                .label_size(LabelSize::Small)
                                .disabled(state.command_busy)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.doctor(window, cx)),
                                ),
                        ),
                )
                .child(Divider::horizontal().color(DividerColor::Border))
                .child(output_section)
                .into_any_element()
        };

        v_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .key_context("FlutterPanel")
            .track_focus(&self.focus_handle)
            .child(
                h_flex()
                    .flex_wrap()
                    .min_w_0()
                    .overflow_hidden()
                    .gap_1()
                    .p_2()
                    .child(
                        Button::new("flutter-run", "Run")
                            .start_icon(ui::Icon::new(IconName::PlayFilled))
                            .disabled(running)
                            .on_click(cx.listener(|this, _, window, cx| this.run(window, cx))),
                    )
                    .child(
                        Button::new("flutter-hot-reload", "Reload")
                            .start_icon(ui::Icon::new(IconName::Rerun))
                            .disabled(!running)
                            .on_click(cx.listener(|this, _, _, cx| this.hot_reload(cx))),
                    )
                    .child(
                        Button::new("flutter-hot-restart", "Restart")
                            .start_icon(ui::Icon::new(IconName::HistoryRerun))
                            .disabled(!running)
                            .on_click(cx.listener(|this, _, _, cx| this.hot_restart(cx))),
                    )
                    .child(
                        IconButton::new("flutter-stop", IconName::Stop)
                            .aria_label("Stop Flutter app")
                            .disabled(!running)
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                            .tooltip(Tooltip::text("Stop Flutter app")),
                    ),
            )
            .child(Divider::horizontal().color(DividerColor::Border))
            .child(
                v_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .gap_1()
                    .p_2()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(muted_text)
                            .child(sdk_label),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_1()
                            .child(
                                Button::new("flutter-device", format!("Device: {device_label}"))
                                    .label_size(LabelSize::Small)
                                    .disabled(state.devices.is_empty() || running)
                                    .on_click(cx.listener(|this, _, _, cx| this.cycle_device(cx)))
                                    .tooltip(Tooltip::text(
                                        "Click to select the next connected Flutter device",
                                    )),
                            )
                            .child(
                                Button::new("flutter-refresh-devices", "Refresh")
                                    .label_size(LabelSize::Small)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.refresh_devices(cx)),
                                    )
                                    .tooltip(Tooltip::text("Refresh connected Flutter devices")),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(muted_text)
                            .child(format!("Status: {phase} · Reload: {reload_status}")),
                    )
                    .when_some(state.root.as_ref(), |this, root| {
                        this.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_xs()
                                .text_color(muted_text)
                                .child(format!("Project: {}", root.display())),
                        )
                    }),
            )
            .child(Divider::horizontal().color(DividerColor::Border))
            .child(
                h_flex()
                    .flex_wrap()
                    .min_w_0()
                    .overflow_hidden()
                    .gap_1()
                    .p_2()
                    .child(
                        Button::new("flutter-inspect", "Refresh Tree")
                            .label_size(LabelSize::Small)
                            .disabled(!is_running)
                            .on_click(cx.listener(|this, _, _, cx| this.inspect(cx)))
                            .tooltip(Tooltip::text("Refresh widget summary tree")),
                    )
                    .child(
                        Button::new(
                            "flutter-select-widget-mode",
                            if select_widget_enabled {
                                "Select Widget: On"
                            } else {
                                "Select Widget"
                            },
                        )
                        .label_size(LabelSize::Small)
                        .start_icon(ui::Icon::new(IconName::WidgetInspector))
                        .disabled(!is_running)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_inspector_extension(InspectorToggle::SelectWidgetMode, cx)
                        }))
                        .tooltip(Tooltip::text(
                            "Tap a widget in the running app to highlight and jump to its source",
                        )),
                    )
                    .child(
                        Button::new("flutter-devtools", "DevTools")
                            .label_size(LabelSize::Small)
                            .disabled(!can_open_devtools)
                            .on_click(cx.listener(|this, _, _, cx| this.open_devtools(cx)))
                            .tooltip(Tooltip::text("Open Flutter DevTools in browser")),
                    )
                    .child(
                        Button::new(
                            "flutter-toggle-debug-drawer",
                            if state.show_debug_toggles {
                                "Toggles ▾"
                            } else {
                                "Toggles ▸"
                            },
                        )
                        .label_size(LabelSize::Small)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.toggle_debug_toggles_section(cx)),
                        )
                        .tooltip(Tooltip::text("Show or hide Flutter debug overlay toggles")),
                    ),
            )
            .when(state.show_debug_toggles, |this| {
                this.child(
                    h_flex()
                        .flex_wrap()
                        .min_w_0()
                        .overflow_hidden()
                        .gap_1()
                        .px_2()
                        .pb_2()
                        .children(toggles.into_iter().map(|toggle| {
                            let enabled = state
                                .inspector_toggles
                                .get(&toggle)
                                .copied()
                                .unwrap_or(false);
                            Button::new(
                                format!("flutter-toggle-{:?}", toggle),
                                format!(
                                    "{}: {}",
                                    toggle.label(),
                                    if enabled { "On" } else { "Off" }
                                ),
                            )
                            .label_size(LabelSize::Small)
                            .disabled(!is_running)
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.toggle_inspector_extension(toggle, cx),
                            ))
                        })),
                )
            })
            .child(Divider::horizontal().color(DividerColor::Border))
            .child(body_section)
    }
}

pub fn notify_file_saved(workspace: &Workspace, path: PathBuf, cx: &mut App) {
    if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
        panel.update(cx, |panel, cx| panel.saved_file(path, cx));
    }
}

pub fn init(cx: &mut App) {
    icons::init(cx);

    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace
            .register_action(|workspace, _: &Run, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    let _ = panel
                        .downgrade()
                        .update_in(cx, |panel, window, cx| panel.run(window, cx));
                }
            })
            .register_action(|workspace, _: &ToggleInspector, window, cx| {
                workspace.toggle_panel_focus::<FlutterPanel>(window, cx);
            })
            .register_action(|workspace, _: &HotReload, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    panel.update(cx, |panel, cx| panel.hot_reload(cx));
                }
            })
            .register_action(|workspace, _: &HotRestart, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    panel.update(cx, |panel, cx| panel.hot_restart(cx));
                }
            })
            .register_action(|workspace, _: &Stop, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    panel.update(cx, |panel, cx| panel.stop(cx));
                }
            })
            .register_action(|workspace, _: &OpenDevTools, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    panel.update(cx, |panel, cx| panel.open_devtools(cx));
                }
            })
            .register_action(|workspace, _: &PubGet, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    let _ = panel.downgrade().update_in(cx, |panel, window, cx| {
                        panel.run_pub(PubAction::Get, window, cx)
                    });
                }
            })
            .register_action(|workspace, _: &PubUpgrade, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    let _ = panel.downgrade().update_in(cx, |panel, window, cx| {
                        panel.run_pub(PubAction::Upgrade, window, cx)
                    });
                }
            })
            .register_action(|workspace, _: &PubOutdated, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    let _ = panel.downgrade().update_in(cx, |panel, window, cx| {
                        panel.run_pub(PubAction::Outdated, window, cx)
                    });
                }
            })
            .register_action(|workspace, _: &Doctor, _, cx| {
                if let Some(panel) = workspace.panel::<FlutterPanel>(cx) {
                    let _ = panel
                        .downgrade()
                        .update_in(cx, |panel, window, cx| panel.doctor(window, cx));
                }
            });
    })
    .detach();
}

pub fn register_workspace(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let panel = FlutterPanel::load(workspace, cx);
    let shared = panel.read(cx).state.clone();
    let status = cx.new(|_| FlutterStatusItem {
        workspace: workspace.weak_handle(),
        state: shared,
    });
    workspace.status_bar().update(cx, |status_bar, cx| {
        status_bar.add_right_item(status.clone(), window, cx);
    });
    workspace.add_panel(panel.clone(), window, cx);

    panel.update(cx, |panel, panel_cx| {
        panel.install_poll_task(window, status.downgrade(), panel_cx);
    });
}

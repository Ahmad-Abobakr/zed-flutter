//! GPUI integration for native Flutter tooling.
//!
//! The stateful process/session logic remains in the plain-Rust modules above;
//! this module only owns Zed-facing views, commands and workspace registration.

use std::collections::VecDeque;

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString, WeakEntity,
    Window, actions,
};
use ui::{Button, ButtonCommon, Clickable, Divider, IconButton, IconName, Label, LabelSize, Tooltip, prelude::*};
use workspace::dock::{DockPosition, PanelEvent};
use workspace::{HideStatusItem, ItemHandle, Panel, StatusItemView, Workspace};

use crate::devices::Device;
use crate::inspector::InspectorNode;
use crate::project::FlutterProject;
use crate::sdk::{FlutterSdk, resolve};
use crate::session::SessionSnapshot;
use crate::settings::FlutterSettings;

actions!(flutter, [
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
]);

#[derive(Default)]
struct UiState {
    project: Option<FlutterProject>,
    sdk: Option<FlutterSdk>,
    devices: Vec<Device>,
    selected_device: Option<String>,
    snapshot: Option<SessionSnapshot>,
    inspector: Option<InspectorNode>,
    devtools_uri: Option<String>,
    messages: VecDeque<SharedString>,
}

pub struct FlutterStatusItem {
    workspace: WeakEntity<Workspace>,
    state: UiState,
}

impl FlutterStatusItem {
    pub fn new(workspace: &Workspace) -> Self {
        Self { workspace: workspace.weak_handle(), state: UiState::default() }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else { return };
        if let Some(worktree) = workspace.read(cx).project().read(cx).worktrees(cx).next() {
            let root = worktree.read(cx).root_name().to_string();
            let path = worktree.read(cx).abs_path();
            let _ = (root, path);
        }
        let settings = FlutterSettings::load(None).unwrap_or_default();
        let resolution = resolve(None, &settings);
        self.state.sdk = resolution.sdk;
        cx.notify();
    }
}

impl Render for FlutterStatusItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !FlutterSettings::load(None).unwrap_or_default().show_device_status_item {
            return div().hidden().into_any_element();
        }
        let label = self.state.selected_device.clone().unwrap_or_else(|| {
            self.state.snapshot.as_ref().and_then(|s| s.device_id.clone()).unwrap_or_else(|| "Flutter".into())
        });
        div()
            .child(Button::new("flutter-status", label)
                .label_size(LabelSize::Small)
                .start_icon(ui::Icon::new(IconName::Debug))
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(workspace) = this.workspace.upgrade() {
                        workspace.update(cx, |workspace, cx| {
                            workspace.toggle_panel_focus::<FlutterPanel>(window, cx);
                        });
                    }
                }))
                .tooltip(Tooltip::text("Flutter run and devices")))
            .into_any_element()
    }
}

impl StatusItemView for FlutterStatusItem {
    fn set_active_pane_item(&mut self, _: Option<&dyn ItemHandle>, _: &mut Window, cx: &mut Context<Self>) {
        self.refresh(cx);
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

pub struct FlutterPanel {
    focus_handle: FocusHandle,
    state: UiState,
}

impl FlutterPanel {
    pub fn load(_workspace: WeakEntity<Workspace>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let focus_handle = cx.focus_handle();
            Self { focus_handle, state: UiState::default() }
        })
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let settings = FlutterSettings::load(None).unwrap_or_default();
        let resolution = resolve(None, &settings);
        self.state.sdk = resolution.sdk;
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for FlutterPanel {}
impl Focusable for FlutterPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle { self.focus_handle.clone() }
}

impl Panel for FlutterPanel {
    fn persistent_name() -> &'static str { "FlutterPanel" }
    fn panel_key() -> &'static str { "flutter" }
    fn position(&self, _: &Window, _: &App) -> DockPosition { DockPosition::Right }
    fn position_is_valid(&self, _: DockPosition) -> bool { true }
    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let _ = position;
        cx.notify();
    }
    fn default_size(&self, _: &Window, _: &App) -> gpui::Pixels { gpui::px(420.0) }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> { Some(IconName::Debug) }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> { Some("Flutter Inspector") }
    fn toggle_action(&self) -> Box<dyn gpui::Action> { Box::new(ToggleInspector) }
    fn activation_priority(&self) -> u32 { 8 }
}

impl Render for FlutterPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .key_context("FlutterPanel")
            .track_focus(&self.focus_handle)
            .child(h_flex().gap_1().p_2()
                .child(IconButton::new("flutter-run", IconName::PlayFilled)
                    .on_click(cx.listener(|this, _, _, cx| { this.refresh(cx); })))
                .child(IconButton::new("flutter-reload", IconName::Rerun)
                    .tooltip(Tooltip::text("Hot Reload")))
                .child(IconButton::new("flutter-restart", IconName::HistoryRerun)
                    .tooltip(Tooltip::text("Hot Restart")))
                .child(IconButton::new("flutter-stop", IconName::Stop)
                    .tooltip(Tooltip::text("Stop")))
                .child(IconButton::new("flutter-devtools", IconName::Terminal)
                    .tooltip(Tooltip::text("Open DevTools"))))
            .child(Divider::horizontal().color(ui::DividerColor::Border))
            .child(v_flex().p_2().gap_1()
                .child(Label::new("Widget Inspector").size(LabelSize::Small))
                .child(Label::new(self.state.inspector.as_ref()
                    .map(|n| n.render_text())
                    .unwrap_or_else(|| "Run a Flutter app to inspect widgets".into()))))
            .child(v_flex().p_2().gap_1()
                .child(Label::new("Output").size(LabelSize::Small))
                .children(self.state.messages.iter().cloned().map(Label::new)))
    }
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _cx| {
        workspace
            .register_action(|workspace, _: &Run, window, cx| {
                workspace.toggle_panel_focus::<FlutterPanel>(window, cx);
            })
            .register_action(|workspace, _: &ToggleInspector, window, cx| {
                workspace.toggle_panel_focus::<FlutterPanel>(window, cx);
            })
            .register_action(|_, _: &HotReload, _, cx| {
                cx.notify();
            })
            .register_action(|_, _: &HotRestart, _, cx| {
                cx.notify();
            })
            .register_action(|_, _: &Stop, _, cx| {
                cx.notify();
            })
            .register_action(|_, _: &OpenDevTools, _, cx| {
                cx.notify();
            })
            .register_action(|_, _: &PubGet, _, cx| {
                cx.notify();
            })
            .register_action(|_, _: &PubUpgrade, _, cx| {
                cx.notify();
            })
            .register_action(|_, _: &PubOutdated, _, cx| {
                cx.notify();
            })
            .register_action(|_, _: &Doctor, _, cx| {
                cx.notify();
            });
    }).detach();
}

pub fn register_workspace(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let status = cx.new(|_| FlutterStatusItem {
        workspace: workspace.weak_handle(),
        state: UiState::default(),
    });
    workspace.status_bar().update(cx, |status_bar, cx| {
        status_bar.add_right_item(status, window, cx);
    });

    let panel = FlutterPanel::load(workspace.weak_handle(), cx);
    workspace.add_panel(panel, window, cx);
}

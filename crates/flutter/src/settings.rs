//! Flutter settings.
//!
//! Preferences live under the top-level `flutter` key in Zed's `settings.json`
//! (both user and project-local `.zed/settings.json`).
//!
//! This fork intentionally mirrors these settings in
//! `crates/settings_content/src/settings_content.rs` so Zed's schema, settings
//! UI, and dock-position persistence understand them. Keep the two definitions
//! (field names, enum variants, and defaults) in sync when adding settings.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::jsonc::strip_jsonc;

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("value of the `flutter` key in {path} must be an object")]
    NotAnObject { path: PathBuf },
    #[error("invalid flutter settings: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotReloadOnSave {
    /// Never reload automatically.
    Off,
    /// Hot reload after saves settle.
    Reload,
    /// Hot restart after saves settle.
    Restart,
    /// Only reload when the user explicitly asks for it.
    #[default]
    ManualOnly,
}

impl HotReloadOnSave {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Reload => "reload",
            Self::Restart => "restart",
            Self::ManualOnly => "manual_only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DevToolsLaunchMode {
    /// Open the DevTools URL in the system browser.
    #[default]
    ExternalBrowser,
    /// Prefer an embedded/docked view when the platform supports it, falling
    /// back to the external browser otherwise.
    Docked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FlutterDockPosition {
    #[default]
    Left,
    Right,
    Bottom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct FlutterSettings {
    /// Explicit Flutter SDK root. Overrides `FLUTTER_ROOT` and `PATH`, but a
    /// project-local FVM SDK still wins.
    pub sdk_path: Option<PathBuf>,
    pub hot_reload_on_save: HotReloadOnSave,
    /// Debounce window used before a save-triggered reload is issued.
    pub reload_debounce_ms: u64,
    pub auto_open_inspector: bool,
    pub devtools_launch_mode: DevToolsLaunchMode,
    /// Show lightweight closing labels for multi-line widget constructors.
    pub show_closing_labels: bool,
    /// Poll connected devices in the background.
    pub device_polling: bool,
    pub device_poll_interval_ms: u64,
    /// Show the SDK/device chip in the status bar.
    pub show_device_status_item: bool,
    /// Start the app paused when a launch configuration asks for it.
    pub start_paused: bool,
    /// Name of the launch configuration used by "Run Flutter".
    pub launch_configuration: Option<String>,
    /// Extra arguments appended to every `flutter run`.
    pub run_args: Vec<String>,
    /// Preferred dock position for the Flutter panel.
    pub dock: FlutterDockPosition,
}

impl Default for FlutterSettings {
    fn default() -> Self {
        Self {
            sdk_path: None,
            hot_reload_on_save: HotReloadOnSave::ManualOnly,
            reload_debounce_ms: 350,
            auto_open_inspector: false,
            devtools_launch_mode: DevToolsLaunchMode::ExternalBrowser,
            show_closing_labels: true,
            device_polling: true,
            device_poll_interval_ms: 5_000,
            show_device_status_item: true,
            start_paused: false,
            launch_configuration: None,
            run_args: Vec::new(),
            dock: FlutterDockPosition::Left,
        }
    }
}

impl FlutterSettings {
    /// Build settings from already-parsed `settings.json` values.
    ///
    /// Later layers override earlier ones. Only the `flutter` key is read.
    pub fn from_values<'a>(
        layers: impl IntoIterator<Item = &'a Value>,
    ) -> Result<Self, SettingsError> {
        let mut merged = Value::Object(serde_json::Map::new());
        for layer in layers {
            let Some(flutter) = layer.get("flutter") else {
                continue;
            };
            if flutter.is_null() {
                continue;
            }
            let Some(obj) = flutter.as_object() else {
                return Err(SettingsError::NotAnObject {
                    path: PathBuf::from("<settings>"),
                });
            };
            merge_objects(&mut merged, obj);
        }

        if merged.as_object().is_some_and(|o| o.is_empty()) {
            return Ok(Self::default());
        }

        serde_json::from_value(merged)
            .map_err(|e| SettingsError::Invalid(e.to_string()))
            .and_then(|settings: FlutterSettings| settings.validated())
    }

    /// Parse settings from a JSONC string (for tests or in-memory overrides).
    pub fn from_jsonc_str(contents: &str) -> Result<Self, SettingsError> {
        let value: Value = serde_json::from_str(&strip_jsonc(contents))
            .map_err(|e| SettingsError::Invalid(e.to_string()))?;
        Self::from_values([&value])
    }

    /// Load user and project settings from disk. Missing files are treated as
    /// empty layers.
    pub fn load(project_root: Option<&Path>) -> Result<Self, SettingsError> {
        let mut global = Value::Object(serde_json::Map::new());
        let mut local = Value::Object(serde_json::Map::new());

        if let Some(path) = default_global_settings_path() {
            if let Some(value) = read_settings_value(&path)? {
                global = value;
            }
        }
        if let Some(root) = project_root {
            let path = root.join(".zed").join("settings.json");
            if let Some(value) = read_settings_value(&path)? {
                local = value;
            }
        }
        Self::from_values([&global, &local])
    }

    /// Overlay environment-variable overrides (useful for CI and tests).
    pub fn with_env_overrides(mut self, env: &std::collections::HashMap<String, String>) -> Self {
        if let Some(sdk) = env.get("ZED_FLUTTER_SDK_PATH").filter(|s| !s.is_empty()) {
            self.sdk_path = Some(PathBuf::from(sdk));
        }
        if let Some(mode) = env.get("ZED_FLUTTER_HOT_RELOAD_ON_SAVE") {
            match mode.as_str() {
                "off" => self.hot_reload_on_save = HotReloadOnSave::Off,
                "reload" => self.hot_reload_on_save = HotReloadOnSave::Reload,
                "restart" => self.hot_reload_on_save = HotReloadOnSave::Restart,
                "manual_only" => self.hot_reload_on_save = HotReloadOnSave::ManualOnly,
                _ => {}
            }
        }
        self
    }

    fn validated(self) -> Result<Self, SettingsError> {
        if self.reload_debounce_ms > 10_000 {
            return Err(SettingsError::Invalid(
                "reload_debounce_ms must be at most 10000".into(),
            ));
        }
        if self.device_poll_interval_ms < 500 {
            return Err(SettingsError::Invalid(
                "device_poll_interval_ms must be at least 500".into(),
            ));
        }
        Ok(self)
    }
}

fn merge_objects(target: &mut Value, source: &serde_json::Map<String, Value>) {
    let target_obj = target
        .as_object_mut()
        .expect("target is always initialized as an object");
    for (key, value) in source {
        match (target_obj.get_mut(key), value) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                merge_nested(existing, incoming);
            }
            _ => {
                target_obj.insert(key.clone(), value.clone());
            }
        }
    }
}

fn merge_nested(
    target: &mut serde_json::Map<String, Value>,
    source: &serde_json::Map<String, Value>,
) {
    for (key, value) in source {
        match (target.get_mut(key), value) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                merge_nested(existing, incoming);
            }
            _ => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

fn read_settings_value(path: &Path) -> Result<Option<Value>, SettingsError> {
    if !path.exists() {
        return Ok(None);
    }
    let contents = std::fs::read_to_string(path).map_err(|source| SettingsError::Io {
        path: path.to_owned(),
        source,
    })?;
    if contents.trim().is_empty() {
        return Ok(None);
    }
    let value: Value =
        serde_json::from_str(&strip_jsonc(&contents)).map_err(|source| SettingsError::Json {
            path: path.to_owned(),
            source,
        })?;
    if value.get("flutter").is_some()
        && !value["flutter"].is_object()
        && !value["flutter"].is_null()
    {
        return Err(SettingsError::NotAnObject {
            path: path.to_owned(),
        });
    }
    Ok(Some(value))
}

pub fn default_global_settings_path() -> Option<PathBuf> {
    let env = std::env::vars().collect::<std::collections::HashMap<_, _>>();
    global_settings_path_for(&env)
}

pub fn global_settings_path_for(
    env: &std::collections::HashMap<String, String>,
) -> Option<PathBuf> {
    if let Some(config) = env.get("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(config).join("zed").join("settings.json"));
    }
    env.get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("zed")
                .join("settings.json")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_conservative() {
        let settings = FlutterSettings::from_jsonc_str("{}").unwrap();
        assert_eq!(settings.hot_reload_on_save, HotReloadOnSave::ManualOnly);
        assert_eq!(settings.reload_debounce_ms, 350);
        assert!(!settings.auto_open_inspector);
        assert!(settings.device_polling);
        assert!(settings.show_closing_labels);
        assert_eq!(
            settings.devtools_launch_mode,
            DevToolsLaunchMode::ExternalBrowser
        );
    }

    #[test]
    fn project_layer_overrides_global_layer() {
        let global = serde_json::json!({
            "flutter": {
                "sdk_path": "/opt/flutter",
                "hot_reload_on_save": "reload",
                "show_closing_labels": false
            },
            "theme": "One Dark"
        });
        let local = serde_json::json!({
            "flutter": {
                "hot_reload_on_save": "restart",
                "devtools_launch_mode": "docked",
                "run_args": ["--dart-define=FOO=bar"]
            }
        });
        let settings = FlutterSettings::from_values([&global, &local]).unwrap();
        assert_eq!(
            settings.sdk_path.as_deref(),
            Some(Path::new("/opt/flutter"))
        );
        assert_eq!(settings.hot_reload_on_save, HotReloadOnSave::Restart);
        assert_eq!(settings.devtools_launch_mode, DevToolsLaunchMode::Docked);
        assert!(!settings.show_closing_labels);
        assert_eq!(settings.run_args, vec!["--dart-define=FOO=bar"]);
    }

    #[test]
    fn parses_jsonc_and_ignores_unrelated_keys() {
        let settings = FlutterSettings::from_jsonc_str(
            r#"{
                // Zed settings may contain comments.
                "theme": "One Dark",
                "flutter": {
                    "hot_reload_on_save": "reload",
                    "reload_debounce_ms": 200,
                    "future_unknown_option": true,
                },
            }"#,
        )
        .unwrap();
        assert_eq!(settings.hot_reload_on_save, HotReloadOnSave::Reload);
        assert_eq!(settings.reload_debounce_ms, 200);
    }

    #[test]
    fn rejects_invalid_values() {
        assert!(FlutterSettings::from_jsonc_str(r#"{"flutter": []}"#).is_err());
        assert!(
            FlutterSettings::from_jsonc_str(r#"{"flutter": {"hot_reload_on_save": "sometimes"}}"#)
                .is_err()
        );
        assert!(
            FlutterSettings::from_jsonc_str(r#"{"flutter": {"device_poll_interval_ms": 10}}"#)
                .is_err()
        );
    }

    #[test]
    fn env_overrides_apply() {
        let env = std::collections::HashMap::from([
            ("ZED_FLUTTER_SDK_PATH".to_string(), "/sdk".to_string()),
            (
                "ZED_FLUTTER_HOT_RELOAD_ON_SAVE".to_string(),
                "reload".to_string(),
            ),
        ]);
        let settings = FlutterSettings::default().with_env_overrides(&env);
        assert_eq!(settings.sdk_path.as_deref(), Some(Path::new("/sdk")));
        assert_eq!(settings.hot_reload_on_save, HotReloadOnSave::Reload);
    }
}

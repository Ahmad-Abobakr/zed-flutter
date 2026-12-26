//! Launch configurations (`.vscode/launch.json` compatibility).
//!
//! Zed's Flutter integration does not depend on the Dart Code extension, but
//! projects migrating from VS Code usually already have a `launch.json`. This
//! module reads the subset relevant to Flutter/Dart run configurations and
//! converts them into [`FlutterRunSpec`] overrides.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::jsonc::strip_jsonc;
use crate::session::{FlutterRunSpec, RunMode};

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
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
    #[error("launch.json must contain a `configurations` array")]
    MissingConfigurations,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlutterLaunchConfig {
    pub name: String,
    pub request: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flavor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(default)]
    pub tool_args: Vec<String>,
    #[serde(default)]
    pub start_paused: bool,
}

/// Launch configuration with paths and `${...}` variables resolved.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLaunch {
    pub name: String,
    pub request: String,
    pub target: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub flavor: Option<String>,
    pub mode: RunMode,
    pub device_id: Option<String>,
    pub route: Option<String>,
    pub extra_args: Vec<String>,
    pub start_paused: bool,
    pub is_attach: bool,
}

impl FlutterLaunchConfig {
    /// Resolve VS Code variables and flatten the configuration.
    pub fn resolve(
        &self,
        project_root: &Path,
        env: &HashMap<String, String>,
    ) -> ResolvedLaunch {
        let expand = |value: &str| expand_variables(value, project_root, env);

        let target = self
            .program
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(&expand);
        let cwd = self.cwd.as_deref().map(&expand).map(PathBuf::from);
        let flavor = self
            .flavor
            .as_deref()
            .filter(|f| !f.trim().is_empty())
            .map(&expand);
        let device_id = self
            .device_id
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(&expand);
        let route = self
            .route
            .as_deref()
            .filter(|r| !r.trim().is_empty())
            .map(&expand);

        let args = self.args.iter().map(|arg| expand(arg)).collect::<Vec<_>>();
        let tool_args = self
            .tool_args
            .iter()
            .map(|arg| expand(arg))
            .collect::<Vec<_>>();

        let mut extra_args = tool_args;
        extra_args.extend(args.iter().cloned());

        let mut mode = self
            .mode
            .as_deref()
            .and_then(parse_mode)
            .unwrap_or(RunMode::Debug);
        // `--release` / `--profile` may also appear in toolArgs.
        if extra_args.iter().any(|arg| arg == "--release") {
            mode = RunMode::Release;
        } else if extra_args.iter().any(|arg| arg == "--profile") {
            mode = RunMode::Profile;
        }
        let start_paused = self.start_paused || extra_args.iter().any(|arg| arg == "--start-paused");

        let env = self
            .env
            .iter()
            .map(|(key, value)| (key.clone(), expand(value)))
            .collect();

        ResolvedLaunch {
            name: self.name.clone(),
            request: self.request.clone(),
            target,
            args,
            cwd,
            env,
            flavor,
            mode,
            device_id,
            route,
            extra_args,
            start_paused,
            is_attach: self.request.eq_ignore_ascii_case("attach"),
        }
    }

    /// Apply this configuration to a run spec.
    pub fn apply_to_spec(
        &self,
        spec: &mut FlutterRunSpec,
        project_root: &Path,
        env: &HashMap<String, String>,
    ) {
        let resolved = self.resolve(project_root, env);
        if let Some(target) = resolved.target {
            spec.target = Some(target);
        }
        if let Some(flavor) = resolved.flavor {
            spec.flavor = Some(flavor);
        }
        if let Some(device_id) = resolved.device_id {
            spec.device_id = Some(device_id);
        }
        if let Some(route) = resolved.route {
            spec.route = Some(route);
        }
        spec.mode = resolved.mode;
        if resolved.start_paused {
            spec.start_paused = true;
        }
        spec.extra_args.extend(resolved.extra_args);
        spec.env.extend(resolved.env);
    }
}

fn parse_mode(mode: &str) -> Option<RunMode> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "debug" => Some(RunMode::Debug),
        "profile" => Some(RunMode::Profile),
        "release" => Some(RunMode::Release),
        _ => None,
    }
}

/// Parse a `launch.json` document and return only Dart/Flutter configurations.
pub fn parse_launch_json(contents: &str) -> Result<Vec<FlutterLaunchConfig>, serde_json::Error> {
    let value: Value = serde_json::from_str(&strip_jsonc(contents))?;
    Ok(configs_from_value(&value))
}

fn configs_from_value(value: &Value) -> Vec<FlutterLaunchConfig> {
    let Some(configs) = value.get("configurations").and_then(Value::as_array) else {
        return Vec::new();
    };
    configs
        .iter()
        .filter_map(config_from_value)
        .collect()
}

fn config_from_value(value: &Value) -> Option<FlutterLaunchConfig> {
    let object = value.as_object()?;
    let config_type = object
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_dart = matches!(config_type.as_str(), "dart" | "flutter");
    if !is_dart {
        return None;
    }

    let string_field = |key: &str| -> Option<String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
    };
    let bool_field = |key: &str| -> bool {
        object.get(key).and_then(Value::as_bool).unwrap_or(false)
    };
    let string_array = |key: &str| -> Vec<String> {
        match object.get(key) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect(),
            Some(Value::String(single)) => vec![single.clone()],
            _ => Vec::new(),
        }
    };
    let mut env = BTreeMap::new();
    if let Some(Value::Object(entries)) = object.get("env") {
        for (key, value) in entries {
            match value {
                Value::String(s) => {
                    env.insert(key.clone(), s.clone());
                }
                Value::Number(n) => {
                    env.insert(key.clone(), n.to_string());
                }
                Value::Bool(b) => {
                    env.insert(key.clone(), b.to_string());
                }
                _ => {}
            }
        }
    }

    let mode = string_field("mode")
        .or_else(|| string_field("flutterMode"))
        .or_else(|| string_field("runMode"));

    Some(FlutterLaunchConfig {
        name: string_field("name").unwrap_or_else(|| "Flutter".into()),
        request: string_field("request").unwrap_or_else(|| "launch".into()),
        program: string_field("program"),
        args: string_array("args"),
        cwd: string_field("cwd"),
        env,
        flavor: string_field("flavor"),
        mode,
        device_id: string_field("deviceId").or_else(|| string_field("device")),
        route: string_field("route"),
        tool_args: string_array("toolArgs"),
        start_paused: bool_field("startPaused") || bool_field("pause"),
    })
}

/// Load Flutter launch configurations from `<project_root>/.vscode/launch.json`.
///
/// A missing file returns an empty list.
pub fn load_launch_configs(project_root: &Path) -> Result<Vec<FlutterLaunchConfig>, LaunchError> {
    let path = project_root.join(".vscode").join("launch.json");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let contents = std::fs::read_to_string(&path).map_err(|source| LaunchError::Io {
        path: path.clone(),
        source,
    })?;
    let value: Value = serde_json::from_str(&strip_jsonc(&contents)).map_err(|source| {
        LaunchError::Json {
            path: path.clone(),
            source,
        }
    })?;
    if !value.is_object() || !value.get("configurations").is_some_and(Value::is_array) {
        return Err(LaunchError::MissingConfigurations);
    }
    let configs = configs_from_value(&value);
    if configs.is_empty() && !value["configurations"].as_array().unwrap().is_empty() {
        // There were configurations, just none for Flutter/Dart.
    }
    Ok(configs)
}

/// Pick a configuration by name (exact, then case-insensitive), otherwise the
/// first launch configuration, then the first configuration.
pub fn select_launch_config<'a>(
    configs: &'a [FlutterLaunchConfig],
    preferred: Option<&str>,
) -> Option<&'a FlutterLaunchConfig> {
    if let Some(preferred) = preferred.map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(config) = configs.iter().find(|c| c.name == preferred) {
            return Some(config);
        }
        let lower = preferred.to_ascii_lowercase();
        if let Some(config) = configs
            .iter()
            .find(|c| c.name.to_ascii_lowercase() == lower)
        {
            return Some(config);
        }
    }
    configs
        .iter()
        .find(|c| !c.request.eq_ignore_ascii_case("attach"))
        .or_else(|| configs.first())
}

/// Expand `${workspaceFolder}`, `${workspaceRoot}`, `${env:NAME}` and simple
/// `${VAR}` references. Unknown variables are left untouched.
pub fn expand_variables(
    input: &str,
    project_root: &Path,
    env: &HashMap<String, String>,
) -> String {
    let root = project_root.to_string_lossy();
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = &after[..end];
        let replacement = if name == "workspaceFolder" || name == "workspaceRoot" {
            Some(root.as_ref())
        } else if let Some(var) = name.strip_prefix("env:") {
            env.get(var).map(String::as_str)
        } else {
            env.get(name).map(String::as_str)
        };
        match replacement {
            Some(value) => output.push_str(value),
            None => {
                output.push_str("${");
                output.push_str(name);
                output.push('}');
            }
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdk::{FlutterSdk, SdkSource};

    const LAUNCH_JSON: &str = r#"{
        // VS Code launch configurations
        "version": "0.2.0",
        "configurations": [
            {
                "name": "Run Flutter",
                "type": "dart",
                "request": "launch",
                "program": "lib/main.dart",
                "cwd": "${workspaceFolder}",
                "args": ["--foo", "bar"],
                "toolArgs": ["--dart-define=API_URL=${env:API_URL}",],
                "env": { "API_URL": "https://example.test", "RETRIES": 3 },
                "flavor": "dev",
                "deviceId": "linux",
            },
            {
                "name": "Profile App",
                "type": "dart",
                "request": "launch",
                "program": "${workspaceFolder}/lib/profile_main.dart",
                "flutterMode": "profile",
                "route": "/settings",
            },
            {
                "name": "Release via tool args",
                "type": "flutter",
                "request": "launch",
                "toolArgs": ["--release"],
            },
            {
                "name": "Attach to app",
                "type": "dart",
                "request": "attach",
                "vmServiceUri": "ws://127.0.0.1:1234/ws",
            },
            {
                "name": "Node script",
                "type": "node",
                "request": "launch",
                "program": "server.js",
            },
        ],
    }"#;

    #[test]
    fn parses_jsonc_launch_configs_and_filters_non_dart() {
        let configs = parse_launch_json(LAUNCH_JSON).unwrap();
        assert_eq!(configs.len(), 4);
        assert_eq!(configs[0].name, "Run Flutter");
        assert_eq!(configs[0].program.as_deref(), Some("lib/main.dart"));
        assert_eq!(configs[0].args, vec!["--foo", "bar"]);
        assert_eq!(configs[0].tool_args, vec!["--dart-define=API_URL=${env:API_URL}"]);
        assert_eq!(configs[0].env.get("RETRIES").map(String::as_str), Some("3"));
        assert_eq!(configs[1].mode.as_deref(), Some("profile"));
        assert!(configs[3].request == "attach");
    }

    #[test]
    fn resolves_variables_and_builds_spec_overrides() {
        let configs = parse_launch_json(LAUNCH_JSON).unwrap();
        let env = HashMap::from([("API_URL".to_string(), "https://api.test".to_string())]);
        let root = Path::new("/work/icarus");
        let resolved = configs[0].resolve(root, &env);
        assert_eq!(resolved.target.as_deref(), Some("lib/main.dart"));
        assert_eq!(resolved.cwd.as_deref(), Some(Path::new("/work/icarus")));
        assert_eq!(resolved.flavor.as_deref(), Some("dev"));
        assert_eq!(resolved.device_id.as_deref(), Some("linux"));
        assert_eq!(resolved.mode, RunMode::Debug);
        assert_eq!(
            resolved.extra_args,
            vec![
                "--dart-define=API_URL=https://api.test",
                "--foo",
                "bar"
            ]
        );
        // Literal env values from launch.json stay as configured; only
        // `${env:...}` references read from the environment.
        assert_eq!(
            resolved.env,
            vec![
                ("API_URL".to_string(), "https://example.test".to_string()),
                ("RETRIES".to_string(), "3".to_string())
            ]
        );
        assert!(!resolved.is_attach);

        let profile = configs[1].resolve(root, &env);
        assert_eq!(profile.target.as_deref(), Some("/work/icarus/lib/profile_main.dart"));
        assert_eq!(profile.mode, RunMode::Profile);
        assert_eq!(profile.route.as_deref(), Some("/settings"));

        let release = configs[2].resolve(root, &env);
        assert_eq!(release.mode, RunMode::Release);
        assert!(release.extra_args.contains(&"--release".to_string()));

        assert!(configs[3].resolve(root, &env).is_attach);
    }

    #[test]
    fn applies_config_to_flutter_run_spec() {
        let dir = tempfile::tempdir().unwrap();
        let sdk_root = dir.path().join("sdk");
        std::fs::create_dir_all(sdk_root.join("bin")).unwrap();
        std::fs::write(sdk_root.join("bin/flutter"), "#!/bin/sh\n").unwrap();
        let sdk = FlutterSdk::from_path(&sdk_root, SdkSource::Settings).unwrap();

        let configs = parse_launch_json(LAUNCH_JSON).unwrap();
        let mut spec = FlutterRunSpec::new(sdk, dir.path());
        let env = HashMap::from([("API_URL".to_string(), "https://api.test".to_string())]);
        configs[0].apply_to_spec(&mut spec, dir.path(), &env);
        assert_eq!(spec.device_id.as_deref(), Some("linux"));
        assert_eq!(spec.target.as_deref(), Some("lib/main.dart"));
        assert_eq!(spec.flavor.as_deref(), Some("dev"));
        assert!(spec.env.contains(&("API_URL".into(), "https://example.test".into())));
        let args = spec.flutter_args();
        assert!(args.contains(&"--flavor".to_string()));
        assert!(args.contains(&"--dart-define=API_URL=https://api.test".to_string()));
    }

    #[test]
    fn selects_preferred_launch_configuration() {
        let configs = parse_launch_json(LAUNCH_JSON).unwrap();
        assert_eq!(select_launch_config(&configs, Some("Profile App")).unwrap().name, "Profile App");
        assert_eq!(select_launch_config(&configs, Some("profile app")).unwrap().name, "Profile App");
        assert_eq!(select_launch_config(&configs, Some("missing")).unwrap().name, "Run Flutter");
        assert_eq!(select_launch_config(&configs, None).unwrap().name, "Run Flutter");
        assert!(select_launch_config(&[], Some("x")).is_none());
    }

    #[test]
    fn loads_from_vscode_directory_and_handles_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_launch_configs(dir.path()).unwrap().is_empty());

        std::fs::create_dir_all(dir.path().join(".vscode")).unwrap();
        std::fs::write(dir.path().join(".vscode/launch.json"), LAUNCH_JSON).unwrap();
        let configs = load_launch_configs(dir.path()).unwrap();
        assert_eq!(configs.len(), 4);

        std::fs::write(dir.path().join(".vscode/launch.json"), r#"{"version": "0.2.0"}"#).unwrap();
        assert!(matches!(
            load_launch_configs(dir.path()),
            Err(LaunchError::MissingConfigurations)
        ));

        std::fs::write(dir.path().join(".vscode/launch.json"), "{ broken").unwrap();
        assert!(matches!(load_launch_configs(dir.path()), Err(LaunchError::Json { .. })));
    }

    #[test]
    fn expands_unknown_variables_verbatim() {
        let env = HashMap::new();
        assert_eq!(
            expand_variables("${workspaceFolder}/a/${unknown}/b", Path::new("/p"), &env),
            "/p/a/${unknown}/b"
        );
        assert_eq!(expand_variables("${unterminated", Path::new("/p"), &env), "${unterminated");
    }
}

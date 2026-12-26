//! `flutter pub` actions and machine-readable `pub outdated` parsing.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::process::{CommandOutput, CommandSpec, run_capture};
use crate::sdk::FlutterSdk;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PubAction {
    Get,
    Upgrade,
    Outdated,
}

impl PubAction {
    pub const ALL: [PubAction; 3] = [Self::Get, Self::Upgrade, Self::Outdated];

    pub fn label(self) -> &'static str {
        match self {
            Self::Get => "Pub: Get Packages",
            Self::Upgrade => "Pub: Upgrade Packages",
            Self::Outdated => "Pub: Outdated Packages",
        }
    }

    pub fn subcommand(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Upgrade => "upgrade",
            Self::Outdated => "outdated",
        }
    }

    /// Whether the command benefits from being run in a background task with
    /// progress output (all pub actions can resolve the network).
    pub fn is_long_running(self) -> bool {
        true
    }
}

/// Build the command for a pub action.
pub fn pub_command(
    sdk: &FlutterSdk,
    action: PubAction,
    project_root: &Path,
    extra_args: &[String],
) -> CommandSpec {
    let mut spec = CommandSpec::new(&sdk.flutter_bin)
        .arg("pub")
        .arg(action.subcommand())
        .cwd(project_root)
        .env("FLUTTER_ROOT", sdk.root.to_string_lossy().into_owned());

    let mut sdk_paths = vec![sdk.root.join("bin")];
    if let Some(existing) = std::env::var_os("PATH") {
        sdk_paths.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(sdk_paths) {
        spec = spec.env("PATH", joined.to_string_lossy().into_owned());
    }

    if action == PubAction::Outdated {
        spec = spec.arg("--json");
    }
    for arg in extra_args {
        spec = spec.arg(arg.clone());
    }
    spec
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutdatedPackage {
    pub name: String,
    pub kind: Option<String>,
    pub current: Option<String>,
    pub upgradable: Option<String>,
    pub resolvable: Option<String>,
    pub latest: Option<String>,
    /// True when `latest` differs from `resolvable` (major upgrade held back).
    pub is_discontinued: bool,
}

impl OutdatedPackage {
    pub fn is_up_to_date(&self) -> bool {
        let Some(current) = self.current.as_deref() else {
            return false;
        };
        match self
            .resolvable
            .as_deref()
            .or(self.upgradable.as_deref())
        {
            Some(target) => current == target,
            None => true,
        }
    }

    pub fn summary(&self) -> String {
        let current = self.current.as_deref().unwrap_or("missing");
        let resolvable = self.resolvable.as_deref().unwrap_or("-");
        let latest = self.latest.as_deref().unwrap_or("-");
        format!("{} {current} → {resolvable} (latest: {latest})", self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct OutdatedReport {
    pub packages: Vec<OutdatedPackage>,
}

impl OutdatedReport {
    pub fn outdated_count(&self) -> usize {
        self.packages
            .iter()
            .filter(|package| !package.is_up_to_date())
            .count()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PubError {
    #[error("failed to parse `pub outdated --json` output: {0}")]
    Json(#[from] serde_json::Error),
    #[error("`pub outdated --json` output did not contain a `packages` array")]
    MissingPackages,
}

fn version_from(info: Option<&Value>) -> Option<String> {
    match info {
        Some(Value::Object(object)) => object
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned),
        Some(Value::String(version)) => Some(version.clone()),
        _ => None,
    }
}

/// Parse `flutter pub outdated --json` output.
pub fn parse_outdated_json(json: &str) -> Result<OutdatedReport, PubError> {
    let trimmed = json.trim();
    let value: Value = match serde_json::from_str(trimmed) {
        Ok(value) => value,
        Err(first_error) => {
            // `flutter pub` may print tool notices around the JSON object.
            let Some(start) = trimmed.find('{') else {
                return Err(first_error.into());
            };
            let Some(end) = trimmed.rfind('}') else {
                return Err(first_error.into());
            };
            serde_json::from_str(&trimmed[start..=end])?
        }
    };
    let packages = value
        .get("packages")
        .and_then(Value::as_array)
        .ok_or(PubError::MissingPackages)?;

    let mut result = Vec::with_capacity(packages.len());
    for entry in packages {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let Some(name) = object.get("package").and_then(Value::as_str) else {
            continue;
        };
        result.push(OutdatedPackage {
            name: name.to_string(),
            kind: object.get("kind").and_then(Value::as_str).map(str::to_owned),
            current: version_from(object.get("current")),
            upgradable: version_from(object.get("upgradable")),
            resolvable: version_from(object.get("resolvable")),
            latest: version_from(object.get("latest")),
            is_discontinued: object
                .get("isDiscontinued")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    Ok(OutdatedReport { packages: result })
}

#[derive(Debug, Clone)]
pub struct PubActionResult {
    pub action: PubAction,
    pub project_root: PathBuf,
    pub output: CommandOutput,
}

impl PubActionResult {
    pub fn success(&self) -> bool {
        self.output.success()
    }

    pub fn summary(&self) -> String {
        if self.output.success() {
            format!("{} completed", self.action.label())
        } else {
            format!("{} failed: {}", self.action.label(), self.output.error_summary())
        }
    }
}

/// Run a pub action to completion (blocking; call from a background thread in
/// the UI layer).
pub fn run_pub_action(
    sdk: &FlutterSdk,
    action: PubAction,
    project_root: &Path,
    extra_args: &[String],
) -> std::io::Result<PubActionResult> {
    let output = run_capture(&pub_command(sdk, action, project_root, extra_args))?;
    Ok(PubActionResult {
        action,
        project_root: project_root.to_path_buf(),
        output,
    })
}

/// Run `pub outdated --json` and parse the result. Non-zero exits are still
/// parsed when output is valid JSON (Dart pub exits 1 when packages are
/// outdated).
pub fn fetch_outdated(
    sdk: &FlutterSdk,
    project_root: &Path,
) -> Result<OutdatedReport, String> {
    let spec = pub_command(sdk, PubAction::Outdated, project_root, &[]);
    let output = run_capture(&spec).map_err(|err| format!("failed to run pub outdated: {err}"))?;
    match parse_outdated_json(&output.stdout) {
        Ok(report) => Ok(report),
        Err(err) => {
            if output.stderr.trim().is_empty() {
                Err(err.to_string())
            } else {
                Err(format!("{err}: {}", output.stderr.trim()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdk::SdkSource;

    fn fake_sdk(dir: &Path) -> FlutterSdk {
        let root = dir.join("flutter");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/flutter"), "#!/bin/sh\n").unwrap();
        FlutterSdk::from_path(&root, SdkSource::Settings).unwrap()
    }

    #[test]
    fn builds_pub_action_commands() {
        let dir = tempfile::tempdir().unwrap();
        let sdk = fake_sdk(dir.path());
        let project = dir.path().join("project");

        let get = pub_command(&sdk, PubAction::Get, &project, &[]);
        assert_eq!(get.args, vec!["pub", "get"]);
        assert_eq!(get.cwd.as_deref(), Some(project.as_path()));

        let upgrade = pub_command(
            &sdk,
            PubAction::Upgrade,
            &project,
            &["--major-versions".to_string()],
        );
        assert_eq!(upgrade.args, vec!["pub", "upgrade", "--major-versions"]);

        let outdated = pub_command(&sdk, PubAction::Outdated, &project, &[]);
        assert_eq!(outdated.args, vec!["pub", "outdated", "--json"]);
        assert_eq!(outdated.program, sdk.flutter_bin);
    }

    #[test]
    fn parses_pub_outdated_json() {
        let json = r#"{
            "packages": [
                {
                    "package": "http",
                    "kind": "direct",
                    "current": {"version": "1.1.0"},
                    "upgradable": {"version": "1.2.2"},
                    "resolvable": {"version": "1.2.2"},
                    "latest": {"version": "1.3.0"}
                },
                {
                    "package": "path",
                    "kind": "transitive",
                    "current": {"version": "1.9.1"},
                    "upgradable": {"version": "1.9.1"},
                    "resolvable": {"version": "1.9.1"},
                    "latest": {"version": "1.9.1"}
                },
                {
                    "package": "old_pkg",
                    "current": null,
                    "resolvable": {"version": "2.0.0"},
                    "latest": {"version": "2.0.0"},
                    "isDiscontinued": true
                }
            ],
            "showing": "outdated"
        }"#;
        let report = parse_outdated_json(json).unwrap();
        assert_eq!(report.packages.len(), 3);
        assert_eq!(report.packages[0].name, "http");
        assert_eq!(report.packages[0].current.as_deref(), Some("1.1.0"));
        assert_eq!(report.packages[0].resolvable.as_deref(), Some("1.2.2"));
        assert_eq!(report.packages[0].latest.as_deref(), Some("1.3.0"));
        assert!(!report.packages[0].is_up_to_date());
        assert_eq!(report.packages[0].summary(), "http 1.1.0 → 1.2.2 (latest: 1.3.0)");

        assert!(report.packages[1].is_up_to_date());
        assert!(report.packages[2].is_discontinued);
        assert_eq!(report.packages[2].summary(), "old_pkg missing → 2.0.0 (latest: 2.0.0)");
        assert_eq!(report.outdated_count(), 2);
    }

    #[test]
    fn tolerates_noise_and_empty_reports() {
        let report = parse_outdated_json("Resolving dependencies...\n{\"packages\": []}\n").unwrap();
        assert!(report.packages.is_empty());
        assert!(parse_outdated_json("{\"other\": true}").is_err());
        assert!(parse_outdated_json("not json").is_err());
    }
}

//! Flutter SDK discovery and version metadata.
//!
//! Resolution order for a project:
//! 1. Project-local FVM configuration (`.fvm/flutter_sdk`, `.fvmrc`,
//!    `.fvm/fvm_config.json`).
//! 2. Explicit SDK path from Flutter settings (`.zed/settings.json` /
//!    `ZED_FLUTTER_SDK_PATH`).
//! 3. `FLUTTER_ROOT`.
//! 4. `flutter` on `PATH`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::jsonc::strip_jsonc;
use crate::settings::FlutterSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SdkSource {
    /// Resolved through the project's `.fvm` directory/config.
    Fvm,
    /// Explicit `flutter.sdk_path` setting (or `ZED_FLUTTER_SDK_PATH`).
    Settings,
    /// `FLUTTER_ROOT` environment variable.
    FlutterRoot,
    /// `flutter` executable found on `PATH`.
    Path,
}

impl SdkSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fvm => "FVM",
            Self::Settings => "settings",
            Self::FlutterRoot => "FLUTTER_ROOT",
            Self::Path => "PATH",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlutterSdk {
    /// SDK root (the directory containing `bin/flutter`).
    pub root: PathBuf,
    pub flutter_bin: PathBuf,
    pub dart_bin: Option<PathBuf>,
    pub source: SdkSource,
}

impl FlutterSdk {
    /// Validate a candidate SDK path. Accepts the SDK root, its `bin`
    /// directory, or the `flutter` executable itself.
    pub fn from_path(path: &Path, source: SdkSource) -> Option<Self> {
        let root = normalize_sdk_root(path)?;
        let flutter_bin = flutter_binary_in(&root)?;
        let dart_candidate = if cfg!(windows) {
            root.join("bin").join("dart.bat")
        } else {
            root.join("bin").join("dart")
        };
        let dart_bin = dart_candidate.is_file().then_some(dart_candidate);
        Some(Self {
            root,
            flutter_bin,
            dart_bin,
            source,
        })
    }

    /// Command used to launch `flutter` with deterministic color/version
    /// behavior for machine-readable output.
    pub fn command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.flutter_bin);
        cmd.env("FLUTTER_ROOT", &self.root);
        if let Some(parent) = self.flutter_bin.parent().and_then(Path::parent) {
            // Prepend the SDK's own bin directory so the bundled Dart SDK wins
            // over any system Dart installation.
            let bin = parent.join("bin");
            let mut paths = vec![bin];
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                cmd.env("PATH", joined);
            }
        }
        cmd
    }
}

#[derive(Debug, Clone, Default)]
pub struct SdkResolution {
    pub sdk: Option<FlutterSdk>,
    /// Candidates that were checked and skipped, with the reason.
    pub skipped: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum VersionError {
    #[error("failed to parse `flutter --version --machine` output: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlutterVersion {
    #[serde(alias = "frameworkVersion")]
    pub framework_version: String,
    pub channel: String,
    #[serde(alias = "frameworkRevision")]
    pub framework_revision: Option<String>,
    #[serde(alias = "frameworkCommitDate")]
    pub framework_commit_date: Option<String>,
    #[serde(alias = "engineRevision")]
    pub engine_revision: Option<String>,
    #[serde(alias = "dartSdkVersion")]
    pub dart_sdk_version: String,
    #[serde(alias = "devToolsVersion")]
    pub dev_tools_version: Option<String>,
    #[serde(alias = "flutterRoot")]
    pub flutter_root: Option<PathBuf>,
}

impl FlutterVersion {
    pub fn parse(json: &str) -> Result<Self, VersionError> {
        let trimmed = json.trim();
        let version = match serde_json::from_str::<Self>(trimmed) {
            Ok(version) => version,
            Err(err) => {
                // `flutter --version --machine` may emit progress notices
                // before the JSON object.
                let Some(start) = trimmed.find('{') else {
                    return Err(VersionError::Parse(err.to_string()));
                };
                let Some(end) = trimmed.rfind('}') else {
                    return Err(VersionError::Parse(err.to_string()));
                };
                let candidate = trimmed
                    .get(start..=end)
                    .ok_or_else(|| VersionError::Parse(err.to_string()))?;
                serde_json::from_str::<Self>(candidate)
                    .map_err(|err| VersionError::Parse(err.to_string()))?
            }
        };
        if version.framework_version.is_empty() && version.dart_sdk_version.is_empty() {
            Err(VersionError::Parse("missing version fields".into()))
        } else {
            Ok(version)
        }
    }

    /// One-line summary for tooltips/status UI, e.g. `Flutter 3.50.2 (stable)`.
    pub fn summary(&self) -> String {
        let version = if self.framework_version.is_empty() {
            "unknown"
        } else {
            &self.framework_version
        };
        if self.channel.is_empty() {
            format!("Flutter {version}")
        } else {
            format!("Flutter {version} ({})", self.channel)
        }
    }
}

/// Query `flutter --version --machine` synchronously.
pub fn query_version(sdk: &FlutterSdk) -> Result<FlutterVersion, String> {
    let output = sdk
        .command()
        .args(["--version", "--machine"])
        .output()
        .map_err(|err| format!("failed to run {}: {err}", sdk.flutter_bin.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "`flutter --version --machine` exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    FlutterVersion::parse(&stdout).map_err(|err| err.to_string())
}

/// Resolve the Flutter SDK using the environment (for tests and internal use).
pub fn resolve_with_env(
    project_root: Option<&Path>,
    settings: &FlutterSettings,
    env: &HashMap<String, String>,
) -> SdkResolution {
    let mut resolution = SdkResolution::default();

    if let Some(root) = project_root {
        if let Some(fvm) = fvm_sdk_path(root, env) {
            match FlutterSdk::from_path(&fvm, SdkSource::Fvm) {
                Some(sdk) => {
                    resolution.sdk = Some(sdk);
                    return resolution;
                }
                None => resolution
                    .skipped
                    .push(format!("FVM SDK at {} is not a valid Flutter SDK", fvm.display())),
            }
        }
    }

    if let Some(configured) = settings.sdk_path.as_ref().filter(|p| !p.as_os_str().is_empty()) {
        match FlutterSdk::from_path(configured, SdkSource::Settings) {
            Some(sdk) => {
                resolution.sdk = Some(sdk);
                return resolution;
            }
            None => resolution
                .skipped
                .push(format!("configured flutter.sdk_path {} is not a valid Flutter SDK", configured.display())),
        }
    }

    if let Some(flutter_root) = env.get("FLUTTER_ROOT").filter(|v| !v.is_empty()) {
        match FlutterSdk::from_path(Path::new(flutter_root), SdkSource::FlutterRoot) {
            Some(sdk) => {
                resolution.sdk = Some(sdk);
                return resolution;
            }
            None => resolution
                .skipped
                .push(format!("FLUTTER_ROOT={flutter_root} is not a valid Flutter SDK")),
        }
    }

    if let Some(path_var) = env.get("PATH") {
        for dir in std::env::split_paths(path_var) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            if let Some(sdk) = find_on_path_entry(&dir) {
                resolution.sdk = Some(sdk);
                return resolution;
            }
        }
    }

    resolution
}

/// Resolve the SDK from the current process environment.
pub fn resolve(project_root: Option<&Path>, settings: &FlutterSettings) -> SdkResolution {
    let env = std::env::vars().collect::<HashMap<_, _>>();
    resolve_with_env(project_root, settings, &env)
}

fn find_on_path_entry(dir: &Path) -> Option<FlutterSdk> {
    let names: &[&str] = if cfg!(windows) {
        &["flutter.bat", "flutter"]
    } else {
        &["flutter"]
    };
    for name in names {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            // `PATH` usually contains `<sdk>/bin`.
            let root = if dir.file_name().is_some_and(|n| n == "bin") {
                dir.parent().unwrap_or(dir).to_path_buf()
            } else {
                dir.to_path_buf()
            };
            if let Some(sdk) = FlutterSdk::from_path(&root, SdkSource::Path) {
                return Some(sdk);
            }
        }
    }
    None
}

fn normalize_sdk_root(path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if path.is_file() {
        // Allow pointing directly at `bin/flutter`.
        let bin = path.parent()?;
        if bin.file_name().is_some_and(|n| n == "bin") {
            return bin.parent().map(Path::to_path_buf);
        }
        return None;
    }
    if !path.is_dir() {
        return None;
    }
    if path.join("bin").is_dir() {
        return Some(path);
    }
    if path.file_name().is_some_and(|n| n == "bin") {
        if let Some(parent) = path.parent() {
            return Some(parent.to_path_buf());
        }
    }
    None
}

fn flutter_binary_in(root: &Path) -> Option<PathBuf> {
    let bin = root.join("bin");
    let candidates: &[&str] = if cfg!(windows) {
        &["flutter.bat", "flutter"]
    } else {
        &["flutter"]
    };
    candidates
        .iter()
        .map(|name| bin.join(name))
        .find(|candidate| candidate.is_file())
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Read the Flutter version pinned by FVM for a project, if any.
pub fn fvm_pinned_version(project_root: &Path) -> Option<String> {
    let candidates = [
        project_root.join(".fvmrc"),
        project_root.join(".fvm").join("fvm_config.json"),
    ];
    for path in candidates {
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(&contents)) else {
            continue;
        };
        for key in ["flutter", "flutterSdkVersion"] {
            if let Some(version) = value.get(key).and_then(|v| v.as_str()) {
                let version = version.trim();
                if !version.is_empty() {
                    return Some(version.to_string());
                }
            }
        }
    }
    None
}

/// Resolve the FVM-managed SDK for a project.
///
/// Checks the `.fvm/flutter_sdk` link first, then resolves the pinned version
/// against common FVM cache locations (`FVM_HOME`, `FVM_CACHE_PATH`, `~/fvm`,
/// `~/.fvm`).
pub fn fvm_sdk_path(project_root: &Path, env: &HashMap<String, String>) -> Option<PathBuf> {
    let linked = project_root.join(".fvm").join("flutter_sdk");
    if linked.join("bin").is_dir() {
        return Some(linked);
    }

    let version = fvm_pinned_version(project_root)?;
    let cache_roots = fvm_cache_roots(env);
    let mut names = vec![version.clone()];
    if let Some((base, channel)) = version.split_once('@') {
        names.push(format!("{base}@{channel}"));
        names.push(base.to_string());
        names.push(channel.to_string());
    }

    for cache_root in &cache_roots {
        // Both `<root>/versions/<version>` and `<root>/<version>` layouts exist
        // depending on how FVM_HOME / FVM_CACHE_PATH is configured.
        for prefix in [cache_root.join("versions"), cache_root.clone()] {
            for name in &names {
                let candidate = prefix.join(name);
                if candidate.join("bin").is_dir() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn fvm_cache_roots(env: &HashMap<String, String>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = env.get("FVM_HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(home));
    }
    if let Some(cache) = env.get("FVM_CACHE_PATH").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(cache));
    }
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    if let Some(home) = home {
        roots.push(home.join("fvm"));
        roots.push(home.join(".fvm"));
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_sdk_at(sdk: &Path) {
        std::fs::create_dir_all(sdk.join("bin")).unwrap();
        let flutter = sdk.join("bin").join("flutter");
        std::fs::write(&flutter, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&flutter, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(sdk.join("bin").join("dart"), "#!/bin/sh\nexit 0\n").unwrap();
    }

    fn fake_sdk(root: &Path) -> PathBuf {
        let sdk = root.join("flutter-sdk");
        make_sdk_at(&sdk);
        sdk
    }

    fn env_of(pairs: &[(&str, &Path)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn validates_sdk_root_bin_and_executable() {
        let dir = tempfile::tempdir().unwrap();
        let root = fake_sdk(dir.path());
        let expected = root.canonicalize().unwrap();

        let from_root = FlutterSdk::from_path(&root, SdkSource::Settings).unwrap();
        assert_eq!(from_root.root, expected);
        assert_eq!(from_root.flutter_bin, expected.join("bin/flutter"));
        assert_eq!(from_root.dart_bin, Some(expected.join("bin/dart")));

        let from_bin = FlutterSdk::from_path(&root.join("bin"), SdkSource::Path).unwrap();
        assert_eq!(from_bin.root, expected);

        let from_exe = FlutterSdk::from_path(&root.join("bin/flutter"), SdkSource::Path).unwrap();
        assert_eq!(from_exe.root, expected);

        assert!(FlutterSdk::from_path(&dir.path().join("nope"), SdkSource::Path).is_none());
    }

    #[test]
    fn resolution_prefers_fvm_then_settings_then_flutter_root_then_path() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let fvm_cache = dir.path().join("fvm-cache");
        let fvm_sdk = fvm_cache.join("versions/3.24.0");
        make_sdk_at(&fvm_sdk);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(".fvmrc"), r#"{"flutter": "3.24.0"}"#).unwrap();

        let settings_sdk = fake_sdk(&dir.path().join("settings"));
        let flutter_root_sdk = fake_sdk(&dir.path().join("root"));
        let path_sdk = fake_sdk(&dir.path().join("path"));
        let mut env = env_of(&[
            ("FVM_CACHE_PATH", &fvm_cache),
            ("FLUTTER_ROOT", &flutter_root_sdk),
            ("PATH", &path_sdk.join("bin")),
        ]);
        let mut settings = FlutterSettings::default();
        settings.sdk_path = Some(settings_sdk.clone());

        // 1. FVM wins.
        let resolution = resolve_with_env(Some(&project), &settings, &env);
        let sdk = resolution.sdk.unwrap();
        assert_eq!(sdk.source, SdkSource::Fvm);
        assert_eq!(sdk.root, fvm_sdk.canonicalize().unwrap());

        // 2. Without FVM config, settings win.
        std::fs::remove_file(project.join(".fvmrc")).unwrap();
        let resolution = resolve_with_env(Some(&project), &settings, &env);
        assert_eq!(resolution.sdk.unwrap().source, SdkSource::Settings);

        // 3. Invalid settings path falls back to FLUTTER_ROOT.
        settings.sdk_path = Some(dir.path().join("missing"));
        let resolution = resolve_with_env(Some(&project), &settings, &env);
        assert_eq!(resolution.sdk.as_ref().unwrap().source, SdkSource::FlutterRoot);
        assert_eq!(resolution.skipped.len(), 1);

        // 4. Without FLUTTER_ROOT, PATH is used.
        env.remove("FLUTTER_ROOT");
        let resolution = resolve_with_env(Some(&project), &settings, &env);
        assert_eq!(resolution.sdk.unwrap().source, SdkSource::Path);
    }

    #[test]
    fn fvm_link_takes_precedence_over_pinned_version() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let linked_sdk = fake_sdk(&dir.path().join("linked"));
        std::fs::create_dir_all(project.join(".fvm")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&linked_sdk, project.join(".fvm/flutter_sdk")).unwrap();
        std::fs::write(project.join(".fvmrc"), r#"{"flutter": "9.9.9"}"#).unwrap();
        let env = HashMap::new();
        let path = fvm_sdk_path(&project, &env).unwrap();
        assert_eq!(path, project.join(".fvm/flutter_sdk"));
    }

    #[test]
    fn reads_fvm_config_from_legacy_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".fvm")).unwrap();
        std::fs::write(
            root.join(".fvm/fvm_config.json"),
            "{\n // legacy\n \"flutterSdkVersion\": \"3.19.6\",\n}",
        )
        .unwrap();
        assert_eq!(fvm_pinned_version(root).as_deref(), Some("3.19.6"));
    }

    #[test]
    fn parses_version_machine_output() {
        let version = FlutterVersion::parse(
            r#"{
              "frameworkVersion": "3.50.2",
              "channel": "stable",
              "repositoryUrl": "https://github.com/flutter/flutter.git",
              "frameworkRevision": "7ba05ddf9b7af365a5d690bd7c42718d74a17a75",
              "frameworkCommitDate": "2026-12-04 15:16:04 -0800",
              "engineRevision": "243fd893673d44defeb76ee3f6d310a5f386b419",
              "dartSdkVersion": "3.14.2",
              "devToolsVersion": "2.61.0",
              "flutterVersion": "3.50.2",
              "flutterRoot": "/home/ahmed/flutter"
            }"#,
        )
        .unwrap();
        assert_eq!(version.framework_version, "3.50.2");
        assert_eq!(version.channel, "stable");
        assert_eq!(version.dart_sdk_version, "3.14.2");
        assert_eq!(version.dev_tools_version.as_deref(), Some("2.61.0"));
        assert_eq!(version.flutter_root.as_deref(), Some(Path::new("/home/ahmed/flutter")));
        assert_eq!(version.summary(), "Flutter 3.50.2 (stable)");
    }

    #[test]
    fn parses_version_from_noisy_output() {
        let version = FlutterVersion::parse(
            "Building flutter tool...\n{\"frameworkVersion\":\"3.24.0\",\"channel\":\"beta\",\"dartSdkVersion\":\"3.5.0\"}\n",
        )
        .unwrap();
        assert_eq!(version.framework_version, "3.24.0");
        assert_eq!(version.channel, "beta");
        assert!(FlutterVersion::parse("not json").is_err());
        assert!(FlutterVersion::parse("{}").is_err());
    }
}

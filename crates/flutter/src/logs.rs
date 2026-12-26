//! Flutter process output parsing: log lines, Dart stack traces and package
//! URI resolution (`.dart_tool/package_config.json`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
    Daemon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackFrame {
    /// Zero-based frame index from the `#N` prefix.
    pub index: usize,
    /// Enclosing function/member name, e.g. `_HomePageState.build`.
    pub member: Option<String>,
    /// URI as printed by Dart, e.g. `package:app/main.dart` or `dart:core`.
    pub uri: String,
    pub line: u32,
    pub column: Option<u32>,
    /// Package name for `package:` URIs.
    pub package: Option<String>,
    /// Absolute file path when it can be resolved locally.
    pub path: Option<PathBuf>,
    /// `dart:`, `dart:ui`, `dart:async`, etc.
    pub is_core: bool,
    /// The original line, preserved for diagnostics.
    pub raw: String,
}

impl StackFrame {
    pub fn location(&self) -> String {
        match self.column {
            Some(column) => format!("{}:{}:{}", self.uri, self.line, column),
            None => format!("{}:{}", self.uri, self.line),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub stream: LogStream,
    pub level: LogLevel,
    pub message: String,
    pub frames: Vec<StackFrame>,
}

impl LogEntry {
    pub fn is_error(&self) -> bool {
        self.level == LogLevel::Error
    }

    pub fn summary(&self) -> String {
        self.message
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string()
    }
}

/// `.dart_tool/package_config.json` mapping from package names to root URIs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageConfig {
    packages: HashMap<String, PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum PackageConfigError {
    #[error("failed to read package config: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid package config: {0}")]
    Json(#[from] serde_json::Error),
    #[error("package config is missing the packages array")]
    MissingPackages,
}

impl PackageConfig {
    /// Load `<project_root>/.dart_tool/package_config.json`.
    pub fn load(project_root: &Path) -> Result<Self, PackageConfigError> {
        let path = project_root
            .join(".dart_tool")
            .join("package_config.json");
        let contents = std::fs::read_to_string(path)?;
        Self::parse_at(&contents, &project_root.join(".dart_tool"))
    }

    /// Parse a package config whose relative URIs are based at `config_dir`
    /// (`<project>/.dart_tool` for the standard file).
    pub fn parse_at(json: &str, config_dir: &Path) -> Result<Self, PackageConfigError> {
        let value: Value = serde_json::from_str(json)?;
        let packages = value
            .get("packages")
            .and_then(Value::as_array)
            .ok_or(PackageConfigError::MissingPackages)?;

        let mut map = HashMap::new();
        for package in packages {
            let Some(name) = package.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(root_uri) = package.get("rootUri").and_then(Value::as_str) else {
                continue;
            };
            let Some(mut root) = resolve_uri(root_uri, config_dir) else {
                continue;
            };
            if let Some(package_uri) = package.get("packageUri").and_then(Value::as_str) {
                if !package_uri.is_empty() {
                    let package_path = resolve_uri(package_uri, &root).unwrap_or(package_uri.into());
                    root = package_path;
                }
            }
            map.insert(name.to_string(), root);
        }
        Ok(Self { packages: map })
    }

    /// Directory that contains package `name`'s library sources.
    pub fn package_dir(&self, name: &str) -> Option<&Path> {
        self.packages.get(name).map(PathBuf::as_path)
    }

    /// Resolve a Dart `package:` or `file:` URI to a local path.
    pub fn resolve(&self, uri: &str) -> Option<PathBuf> {
        if let Some(rest) = uri.strip_prefix("package:") {
            let (name, relative) = rest.split_once('/')?;
            let dir = self.packages.get(name)?;
            Some(dir.join(relative))
        } else if uri.starts_with("file:") {
            resolve_uri(uri, Path::new(""))
        } else {
            None
        }
    }
}

fn resolve_uri(uri: &str, base_dir: &Path) -> Option<PathBuf> {
    if let Some(rest) = uri.strip_prefix("file://") {
        let url = url::Url::parse(&format!("file://{rest}")).ok()?;
        return url.to_file_path().ok().map(|p| normalize_lexical(&p));
    }
    if uri.starts_with("file:") {
        let url = url::Url::parse(uri).ok()?;
        return url.to_file_path().ok().map(|p| normalize_lexical(&p));
    }
    // Other URI schemes (`dart:async/...`, `package:...`) do not name local
    // files directly.
    if let Some((scheme, _)) = uri.split_once(':') {
        if !scheme.is_empty() && !scheme.contains('/') {
            return None;
        }
    }
    let path = PathBuf::from(uri);
    if path.is_absolute() {
        Some(normalize_lexical(&path))
    } else if base_dir.as_os_str().is_empty() {
        Some(normalize_lexical(&path))
    } else {
        Some(normalize_lexical(&base_dir.join(path)))
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let at_root = matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir) | Some(Component::Prefix(_))
                );
                if !at_root && !out.pop() {
                    out.push("..");
                } else if at_root && !matches!(out.components().next_back(), Some(Component::RootDir)) {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

static FRAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^#(?P<index>[0-9]+)[ \t]+(?:(?P<member>.+?)[ \t]+\()?(?P<uri>[^ \t()]+?):(?P<line>[0-9]+)(?::(?P<column>[0-9]+))?\)?[ \t]*$",
    )
    .expect("valid stack frame regex")
});

static ANSI_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("valid ansi regex"));

/// Remove ANSI SGR/cursor sequences from process output.
pub fn strip_ansi(input: &str) -> String {
    ANSI_RE.replace_all(input, "").into_owned()
}

/// Parse Dart VM stack trace lines from arbitrary text.
///
/// Non-frame lines (including `<asynchronous suspension>`) are ignored.
pub fn parse_stack_trace(text: &str) -> Vec<StackFrame> {
    let mut frames = Vec::new();
    for line in text.lines() {
        let line = strip_ansi(line);
        let trimmed = line.trim();
        let Some(caps) = FRAME_RE.captures(trimmed) else {
            continue;
        };
        let index = caps
            .name("index")
            .and_then(|m| m.as_str().parse::<usize>().ok())
            .unwrap_or(frames.len());
        let uri = caps.name("uri").map(|m| m.as_str().to_string()).unwrap_or_default();
        let Some(line_number) = caps.name("line").and_then(|m| m.as_str().parse::<u32>().ok()) else {
            continue;
        };
        let column = caps.name("column").and_then(|m| m.as_str().parse::<u32>().ok());
        let member = caps.name("member").map(|m| m.as_str().to_string());
        let package = uri
            .strip_prefix("package:")
            .and_then(|rest| rest.split_once('/'))
            .map(|(name, _)| name.to_string());
        let is_core = uri.starts_with("dart:");
        frames.push(StackFrame {
            index,
            member,
            uri,
            line: line_number,
            column,
            package,
            path: None,
            is_core,
            raw: trimmed.to_string(),
        });
    }
    frames
}

/// Parse a stack trace and resolve frames against the project package config
/// (falling back to `lib/` for the project's own package).
pub fn parse_stack_trace_resolved(
    text: &str,
    package_config: Option<&PackageConfig>,
    project_root: Option<&Path>,
) -> Vec<StackFrame> {
    let mut frames = parse_stack_trace(text);
    for frame in &mut frames {
        frame.path = resolve_frame_path(frame, package_config, project_root);
    }
    frames
}

/// Resolve one frame to a local file, if possible.
pub fn resolve_frame_path(
    frame: &StackFrame,
    package_config: Option<&PackageConfig>,
    project_root: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(config) = package_config {
        if let Some(path) = config.resolve(&frame.uri) {
            return Some(path);
        }
    }
    if let Some(rest) = frame.uri.strip_prefix("package:") {
        let (_, relative) = rest.split_once('/')?;
        // Without a package config we cannot resolve dependencies, but the
        // project's own `lib/` layout is a safe and common fallback.
        if let Some(root) = project_root {
            let candidate = root.join("lib").join(relative);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        return None;
    }
    resolve_uri(&frame.uri, Path::new(""))
}

/// Classify a raw output line into a log level.
pub fn classify_line(message: &str) -> LogLevel {
    let trimmed = message.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains("EXCEPTION CAUGHT BY")
        || lower.starts_with("e/flutter")
        || lower.starts_with("error:")
        || lower.starts_with("unhandled exception")
        || lower.contains("error: ")
    {
        LogLevel::Error
    } else if lower.starts_with("w/flutter") || lower.starts_with("warning:") || lower.contains("warning: ") {
        LogLevel::Warning
    } else {
        LogLevel::Info
    }
}

/// Build a log entry from raw process output.
pub fn entry_from_output(
    text: &str,
    stream: LogStream,
    package_config: Option<&PackageConfig>,
    project_root: Option<&Path>,
) -> LogEntry {
    let clean = strip_ansi(text);
    let frames = parse_stack_trace_resolved(&clean, package_config, project_root);
    let level = if stream == LogStream::Stderr {
        classify_line(&clean)
    } else {
        classify_line(&clean)
    };
    LogEntry {
        stream,
        level,
        message: clean.trim_end_matches(['\r', '\n']).to_string(),
        frames,
    }
}

/// Parse the `params` object of an `app.log` daemon event.
pub fn entry_from_app_log(
    params: &Value,
    package_config: Option<&PackageConfig>,
    project_root: Option<&Path>,
) -> Option<LogEntry> {
    let log = params.get("log").and_then(Value::as_str)?;
    let is_error = params.get("error").and_then(Value::as_bool).unwrap_or(false);
    let clean = strip_ansi(log);
    let frames = parse_stack_trace_resolved(&clean, package_config, project_root);
    let level = if is_error {
        LogLevel::Error
    } else {
        classify_line(&clean)
    };
    Some(LogEntry {
        stream: LogStream::Daemon,
        level,
        message: clean.trim_end_matches(['\r', '\n']).to_string(),
        frames,
    })
}

/// Bounded buffer of recent log entries.
#[derive(Debug, Clone)]
pub struct LogBuffer {
    entries: VecDeque<LogEntry>,
    capacity: usize,
    dropped: u64,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity.min(4096)),
            capacity: capacity.max(1),
            dropped: 0,
        }
    }

    pub fn push(&mut self, entry: LogEntry) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
            self.dropped += 1;
        }
        self.entries.push_back(entry);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &LogEntry> {
        self.entries.iter()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.dropped = 0;
    }

    pub fn latest_error(&self) -> Option<&LogEntry> {
        self.entries.iter().rev().find(|entry| entry.is_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACE: &str = r#"══╡ EXCEPTION CAUGHT BY WIDGETS LIBRARY ╞════════════════════════════════════════════════════
The following assertion was thrown building MyApp:
A RenderFlex overflowed by 42 pixels on the right.
When the exception was thrown, this was the stack:
#0      RenderFlex.performLayout (package:flutter/src/rendering/flex.dart:1234:12)
#1      RenderObject.layout.<anonymous closure> (package:flutter/src/rendering/object.dart:2800:7)
#2      _MyHomePageState.build (package:icarus/home_page.dart:45:16)
#3      Future._propagateToListeners (dart:async/future_impl.dart:901:9)
#4      Object.noSuchMethod (dart:core-patch/object_patch.dart:38:5)
<asynchronous suspension>
#5      main (file:///work/icarus/lib/main.dart:10:3)
"#;

    fn package_config() -> PackageConfig {
        PackageConfig::parse_at(
            r#"{
              "configVersion": 2,
              "packages": [
                {"name": "icarus", "rootUri": "../", "packageUri": "lib/"},
                {"name": "flutter", "rootUri": "file:///home/ahmed/flutter/packages/flutter", "packageUri": "lib/"}
              ]
            }"#,
            Path::new("/work/icarus/.dart_tool"),
        )
        .unwrap()
    }

    #[test]
    fn parses_dart_stack_frames() {
        let frames = parse_stack_trace(TRACE);
        assert_eq!(frames.len(), 6);
        assert_eq!(frames[0].index, 0);
        assert_eq!(frames[0].member.as_deref(), Some("RenderFlex.performLayout"));
        assert_eq!(frames[0].package.as_deref(), Some("flutter"));
        assert_eq!(frames[0].line, 1234);
        assert_eq!(frames[0].column, Some(12));
        assert!(frames[2].member.as_deref().unwrap().starts_with("_MyHomePageState.build"));
        assert_eq!(frames[2].uri, "package:icarus/home_page.dart");
        assert!(frames[3].is_core);
        assert_eq!(frames[3].uri, "dart:async/future_impl.dart");
        assert_eq!(frames[4].package, None);
        assert!(frames[4].is_core);
        assert_eq!(frames[5].uri, "file:///work/icarus/lib/main.dart");
        assert_eq!(frames[5].member.as_deref(), Some("main"));
    }

    #[test]
    fn resolves_package_and_file_uris() {
        let config = package_config();
        let frames = parse_stack_trace_resolved(
            TRACE,
            Some(&config),
            Some(Path::new("/work/icarus")),
        );
        assert_eq!(
            frames[0].path.as_deref(),
            Some(Path::new("/home/ahmed/flutter/packages/flutter/lib/src/rendering/flex.dart"))
        );
        assert_eq!(
            frames[2].path.as_deref(),
            Some(Path::new("/work/icarus/lib/home_page.dart"))
        );
        assert_eq!(frames[3].path, None);
        assert_eq!(
            frames[5].path.as_deref(),
            Some(Path::new("/work/icarus/lib/main.dart"))
        );
    }

    #[test]
    fn falls_back_to_project_lib_without_package_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("lib")).unwrap();
        std::fs::write(dir.path().join("lib/home_page.dart"), "").unwrap();
        let frames = parse_stack_trace_resolved(
            "#0      _MyHomePageState.build (package:icarus/home_page.dart:45:16)",
            None,
            Some(dir.path()),
        );
        assert_eq!(
            frames[0].path.as_deref(),
            Some(dir.path().join("lib/home_page.dart").as_path())
        );
    }

    #[test]
    fn strips_ansi_and_classifies_output() {
        assert_eq!(strip_ansi("\x1b[31mError: boom\x1b[0m"), "Error: boom");
        assert_eq!(classify_line("══╡ EXCEPTION CAUGHT BY WIDGETS LIBRARY ╞══"), LogLevel::Error);
        assert_eq!(classify_line("W/Flutter ( 123): warning: deprecated"), LogLevel::Warning);
        assert_eq!(classify_line("Launching lib/main.dart on Linux..."), LogLevel::Info);
    }

    #[test]
    fn parses_app_log_events() {
        let params = serde_json::json!({
            "appId": "abc",
            "log": TRACE,
            "error": true
        });
        let entry = entry_from_app_log(&params, Some(&package_config()), None).unwrap();
        assert_eq!(entry.stream, LogStream::Daemon);
        assert_eq!(entry.level, LogLevel::Error);
        assert_eq!(entry.frames.len(), 6);
        assert!(entry.summary().starts_with("══╡ EXCEPTION CAUGHT BY"));

        let info = entry_from_app_log(
            &serde_json::json!({"appId": "abc", "log": "Flutter run key commands."}),
            None,
            None,
        )
        .unwrap();
        assert_eq!(info.level, LogLevel::Info);
        assert!(info.frames.is_empty());
        assert!(entry_from_app_log(&serde_json::json!({"appId": "abc"}), None, None).is_none());
    }

    #[test]
    fn log_buffer_is_bounded() {
        let mut buffer = LogBuffer::new(2);
        for i in 0..3 {
            buffer.push(entry_from_output(&format!("line {i}"), LogStream::Stdout, None, None));
        }
        assert_eq!(buffer.len(), 2);
        assert_eq!(buffer.dropped(), 1);
        assert_eq!(buffer.iter().next().unwrap().message, "line 1");
        assert_eq!(buffer.iter().last().unwrap().message, "line 2");
    }

    #[test]
    fn loads_package_config_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".dart_tool")).unwrap();
        std::fs::write(
            dir.path().join(".dart_tool/package_config.json"),
            r#"{"configVersion":2,"packages":[{"name":"app","rootUri":"../","packageUri":"lib/"}]}"#,
        )
        .unwrap();
        let config = PackageConfig::load(dir.path()).unwrap();
        assert_eq!(
            config.resolve("package:app/src/x.dart").as_deref(),
            Some(dir.path().join("lib/src/x.dart").as_path())
        );
    }
}

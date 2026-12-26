//! `flutter doctor` integration: command construction, text-output parsing and
//! background execution.
//!
//! Flutter has no machine-readable doctor output (`flutter doctor --machine`
//! is rejected by the tool), so the human-readable `flutter doctor -v` report
//! is parsed into structured [`DoctorSection`]s. Parsing is tolerant: unknown
//! lines are retained as notes or section details instead of failing.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::process::{CommandSpec, run_capture};
use crate::sdk::FlutterSdk;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    Ok,
    Warning,
    Error,
    Unknown,
}

impl DoctorStatus {
    pub fn from_marker(marker: &str) -> Self {
        match marker.trim() {
            "✓" | "√" | "✔" => Self::Ok,
            "!" | "⚠" => Self::Warning,
            "✗" | "×" | "x" | "X" => Self::Error,
            _ => Self::Unknown,
        }
    }

    pub fn is_problem(self) -> bool {
        matches!(self, Self::Warning | Self::Error)
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Warning => "!",
            Self::Error => "✗",
            Self::Unknown => "?",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorSection {
    pub status: DoctorStatus,
    /// Category name, e.g. `Flutter`, `Android toolchain`, `Linux toolchain`.
    pub title: String,
    /// Text following the title on the header line (parenthesised summary).
    pub summary: Option<String>,
    /// Number of milliseconds reported in `[...ms]`, when present.
    pub duration_ms: Option<u64>,
    /// Indented detail lines (`• ...`, `! ...`, continuation lines, sub-bullets).
    pub details: Vec<String>,
}

impl DoctorSection {
    pub fn is_problem(&self) -> bool {
        self.status.is_problem()
    }

    /// One-line description suitable for a toast or quick-fix list.
    pub fn display(&self) -> String {
        match &self.summary {
            Some(summary) if !summary.is_empty() => {
                format!("[{}] {} — {}", self.status.symbol(), self.title, summary)
            }
            _ => format!("[{}] {}", self.status.symbol(), self.title),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DoctorReport {
    pub sections: Vec<DoctorSection>,
    /// Trailing non-section lines such as `! Doctor found issues in 1 category.`
    pub notes: Vec<String>,
    pub exit_code: Option<i32>,
}

impl DoctorReport {
    pub fn problems(&self) -> Vec<&DoctorSection> {
        self.sections.iter().filter(|s| s.is_problem()).collect()
    }

    pub fn has_problems(&self) -> bool {
        !self.problems().is_empty()
    }

    pub fn section(&self, title: &str) -> Option<&DoctorSection> {
        self.sections
            .iter()
            .find(|section| section.title.eq_ignore_ascii_case(title))
    }

    pub fn summary(&self) -> String {
        let problems = self.problems();
        if problems.is_empty() {
            if self.sections.is_empty() {
                "Flutter doctor returned no sections".into()
            } else {
                format!("Flutter doctor: all {} checks passed", self.sections.len())
            }
        } else {
            let names: Vec<&str> = problems.iter().map(|s| s.title.as_str()).collect();
            format!(
                "Flutter doctor: {} issue{} in {}",
                problems.len(),
                if problems.len() == 1 { "" } else { "s" },
                names.join(", ")
            )
        }
    }
}

/// Build the `flutter doctor -v` command.
pub fn doctor_command(sdk: &FlutterSdk, cwd: Option<&Path>) -> CommandSpec {
    let mut spec = CommandSpec::new(&sdk.flutter_bin)
        .arg("doctor")
        .arg("-v")
        .env("FLUTTER_ROOT", sdk.root.to_string_lossy().into_owned());
    let mut path_entries = vec![sdk.root.join("bin")];
    if let Some(existing) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(path_entries) {
        spec = spec.env("PATH", joined.to_string_lossy().into_owned());
    }
    if let Some(cwd) = cwd {
        spec = spec.cwd(cwd);
    }
    spec
}

/// Run `flutter doctor -v` and parse the report.
///
/// A non-zero exit code is preserved in the report; it is not an I/O error.
pub fn run_doctor(sdk: &FlutterSdk, cwd: Option<&Path>) -> std::io::Result<DoctorReport> {
    let output = run_capture(&doctor_command(sdk, cwd))?;
    let combined = if output.stdout.trim().is_empty() && !output.stderr.trim().is_empty() {
        output.stderr.clone()
    } else {
        output.stdout.clone()
    };
    let mut report = parse_doctor_output(&combined);
    report.exit_code = output.code();
    Ok(report)
}

/// Parse the text emitted by `flutter doctor [-v]`.
pub fn parse_doctor_output(text: &str) -> DoctorReport {
    let mut report = DoctorReport::default();
    let mut current: Option<DoctorSection> = None;

    let flush = |section: &mut Option<DoctorSection>, report: &mut DoctorReport| {
        if let Some(section) = section.take() {
            report.sections.push(section);
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some((marker, rest)) = parse_header_marker(trimmed) {
            flush(&mut current, &mut report);
            let (rest, duration_ms) = split_duration(rest);
            let (title, summary) = split_title_summary(rest.trim());
            current = Some(DoctorSection {
                status: DoctorStatus::from_marker(marker),
                title,
                summary,
                duration_ms,
                details: Vec::new(),
            });
            continue;
        }

        // Trailing footer emitted by `flutter doctor`: `! Doctor found issues
        // in N categories.`
        if let Some(note) = trimmed.strip_prefix("! Doctor found") {
            report
                .notes
                .push(format!("Doctor found{}", note));
            continue;
        }
        if trimmed.starts_with("Doctor found issues") {
            report.notes.push(trimmed.to_string());
            continue;
        }

        if let Some(section) = current.as_mut() {
            // Detail lines are indented; the first indentation level is
            // normally four spaces (`    • text` or `    ! text`).
            if line.starts_with(' ') || line.starts_with('\t') {
                section.details.push(trim_detail(line));
            } else {
                // A non-indented, non-header line ends the section.
                section.details.push(trimmed.to_string());
            }
        } else {
            report.notes.push(trimmed.to_string());
        }
    }
    flush(&mut current, &mut report);

    report
}

/// Recognise `[✓] Title ...` header lines. Returns `(marker, rest)`.
fn parse_header_marker(trimmed: &str) -> Option<(&str, &str)> {
    let inner = trimmed.strip_prefix('[')?;
    let (marker, rest) = inner.split_once(']')?;
    let marker = marker.trim();
    if marker.is_empty() || marker.chars().count() > 2 {
        return None;
    }
    // Markers are the doctor status symbols; unknown symbols are kept so a
    // new marker variant still produces a section.
    if marker.chars().count() > 2 {
        return None;
    }
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    Some((marker, rest))
}

/// Split a trailing `[98ms]` / `[4.5s]` duration from a header.
fn split_duration(rest: &str) -> (&str, Option<u64>) {
    let trimmed = rest.trim_end();
    let Some(open) = trimmed.rfind('[') else {
        return (trimmed, None);
    };
    let Some(close) = trimmed[open..].find(']') else {
        return (trimmed, None);
    };
    let inside = trimmed[open + 1..open + close].trim();
    let duration = inside
        .strip_suffix("ms")
        .and_then(|n| n.trim().parse::<f64>().ok())
        .map(|ms| ms.round() as u64)
        .or_else(|| {
            inside
                .strip_suffix('s')
                .and_then(|n| n.trim().parse::<f64>().ok())
                .map(|s| (s * 1000.0).round() as u64)
        })
        .or_else(|| {
            inside
                .strip_suffix('m')
                .and_then(|n| n.trim().parse::<f64>().ok())
                .map(|m| (m * 60_000.0).round() as u64)
        });
    match duration {
        Some(ms) => (trimmed[..open].trim_end(), Some(ms)),
        None => (trimmed, None),
    }
}

/// Split `Linux toolchain - develop for Linux desktop` or
/// `Flutter (Channel stable, 3.50.2, on Linux)` into `(title, summary)`.
fn split_title_summary(text: &str) -> (String, Option<String>) {
    let text = text.trim();
    // Prefer the parenthesised summary when the title is a known short
    // category name (`Flutter (...)`).
    let title_end = text.find(" (").into_iter().chain(text.find(" - ")).min();
    let Some(index) = title_end else {
        return (text.to_string(), None);
    };
    let title = text[..index].trim().to_string();
    let rest = text[index..].trim();
    let summary = if let Some(stripped) = rest.strip_prefix('(') {
        stripped
            .strip_suffix(')')
            .unwrap_or(stripped)
            .trim()
            .to_string()
    } else if let Some(stripped) = rest.strip_prefix('-') {
        let description = stripped.trim();
        // Prefer a trailing parenthesised detail (for example
        // `Chrome - develop for the web (Cannot find Chrome executable ...)`).
        if description.ends_with(')') {
            if let Some(open) = description.rfind(" (") {
                description[open + 2..description.len() - 1]
                    .trim()
                    .to_string()
            } else {
                description.to_string()
            }
        } else {
            description.to_string()
        }
    } else {
        rest.trim_matches(['(', ')']).trim().to_string()
    };
    let summary = (!summary.is_empty()).then_some(summary);
    (title, summary)
}

fn trim_detail(line: &str) -> String {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix('•') {
        rest.trim().to_string()
    } else if let Some(rest) = trimmed.strip_prefix('!') {
        rest.trim().to_string()
    } else if let Some(rest) = trimmed.strip_prefix("- ") {
        format!("- {}", rest.trim())
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
[✓] Flutter (Channel stable, 3.50.2, on Linux Mint 27 7.0.0, locale C.UTF-8) [98ms]
    • Flutter version 3.50.2 on channel stable at /home/ahmed/flutter
    • Upstream repository https://github.com/flutter/flutter.git
    • Framework revision 7ba05ddf9b (3 weeks ago)
[!] Android toolchain - develop for Android devices (Android SDK version 36.1.0) [4.5s]
    • Android SDK at /home/ahmed/Android/SDK
    • Emulator version unknown
    ! Multiple adb binaries found. This can cause conflicts
        - /home/ahmed/Android/SDK/platform-tools/adb
        - /usr/lib/android-sdk/platform-tools/adb
[✗] Chrome - develop for the web (Cannot find Chrome executable at google-chrome) [95ms]
    ! Cannot find Chrome. Try setting CHROME_EXECUTABLE to a Chrome executable.
[✓] Linux toolchain - develop for Linux desktop [578ms]
    • cmake version 4.2.3
[✓] Connected device (1 available) [201ms]
    • Linux (desktop) • linux • linux-x64 • Linux Mint 27
! Doctor found issues in 1 category.
";

    #[test]
    fn parses_doctor_sections_and_details() {
        let report = parse_doctor_output(SAMPLE);
        assert_eq!(report.sections.len(), 5);

        let flutter = report.section("Flutter").unwrap();
        assert_eq!(flutter.status, DoctorStatus::Ok);
        assert_eq!(
            flutter.summary.as_deref(),
            Some("Channel stable, 3.50.2, on Linux Mint 27 7.0.0, locale C.UTF-8")
        );
        assert_eq!(flutter.duration_ms, Some(98));
        assert_eq!(flutter.details.len(), 3);
        assert_eq!(flutter.details[0], "Flutter version 3.50.2 on channel stable at /home/ahmed/flutter");

        let android = report.section("Android toolchain").unwrap();
        assert_eq!(android.status, DoctorStatus::Warning);
        assert_eq!(android.duration_ms, Some(4500));
        assert!(android.summary.as_deref().unwrap().contains("Android SDK version 36.1.0"));
        assert!(android.details.iter().any(|d| d == "Multiple adb binaries found. This can cause conflicts"));
        assert!(android.details.iter().any(|d| d.starts_with("- /usr/lib/android-sdk")));

        let chrome = report.section("Chrome").unwrap();
        assert_eq!(chrome.status, DoctorStatus::Error);
        assert!(chrome.is_problem());

        let linux = report.section("Linux toolchain").unwrap();
        assert_eq!(linux.status, DoctorStatus::Ok);
        assert_eq!(linux.summary.as_deref(), Some("develop for Linux desktop"));

        assert_eq!(report.problems().len(), 2);
        assert!(report.has_problems());
        assert_eq!(report.notes, vec!["Doctor found issues in 1 category."]);
        assert_eq!(
            report.summary(),
            "Flutter doctor: 2 issues in Android toolchain, Chrome"
        );
        assert_eq!(
            chrome.display(),
            "[✗] Chrome — Cannot find Chrome executable at google-chrome"
        );
    }

    #[test]
    fn clean_report_has_no_problems() {
        let report = parse_doctor_output(
            "[✓] Flutter (Channel stable, 3.50.2) [88ms]\n    • Dart 3.14.2\n[✓] Linux toolchain - develop for Linux desktop\n",
        );
        assert!(!report.has_problems());
        assert_eq!(report.summary(), "Flutter doctor: all 2 checks passed");
        assert_eq!(
            report.section("linux toolchain").unwrap().summary.as_deref(),
            Some("develop for Linux desktop")
        );
    }

    #[test]
    fn handles_empty_and_unstructured_output() {
        let report = parse_doctor_output("Something went wrong before doctor ran\n");
        assert!(report.sections.is_empty());
        assert_eq!(
            report.notes,
            vec!["Something went wrong before doctor ran"]
        );
        assert_eq!(report.summary(), "Flutter doctor returned no sections");

        let empty = parse_doctor_output("");
        assert!(empty.sections.is_empty());
        assert!(empty.notes.is_empty());
    }

    #[test]
    fn parses_status_markers_and_durations() {
        assert_eq!(DoctorStatus::from_marker("✓"), DoctorStatus::Ok);
        assert_eq!(DoctorStatus::from_marker("!"), DoctorStatus::Warning);
        assert_eq!(DoctorStatus::from_marker("✗"), DoctorStatus::Error);
        assert_eq!(DoctorStatus::from_marker("?"), DoctorStatus::Unknown);
        assert_eq!(split_duration("Check [98ms]"), ("Check", Some(98)));
        assert_eq!(split_duration("Check [4.5s]"), ("Check", Some(4500)));
        assert_eq!(split_duration("Check [1m]"), ("Check", Some(60_000)));
        assert_eq!(split_duration("Check [n/a]"), ("Check [n/a]", None));
        assert_eq!(split_duration("Check"), ("Check", None));
    }

    #[test]
    fn builds_doctor_command() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("flutter");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/flutter"), "#!/bin/sh\n").unwrap();
        let sdk = FlutterSdk::from_path(&root, crate::sdk::SdkSource::Settings).unwrap();
        let spec = doctor_command(&sdk, Some(dir.path()));
        assert_eq!(spec.program, sdk.flutter_bin);
        assert_eq!(spec.args, vec!["doctor", "-v"]);
        assert_eq!(spec.cwd.as_deref(), Some(dir.path()));
    }
}

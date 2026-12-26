//! Flutter project detection from `pubspec.yaml`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_yaml::Value;

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid YAML in {path}: {source}")]
    Yaml {
        path: PathBuf,
        #[source]
        source: serde_yaml::Error,
    },
    #[error("{path} does not contain a valid pubspec mapping")]
    InvalidPubspec { path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlutterProject {
    pub root: PathBuf,
    pub pubspec_path: PathBuf,
    pub name: String,
    pub description: Option<String>,
    /// The `environment.sdk` constraint verbatim.
    pub environment_sdk: Option<String>,
    pub uses_material_design: bool,
    /// `dependencies`/`dev_dependencies` contains `flutter: sdk: flutter`.
    pub flutter_dependency: bool,
    pub flutter_plugin: bool,
    pub assets: Vec<String>,
    pub fonts: Vec<String>,
    /// Target platforms declared by folders (`android`, `ios`, `linux`,
    /// `macos`, `web`, `windows`) or plugin platform metadata.
    pub platforms: Vec<String>,
    pub main_dart: Option<PathBuf>,
}

impl FlutterProject {
    /// Load `pubspec.yaml` at `path` (either the project directory or the
    /// pubspec file itself).
    ///
    /// Returns `Ok(None)` when the pubspec is valid YAML but not a Flutter
    /// project (for example a pure Dart package or CLI).
    pub fn detect(path: &Path) -> Result<Option<Self>, ProjectError> {
        let (root, pubspec_path) = if path.file_name().is_some_and(|n| n == "pubspec.yaml") {
            let root = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            (root, path.to_path_buf())
        } else {
            (path.to_path_buf(), path.join("pubspec.yaml"))
        };

        if !pubspec_path.is_file() {
            return Ok(None);
        }

        let contents = std::fs::read_to_string(&pubspec_path).map_err(|source| ProjectError::Io {
            path: pubspec_path.clone(),
            source,
        })?;

        let Some(mut project) = parse_pubspec(&contents).map_err(|err| match err {
            ProjectError::InvalidPubspec { .. } => ProjectError::InvalidPubspec {
                path: pubspec_path.clone(),
            },
            ProjectError::Yaml { source, .. } => ProjectError::Yaml {
                path: pubspec_path.clone(),
                source,
            },
            other => other,
        })?
        else {
            return Ok(None);
        };

        project.root = root.clone();
        project.pubspec_path = pubspec_path;
        let main_dart = root.join("lib").join("main.dart");
        if main_dart.is_file() {
            project.main_dart = Some(main_dart);
        }

        for platform in PLATFORM_DIRS {
            let declared = project.platforms.iter().any(|p| p == platform);
            if !declared && root.join(platform).is_dir() {
                project.platforms.push((*platform).to_string());
            }
        }

        Ok(Some(project))
    }

    /// Walk from `start` (file or directory) towards the filesystem root and
    /// return the first Flutter project found.
    pub fn find_root(start: &Path) -> Option<Self> {
        let mut current = if start.is_file() {
            start.parent()?.to_path_buf()
        } else {
            start.to_path_buf()
        };
        loop {
            if let Ok(Some(project)) = Self::detect(&current) {
                return Some(project);
            }
            if !current.pop() {
                return None;
            }
        }
    }

    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "Flutter".into())
        } else {
            self.name.clone()
        }
    }
}

const PLATFORM_DIRS: &[&str] = &["android", "ios", "linux", "macos", "web", "windows"];

/// Parse pubspec contents into project metadata.
///
/// Returns `Ok(None)` if the document is valid YAML but not a Flutter project.
pub fn parse_pubspec(contents: &str) -> Result<Option<FlutterProject>, ProjectError> {
    let value: Value = serde_yaml::from_str(contents).map_err(|source| ProjectError::Yaml {
        path: PathBuf::from("pubspec.yaml"),
        source,
    })?;
    let Some(map) = value.as_mapping() else {
        return Err(ProjectError::InvalidPubspec {
            path: PathBuf::from("pubspec.yaml"),
        });
    };

    let get = |key: &str| map.get(Value::String(key.to_owned()));

    let flutter_dependency = ["dependencies", "dev_dependencies", "dependency_overrides"]
        .iter()
        .any(|section| {
            get(section)
                .and_then(Value::as_mapping)
                .and_then(|deps| deps.get(Value::String("flutter".into())))
                .and_then(Value::as_mapping)
                .and_then(|dep| dep.get(Value::String("sdk".into())))
                .and_then(Value::as_str)
                == Some("flutter")
        });

    let flutter_section = get("flutter");
    let flutter_map = flutter_section.and_then(Value::as_mapping);
    let uses_material_design = flutter_map
        .and_then(|f| f.get(Value::String("uses-material-design".into())))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let plugin_map = flutter_map
        .and_then(|f| f.get(Value::String("plugin".into())))
        .and_then(Value::as_mapping);
    let flutter_plugin = plugin_map.is_some();

    let mut platforms = Vec::new();
    if let Some(plugin) = plugin_map {
        for key in ["platforms", "android", "ios", "linux", "macos", "web", "windows"] {
            if plugin.contains_key(Value::String(key.into())) {
                if key == "platforms" {
                    if let Some(declared) = plugin
                        .get(Value::String(key.into()))
                        .and_then(Value::as_mapping)
                    {
                        for platform in declared.keys().filter_map(Value::as_str) {
                            if PLATFORM_DIRS.contains(&platform) {
                                push_unique(&mut platforms, platform);
                            }
                        }
                    }
                } else {
                    push_unique(&mut platforms, key);
                }
            }
        }
    }

    let is_flutter = flutter_dependency || uses_material_design || flutter_plugin || flutter_map.is_some();
    if !is_flutter {
        return Ok(None);
    }

    let status = |key: &str| -> Option<String> {
        match key {
            "name" => get("name").and_then(Value::as_str).map(str::to_owned),
            "description" => get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            "environment_sdk" => get("environment")
                .and_then(Value::as_mapping)
                .and_then(|env| env.get(Value::String("sdk".into())))
                .and_then(Value::as_str)
                .map(str::to_owned),
            _ => None,
        }
    };

    let assets = flutter_map
        .and_then(|f| f.get(Value::String("assets".into())))
        .and_then(Value::as_sequence)
        .map(|assets| {
            assets
                .iter()
                .filter_map(|entry| match entry {
                    Value::String(path) => Some(path.clone()),
                    Value::Mapping(map) => map
                        .get(Value::String("path".into()))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();

    let fonts = flutter_map
        .and_then(|f| f.get(Value::String("fonts".into())))
        .and_then(Value::as_sequence)
        .map(|fonts| {
            fonts
                .iter()
                .filter_map(|entry| {
                    entry
                        .as_mapping()
                        .and_then(|m| m.get(Value::String("family".into())))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(Some(FlutterProject {
        root: PathBuf::from("."),
        pubspec_path: PathBuf::from("pubspec.yaml"),
        name: status("name").unwrap_or_default(),
        description: status("description"),
        environment_sdk: status("environment_sdk"),
        uses_material_design,
        flutter_dependency,
        flutter_plugin,
        assets,
        fonts,
        platforms,
        main_dart: None,
    }))
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|existing| existing == value) {
        list.push(value.to_owned());
    }
}

/// Convenience predicate for callers that only need a yes/no answer.
pub fn is_flutter_pubspec(contents: &str) -> bool {
    matches!(parse_pubspec(contents), Ok(Some(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP_PUBSPEC: &str = r#"
name: icarus
description: A Flutter desktop companion.
publish_to: 'none'
version: 1.0.0+1

environment:
  sdk: '>=3.4.0 <4.0.0'

dependencies:
  flutter:
    sdk: flutter
  cupertino_icons: ^1.0.8

dev_dependencies:
  flutter_test:
    sdk: flutter

flutter:
  uses-material-design: true
  assets:
    - assets/images/
    - path: assets/data/seed.json
  fonts:
    - family: Inter
      fonts:
        - asset: fonts/Inter-Regular.ttf
"#;

    #[test]
    fn detects_flutter_application_pubspec() {
        let project = parse_pubspec(APP_PUBSPEC).unwrap().unwrap();
        assert_eq!(project.name, "icarus");
        assert!(project.flutter_dependency);
        assert!(project.uses_material_design);
        assert!(!project.flutter_plugin);
        assert_eq!(project.environment_sdk.as_deref(), Some(">=3.4.0 <4.0.0"));
        assert_eq!(project.assets, vec!["assets/images/", "assets/data/seed.json"]);
        assert_eq!(project.fonts, vec!["Inter"]);
    }

    #[test]
    fn detects_plugin_without_direct_flutter_dependency() {
        let pubspec = r#"
name: my_plugin
flutter:
  plugin:
    platforms:
      android:
        package: dev.example.my_plugin
      ios:
        pluginClass: MyPlugin
      linux:
        pluginClass: MyPlugin
"#;
        let project = parse_pubspec(pubspec).unwrap().unwrap();
        assert!(project.flutter_plugin);
        assert!(!project.flutter_dependency);
        assert_eq!(project.platforms, vec!["android", "ios", "linux"]);
    }

    #[test]
    fn rejects_plain_dart_package() {
        let pubspec = r#"
name: pure_dart
environment:
  sdk: '>=3.0.0 <4.0.0'
dependencies:
  path: ^1.9.0
"#;
        assert!(parse_pubspec(pubspec).unwrap().is_none());
        assert!(!is_flutter_pubspec(pubspec));
    }

    #[test]
    fn malformed_yaml_is_an_error() {
        assert!(matches!(
            parse_pubspec("name: [unclosed"),
            Err(ProjectError::Yaml { .. })
        ));
    }

    #[test]
    fn detects_project_and_walks_up_from_nested_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("pubspec.yaml"), APP_PUBSPEC).unwrap();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/main.dart"), "void main() {}").unwrap();
        std::fs::create_dir_all(root.join("linux")).unwrap();
        std::fs::create_dir_all(root.join("web")).unwrap();
        let nested = root.join("lib").join("src").join("widgets");
        std::fs::create_dir_all(&nested).unwrap();

        let project = FlutterProject::detect(root).unwrap().unwrap();
        assert_eq!(project.root.as_path(), root);
        assert_eq!(project.name, "icarus");
        assert_eq!(project.platforms, vec!["linux", "web"]);
        assert_eq!(project.main_dart.as_deref(), Some(root.join("lib/main.dart").as_path()));

        let from_nested = FlutterProject::find_root(&nested).unwrap();
        assert_eq!(from_nested.root.as_path(), root);

        let from_file = FlutterProject::find_root(&root.join("lib/main.dart")).unwrap();
        assert_eq!(from_file.root.as_path(), root);
    }

    #[test]
    fn plain_dart_directory_is_not_detected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pubspec.yaml"), "name: tool\n").unwrap();
        assert!(FlutterProject::detect(dir.path()).unwrap().is_none());
        assert!(FlutterProject::find_root(dir.path()).is_none());
    }
}

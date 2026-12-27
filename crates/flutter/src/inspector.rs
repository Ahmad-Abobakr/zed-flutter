//! Flutter Inspector: widget tree parsing, service-extension requests and
//! quick toggles.
//!
//! Data is fetched from the running app through the Flutter daemon's
//! `app.callServiceExtension` method (for example
//! `ext.flutter.inspector.getRootWidgetSummaryTree`). Responses are often
//! double-encoded JSON strings (`{"result": "{\"description\":...}"}`), which
//! [`unwrap_service_result`] normalizes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

pub mod extensions {
    pub const DEBUG_PAINT: &str = "ext.flutter.debugPaint";
    pub const DEBUG_PAINT_BASELINES: &str = "ext.flutter.debugPaintBaselinesEnabled";
    pub const REPAINT_RAINBOW: &str = "ext.flutter.repaintRainbow";
    pub const INVERT_OVERSIZED_IMAGES: &str = "ext.flutter.invertOversizedImages";
    pub const SHOW_PERFORMANCE_OVERLAY: &str = "ext.flutter.showPerformanceOverlay";
    pub const TIME_DILATION: &str = "ext.flutter.timeDilation";
    pub const INSPECTOR_SHOW: &str = "ext.flutter.inspector.show";
    pub const INSPECTOR_GET_ROOT_WIDGET_SUMMARY_TREE: &str =
        "ext.flutter.inspector.getRootWidgetSummaryTree";
    pub const INSPECTOR_GET_ROOT_WIDGET_TREE: &str = "ext.flutter.inspector.getRootWidgetTree";
    pub const INSPECTOR_GET_CHILDREN_SUMMARY_TREE: &str =
        "ext.flutter.inspector.getChildrenSummaryTree";
    pub const INSPECTOR_GET_CHILDREN: &str = "ext.flutter.inspector.getChildren";
    pub const INSPECTOR_GET_PROPERTIES: &str = "ext.flutter.inspector.getProperties";
    pub const INSPECTOR_SET_SELECTION_BY_ID: &str = "ext.flutter.inspector.setSelectionById";
    pub const INSPECTOR_GET_SELECTED_WIDGET: &str = "ext.flutter.inspector.getSelectedWidget";
    pub const INSPECTOR_GET_SELECTED_SUMMARY_WIDGET: &str =
        "ext.flutter.inspector.getSelectedSummaryWidget";
    pub const INSPECTOR_GET_PARENT_CHAIN: &str = "ext.flutter.inspector.getParentChain";
    pub const INSPECTOR_DISPOSE_GROUP: &str = "ext.flutter.inspector.disposeGroup";
    pub const INSPECTOR_IS_WIDGET_TREE_READY: &str = "ext.flutter.inspector.isWidgetTreeReady";
    pub const INSPECTOR_DISPOSE_ALL_GROUPS: &str = "ext.flutter.inspector.disposeAllGroups";
}

#[derive(Debug, thiserror::Error)]
pub enum InspectorError {
    #[error("invalid JSON in inspector response: {0}")]
    Json(#[from] serde_json::Error),
    #[error("expected an inspector node object, found {0}")]
    ExpectedObject(String),
    #[error("inspector response did not contain a widget tree")]
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticProperty {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl DiagnosticProperty {
    pub fn display(&self) -> String {
        if self.value.is_empty() || self.value == self.name {
            self.name.clone()
        } else {
            format!("{}: {}", self.name, self.value)
        }
    }

    fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let name = object
            .get("name")
            .or_else(|| object.get("propertyName"))
            .and_then(Value::as_str)?
            .to_string();
        let description = object
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let raw_value = object.get("value").unwrap_or(&Value::Null);
        let serialized_value = format_diagnostic_value(raw_value);
        let value = if serialized_value.is_empty() {
            description.clone().unwrap_or_default()
        } else {
            serialized_value
        };
        let kind = object
            .get("type")
            .or_else(|| object.get("kind"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some(Self {
            name,
            value,
            kind,
            description,
        })
    }
}

fn format_diagnostic_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Object(object) => {
            if let Some(description) = object.get("description").and_then(Value::as_str) {
                return description.to_string();
            }
            if let Some(inner) = object.get("value") {
                return format_diagnostic_value(inner);
            }
            Value::Object(object.clone()).to_string()
        }
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(format_diagnostic_value).collect();
            rendered.join(", ")
        }
    }
}

fn default_column() -> u32 {
    1
}

/// Source location where a widget was constructed, from `creationLocation` in
/// Flutter Inspector responses. Line and column are 1-indexed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreationLocation {
    pub file: String,
    pub line: u32,
    #[serde(default = "default_column")]
    pub column: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl CreationLocation {
    fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let file = object
            .get("file")
            .and_then(Value::as_str)
            .filter(|file| !file.is_empty())?
            .to_string();
        let line = object.get("line").and_then(Value::as_u64)?;
        let line = u32::try_from(line).ok().filter(|line| *line > 0)?;
        let column = object
            .get("column")
            .and_then(Value::as_u64)
            .and_then(|column| u32::try_from(column).ok())
            .filter(|column| *column > 0)
            .unwrap_or(1);
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        Some(Self {
            file,
            line,
            column,
            name,
        })
    }

    pub fn file_path(&self, project_root: Option<&Path>) -> Option<PathBuf> {
        if self.file.starts_with("file://") {
            return Url::parse(&self.file).ok()?.to_file_path().ok();
        }
        let path = PathBuf::from(&self.file);
        if path.is_absolute() {
            Some(path)
        } else {
            project_root.map(|root| root.join(&path)).or(Some(path))
        }
    }

    pub fn location_label(&self) -> String {
        let filename = self
            .file
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.file);
        format!("{filename}:{}:{}", self.line, self.column)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InspectorNode {
    /// Opaque id used with `setSelectionById`, `getChildren…`, `getProperties`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default)]
    pub created_by_local_project: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_location: Option<CreationLocation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<DiagnosticProperty>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<InspectorNode>,
}

impl InspectorNode {
    pub fn from_value(value: &Value) -> Result<Self, InspectorError> {
        let object = value.as_object().ok_or_else(|| {
            InspectorError::ExpectedObject(
                match value {
                    Value::Array(_) => "array".into(),
                    Value::String(_) => "string".into(),
                    other => other.to_string(),
                },
            )
        })?;

        let string_or_number = |key: &str| -> Option<String> {
            match object.get(key) {
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            }
        };
        let description = object
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default();
        let kind = string_or_number("type");
        let name = string_or_number("name")
            .or_else(|| (!description.is_empty()).then(|| description.clone()))
            .or_else(|| kind.clone())
            .unwrap_or_else(|| "Widget".into());

        let children = object
            .get("children")
            .and_then(Value::as_array)
            .map(|children| {
                children
                    .iter()
                    .filter_map(|child| Self::from_value(child).ok())
                    .collect()
            })
            .unwrap_or_default();

        let properties = object
            .get("diagnosticProperties")
            .or_else(|| object.get("properties"))
            .and_then(Value::as_array)
            .map(|properties| {
                properties
                    .iter()
                    .filter_map(DiagnosticProperty::from_value)
                    .collect()
            })
            .unwrap_or_default();

        Ok(Self {
            id: string_or_number("valueId").or_else(|| string_or_number("objectId")),
            name,
            description: if description.is_empty() {
                object
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Widget")
                    .to_string()
            } else {
                description
            },
            kind,
            created_by_local_project: object
                .get("createdByLocalProject")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            location_id: string_or_number("locationId"),
            creation_location: object
                .get("creationLocation")
                .and_then(CreationLocation::from_value),
            properties,
            children,
        })
    }

    pub fn count(&self) -> usize {
        1 + self.children.iter().map(Self::count).sum::<usize>()
    }

    pub fn find_by_id(&self, id: &str) -> Option<&InspectorNode> {
        if self.id.as_deref() == Some(id) {
            return Some(self);
        }
        self.children
            .iter()
            .find_map(|child| child.find_by_id(id))
    }

    pub fn find_by_id_mut(&mut self, id: &str) -> Option<&mut InspectorNode> {
        if self.id.as_deref() == Some(id) {
            return Some(self);
        }
        self.children
            .iter_mut()
            .find_map(|child| child.find_by_id_mut(id))
    }

    /// Replace the children of the node with `parent_id` (used for lazy
    /// inspector loading).
    pub fn apply_children(&mut self, parent_id: &str, new_children: Vec<InspectorNode>) -> bool {
        let Some(parent) = self.find_by_id_mut(parent_id) else {
            return false;
        };
        parent.children = new_children;
        true
    }

    /// Merge `properties` into the node with `node_id`.
    pub fn apply_properties(&mut self, node_id: &str, properties: Vec<DiagnosticProperty>) -> bool {
        let Some(node) = self.find_by_id_mut(node_id) else {
            return false;
        };
        node.properties = properties;
        true
    }

    /// Human-readable indented tree, useful for tests, search and a plain-text
    /// fallback view.
    pub fn render_text(&self) -> String {
        let mut output = String::new();
        self.render_into(&mut output, 0);
        output
    }

    fn render_into(&self, output: &mut String, depth: usize) {
        for _ in 0..depth {
            output.push_str("  ");
        }
        output.push_str(&self.name);
        if self.description != self.name && !self.description.is_empty() {
            output.push_str(" — ");
            output.push_str(&self.description);
        }
        output.push('\n');
        for child in &self.children {
            child.render_into(output, depth + 1);
        }
    }
}

/// Unwrap `{"result": ...}` envelopes and JSON-encoded strings until a plain
/// value is reached.
pub fn unwrap_service_result(value: &Value) -> Result<Value, InspectorError> {
    let mut current = value.clone();
    for _ in 0..4 {
        match current {
            Value::Object(mut map) if map.contains_key("result") => {
                let inner = map.remove("result").unwrap_or(Value::Null);
                current = inner;
            }
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"') {
                    current = serde_json::from_str(trimmed)?;
                } else {
                    return Ok(Value::String(text));
                }
            }
            Value::Null => return Err(InspectorError::Empty),
            other => return Ok(other),
        }
    }
    Ok(current)
}

/// Parse the response of `getRootWidgetSummaryTree` / `getRootWidgetTree`.
pub fn parse_widget_tree(response: &Value) -> Result<InspectorNode, InspectorError> {
    let value = unwrap_service_result(response)?;
    match &value {
        Value::Object(_) => InspectorNode::from_value(&value),
        Value::Array(items) => items
            .first()
            .ok_or(InspectorError::Empty)
            .and_then(InspectorNode::from_value),
        Value::Null => Err(InspectorError::Empty),
        Value::String(_) => {
            let nested: Value = serde_json::from_str(
                value.as_str().ok_or(InspectorError::Empty)?,
            )?;
            parse_widget_tree(&nested)
        }
        other => Err(InspectorError::ExpectedObject(other.to_string())),
    }
}

/// Parse a children-list response (`getChildrenSummaryTree` / `getChildren`).
pub fn parse_children(response: &Value) -> Result<Vec<InspectorNode>, InspectorError> {
    let value = unwrap_service_result(response)?;
    match value {
        Value::Array(items) => items
            .iter()
            .map(InspectorNode::from_value)
            .collect::<Result<Vec<_>, _>>(),
        Value::Object(object) => {
            if let Some(children) = object.get("children").and_then(Value::as_array) {
                Ok(children
                    .iter()
                    .filter_map(|child| InspectorNode::from_value(child).ok())
                    .collect())
            } else {
                Ok(vec![InspectorNode::from_value(&Value::Object(object))?])
            }
        }
        Value::Null => Err(InspectorError::Empty),
        Value::String(text) => {
            let nested: Value = serde_json::from_str(&text)?;
            parse_children(&nested)
        }
        other => Err(InspectorError::ExpectedObject(other.to_string())),
    }
}

/// Parse a `getProperties` response into diagnostic properties.
pub fn parse_properties(response: &Value) -> Result<Vec<DiagnosticProperty>, InspectorError> {
    let value = unwrap_service_result(response)?;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut object) => {
            if let Some(Value::Array(items)) = object.remove("properties") {
                items
            } else {
                vec![Value::Object(object)]
            }
        }
        Value::Null => return Err(InspectorError::Empty),
        Value::String(text) => {
            let nested: Value = serde_json::from_str(&text)?;
            return parse_properties(&nested);
        }
        other => return Err(InspectorError::ExpectedObject(other.to_string())),
    };
    Ok(items
        .iter()
        .filter_map(DiagnosticProperty::from_value)
        .collect())
}

/// Build params for inspector object-group extensions (`objectGroup`, `arg`).
pub fn object_group_params(object_group: &str, arg: Option<&str>) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("objectGroup".into(), Value::from(object_group));
    if let Some(arg) = arg {
        params.insert("arg".into(), Value::from(arg));
    }
    params
}

/// Build params for `ext.flutter.inspector.setSelectionById`.
pub fn selection_by_id_params(object_group: &str, value_id: &str) -> Map<String, Value> {
    object_group_params(object_group, Some(value_id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectorToggle {
    DebugPaint,
    DebugPaintBaselines,
    RepaintRainbow,
    PerformanceOverlay,
    InvertOversizedImages,
    SlowAnimations,
    SelectWidgetMode,
}

impl InspectorToggle {
    pub const ALL: [InspectorToggle; 7] = [
        Self::DebugPaint,
        Self::DebugPaintBaselines,
        Self::RepaintRainbow,
        Self::PerformanceOverlay,
        Self::InvertOversizedImages,
        Self::SlowAnimations,
        Self::SelectWidgetMode,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::DebugPaint => "Debug Paint",
            Self::DebugPaintBaselines => "Baseline Paint",
            Self::RepaintRainbow => "Repaint Rainbow",
            Self::PerformanceOverlay => "Performance Overlay",
            Self::InvertOversizedImages => "Invert Oversized Images",
            Self::SlowAnimations => "Slow Animations",
            Self::SelectWidgetMode => "Select Widget Mode",
        }
    }

    pub fn extension_name(self) -> &'static str {
        match self {
            Self::DebugPaint => extensions::DEBUG_PAINT,
            Self::DebugPaintBaselines => extensions::DEBUG_PAINT_BASELINES,
            Self::RepaintRainbow => extensions::REPAINT_RAINBOW,
            Self::PerformanceOverlay => extensions::SHOW_PERFORMANCE_OVERLAY,
            Self::InvertOversizedImages => extensions::INVERT_OVERSIZED_IMAGES,
            Self::SlowAnimations => extensions::TIME_DILATION,
            Self::SelectWidgetMode => extensions::INSPECTOR_SHOW,
        }
    }

    /// Params for enabling or disabling this toggle.
    pub fn params(self, enabled: bool) -> Map<String, Value> {
        let mut params = Map::new();
        match self {
            Self::SlowAnimations => {
                params.insert(
                    "timeDilation".into(),
                    Value::from(if enabled { "5.0" } else { "1.0" }),
                );
            }
            _ => {
                params.insert("enabled".into(), Value::from(if enabled { "true" } else { "false" }));
            }
        }
        params
    }

    /// Interpret a response payload and update this toggle's boolean state.
    /// Returns the previous value if the response was understood.
    pub fn apply_response(self, toggles: &mut InspectorToggles, response: &Value) -> Option<bool> {
        let value = unwrap_service_result(response).ok()?;
        let object = value.as_object()?;
        let current = toggles.get(self);
        let new_value = match self {
            Self::SlowAnimations => {
                let dilation = object
                    .get("timeDilation")
                    .and_then(|v| match v {
                        Value::String(s) => s.parse::<f64>().ok(),
                        Value::Number(n) => n.as_f64(),
                        _ => None,
                    })
                    .unwrap_or(if current { 5.0 } else { 1.0 });
                dilation > 1.5
            }
            _ => match object.get("enabled") {
                Some(Value::Bool(flag)) => *flag,
                Some(Value::String(text)) => text == "true",
                _ => current,
            },
        };
        toggles.set(self, new_value);
        Some(current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "snake_case")]
pub struct InspectorToggles {
    pub debug_paint: bool,
    pub debug_paint_baselines: bool,
    pub repaint_rainbow: bool,
    pub performance_overlay: bool,
    pub invert_oversized_images: bool,
    pub slow_animations: bool,
    pub select_widget_mode: bool,
}

impl InspectorToggles {
    pub fn get(&self, toggle: InspectorToggle) -> bool {
        match toggle {
            InspectorToggle::DebugPaint => self.debug_paint,
            InspectorToggle::DebugPaintBaselines => self.debug_paint_baselines,
            InspectorToggle::RepaintRainbow => self.repaint_rainbow,
            InspectorToggle::PerformanceOverlay => self.performance_overlay,
            InspectorToggle::InvertOversizedImages => self.invert_oversized_images,
            InspectorToggle::SlowAnimations => self.slow_animations,
            InspectorToggle::SelectWidgetMode => self.select_widget_mode,
        }
    }

    pub fn set(&mut self, toggle: InspectorToggle, enabled: bool) {
        match toggle {
            InspectorToggle::DebugPaint => self.debug_paint = enabled,
            InspectorToggle::DebugPaintBaselines => self.debug_paint_baselines = enabled,
            InspectorToggle::RepaintRainbow => self.repaint_rainbow = enabled,
            InspectorToggle::PerformanceOverlay => self.performance_overlay = enabled,
            InspectorToggle::InvertOversizedImages => self.invert_oversized_images = enabled,
            InspectorToggle::SlowAnimations => self.slow_animations = enabled,
            InspectorToggle::SelectWidgetMode => self.select_widget_mode = enabled,
        }
    }

    /// Flip a toggle locally and return the desired new state plus the request
    /// to send to the app.
    pub fn toggle(&mut self, toggle: InspectorToggle) -> (bool, Map<String, Value>) {
        let enabled = !self.get(toggle);
        self.set(toggle, enabled);
        (enabled, toggle.params(enabled))
    }

    pub fn active_count(&self) -> usize {
        InspectorToggle::ALL
            .iter()
            .filter(|toggle| self.get(**toggle))
            .count()
    }

    /// Reset all toggles that change rendering when a session disconnects.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn snapshot(&self) -> BTreeMap<InspectorToggle, bool> {
        InspectorToggle::ALL
            .iter()
            .map(|toggle| (*toggle, self.get(*toggle)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE_JSON: &str = r#"{
        "description": "MyApp",
        "type": "MyApp",
        "name": "MyApp",
        "valueId": "inspector-1",
        "createdByLocalProject": true,
        "locationId": "loc-1",
        "children": [
            {
                "description": "MaterialApp",
                "type": "MaterialApp",
                "valueId": "inspector-2",
                "createdByLocalProject": true,
                "diagnosticProperties": [
                    {"name": "title", "value": "Icarus", "type": "String"},
                    {"name": "debugShowCheckedModeBanner", "value": true, "type": "bool"}
                ],
                "children": [
                    {
                        "description": "Scaffold",
                        "type": "Scaffold",
                        "valueId": "inspector-3",
                        "children": []
                    },
                    {
                        "description": "Builder",
                        "type": "Builder",
                        "valueId": "inspector-4"
                    }
                ]
            },
            {
                "description": "MediaQuery",
                "type": "MediaQuery",
                "valueId": "inspector-5"
            }
        ]
    }"#;

    #[test]
    fn parses_summary_tree_response() {
        let response = serde_json::json!({ "result": TREE_JSON });
        let root = parse_widget_tree(&response).unwrap();
        assert_eq!(root.id.as_deref(), Some("inspector-1"));
        assert_eq!(root.name, "MyApp");
        assert_eq!(root.description, "MyApp");
        assert_eq!(root.kind.as_deref(), Some("MyApp"));
        assert!(root.created_by_local_project);
        assert_eq!(root.location_id.as_deref(), Some("loc-1"));
        assert_eq!(root.count(), 5);
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].name, "MaterialApp");
        assert_eq!(root.children[0].children.len(), 2);
        assert_eq!(root.children[0].children[0].name, "Scaffold");
        assert_eq!(root.children[1].name, "MediaQuery");

        let props = &root.children[0].properties;
        assert_eq!(props.len(), 2);
        assert_eq!(props[0].name, "title");
        assert_eq!(props[0].value, "Icarus");
        assert_eq!(props[0].display(), "title: Icarus");
        assert_eq!(props[1].value, "true");
    }

    #[test]
    fn unwraps_double_encoded_service_results() {
        let encoded = serde_json::to_string(TREE_JSON).unwrap();
        let response = serde_json::json!({ "result": encoded });
        let root = parse_widget_tree(&response).unwrap();
        assert_eq!(root.name, "MyApp");

        let twice = serde_json::json!({ "result": serde_json::to_string(&response).unwrap() });
        let root = parse_widget_tree(&twice).unwrap();
        assert_eq!(root.children[1].name, "MediaQuery");

        // Plain node object without an envelope also works.
        let bare: Value = serde_json::from_str(TREE_JSON).unwrap();
        assert_eq!(parse_widget_tree(&bare).unwrap().name, "MyApp");

        // Raw JSON string response (no object envelope).
        let raw = Value::String(encoded);
        assert_eq!(parse_widget_tree(&raw).unwrap().name, "MyApp");
    }

    #[test]
    fn navigates_and_updates_tree_nodes() {
        let root = parse_widget_tree(&serde_json::from_str(TREE_JSON).unwrap()).unwrap();
        assert_eq!(root.find_by_id("inspector-3").unwrap().name, "Scaffold");
        assert!(root.find_by_id("missing").is_none());

        let mut root = root;
        let replacement = vec![InspectorNode::from_value(&serde_json::json!({
            "description": "Text",
            "type": "Text",
            "valueId": "inspector-6"
        }))
        .unwrap()];
        assert!(root.apply_children("inspector-3", replacement));
        assert_eq!(root.find_by_id("inspector-3").unwrap().children[0].name, "Text");
        assert!(!root.apply_children("missing", vec![]));

        let properties = vec![DiagnosticProperty {
            name: "data".into(),
            value: "hello".into(),
            kind: Some("String".into()),
            description: None,
        }];
        assert!(root.apply_properties("inspector-6", properties));
        assert_eq!(root.find_by_id("inspector-6").unwrap().properties[0].value, "hello");

        let text = root.render_text();
        assert!(text.contains("MyApp\n  MaterialApp\n    Scaffold"));
        assert!(text.contains("  Text\n"));
    }

    #[test]
    fn parses_children_and_properties_responses() {
        let children = serde_json::json!({
            "result": serde_json::to_string(&serde_json::json!([
                {"description": "First", "valueId": "c1"},
                {"description": "Second", "valueId": "c2"}
            ]))
            .unwrap()
        });
        let nodes = parse_children(&children).unwrap();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[1].name, "Second");

        let props = serde_json::json!({
            "result": serde_json::to_string(&serde_json::json!([
                {"name": "width", "value": 390.0, "type": "double"},
                {"name": "constraints", "value": {"description": "BoxConstraints(0..390)"}}
            ]))
            .unwrap()
        });
        let parsed = parse_properties(&props).unwrap();
        assert_eq!(parsed[0].value, "390.0");
        assert_eq!(parsed[1].value, "BoxConstraints(0..390)");
    }

    #[test]
    fn builds_object_group_and_selection_params() {
        let params = selection_by_id_params("group-1", "inspector-3");
        assert_eq!(params["objectGroup"], "group-1");
        assert_eq!(params["arg"], "inspector-3");
        let group = object_group_params("group-2", None);
        assert_eq!(group.len(), 1);
        assert_eq!(group["objectGroup"], "group-2");
    }

    #[test]
    fn quick_toggle_requests_and_responses() {
        let mut toggles = InspectorToggles::default();
        assert_eq!(toggles.active_count(), 0);

        let (enabled, params) = toggles.toggle(InspectorToggle::DebugPaint);
        assert!(enabled);
        assert_eq!(params["enabled"], "true");
        assert_eq!(InspectorToggle::DebugPaint.extension_name(), "ext.flutter.debugPaint");

        let (slow, params) = toggles.toggle(InspectorToggle::SlowAnimations);
        assert!(slow);
        assert_eq!(params["timeDilation"], "5.0");
        assert_eq!(InspectorToggle::SlowAnimations.extension_name(), "ext.flutter.timeDilation");
        assert_eq!(toggles.active_count(), 2);

        // Apply server responses (double-encoded values are handled).
        let response = serde_json::json!({"result": "{\"enabled\":\"true\"}"});
        let result = InspectorToggle::DebugPaint.apply_response(&mut toggles, &response);
        assert_eq!(result, Some(true));
        assert!(toggles.debug_paint);

        let response = serde_json::json!({"timeDilation": "1.0"});
        InspectorToggle::SlowAnimations.apply_response(&mut toggles, &response);
        assert!(!toggles.slow_animations);
        assert_eq!(toggles.active_count(), 1);

        let (enabled, params) = toggles.toggle(InspectorToggle::SelectWidgetMode);
        assert!(enabled);
        assert_eq!(params["enabled"], "true");
        assert_eq!(
            InspectorToggle::SelectWidgetMode.extension_name(),
            "ext.flutter.inspector.show"
        );

        toggles.reset();
        assert_eq!(toggles, InspectorToggles::default());
        assert!(toggles.snapshot().values().all(|enabled| !enabled));
    }

    #[test]
    fn rejects_malformed_responses() {
        assert!(parse_widget_tree(&serde_json::json!({"result": "not json"})).is_err());
        assert!(matches!(
            parse_widget_tree(&Value::Null),
            Err(InspectorError::Empty)
        ));
        assert!(matches!(
            parse_widget_tree(&Value::from(42)),
            Err(InspectorError::ExpectedObject(_))
        ));
        assert!(parse_properties(&serde_json::json!({"result": "[]"}))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn parses_creation_location_when_present_and_handles_missing() {
        let with_location = serde_json::json!({
            "description": "HomePage",
            "valueId": "inspector-10",
            "createdByLocalProject": true,
            "creationLocation": {
                "file": "file:///tmp/my%20app/lib/main.dart",
                "line": 42,
                "column": 12,
                "name": "HomePage"
            },
            "children": [
                {
                    "description": "Text",
                    "valueId": "inspector-11"
                }
            ]
        });
        let node = parse_widget_tree(&with_location).unwrap();
        let location = node.creation_location.as_ref().unwrap();
        assert_eq!(location.line, 42);
        assert_eq!(location.column, 12);
        assert_eq!(location.location_label(), "main.dart:42:12");
        assert_eq!(
            location.file_path(None).unwrap(),
            PathBuf::from("/tmp/my app/lib/main.dart")
        );
        assert!(node.children[0].creation_location.is_none());
    }
}

//! `flutter run --machine` / `flutter daemon` newline-delimited JSON protocol.
//!
//! Flutter wraps every message in a single-element JSON array followed by a
//! newline, for example:
//!
//! ```text
//! [{"id":1,"method":"app.restart","params":{"appId":"...","fullRestart":false}}]
//! [{"id":1,"result":{"code":0,"message":""}}]
//! [{"event":"app.log","params":{"appId":"...","log":"..."}}]
//! ```
//!
//! This module only handles framing and typed payloads; process management and
//! request correlation live in [`crate::session`].

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid JSON in Flutter protocol message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Flutter protocol message must be an object or an array of objects")]
    NotAnObject,
}

/// Identifier used on both outgoing requests and incoming responses.
///
/// Flutter's Dart adapter uses integers, while other clients (and some tool
/// versions) echo string ids, so both are accepted.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(u64),
    String(String),
}

impl RequestId {
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Number(number) => number.as_u64().map(Self::Number),
            Value::String(string) => Some(Self::String(string.clone())),
            _ => None,
        }
    }

    pub fn as_value(&self) -> Value {
        match self {
            Self::Number(n) => Value::from(*n),
            Self::String(s) => Value::from(s.clone()),
        }
    }
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::String(s) => write!(f, "{s}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DaemonMessage {
    Response {
        id: RequestId,
        result: Value,
    },
    Error {
        id: RequestId,
        error: Value,
        trace: Option<String>,
    },
    Event {
        event: String,
        params: Value,
    },
    /// A request initiated by the Flutter tool (reverse request). Currently the
    /// tool sends few of these, but they must be answered to avoid hangs.
    ReverseRequest {
        id: RequestId,
        method: String,
        params: Value,
    },
    /// A syntactically valid object that is not part of the protocol.
    Unknown(Value),
}

impl DaemonMessage {
    pub fn parse(value: Value) -> Self {
        let Value::Object(mut object) = value else {
            return Self::Unknown(value);
        };
        if let Some(event) = object.get("event").and_then(Value::as_str) {
            return Self::Event {
                event: event.to_string(),
                params: object.remove("params").unwrap_or(Value::Null),
            };
        }
        if let Some(id_value) = object.get("id") {
            let Some(id) = RequestId::from_value(id_value) else {
                return Self::Unknown(Value::Object(object));
            };
            if let Some(method) = object.get("method").and_then(Value::as_str) {
                return Self::ReverseRequest {
                    id,
                    method: method.to_string(),
                    params: object.remove("params").unwrap_or(Value::Null),
                };
            }
            if let Some(error) = object.remove("error").filter(|e| !e.is_null()) {
                return Self::Error {
                    id,
                    error,
                    trace: object
                        .get("trace")
                        .or_else(|| object.get("stackTrace"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                };
            }
            return Self::Response {
                id,
                result: object.remove("result").unwrap_or(Value::Null),
            };
        }
        Self::Unknown(Value::Object(object))
    }
}

/// Parse one line of Flutter machine-protocol output.
///
/// Blank lines produce no messages. Both the standard `[{...}]` framing and a
/// bare JSON object are accepted for robustness against older tool versions.
pub fn parse_line(line: &str) -> Result<Vec<DaemonMessage>, ProtocolError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(trimmed)?;
    match value {
        Value::Array(items) => Ok(items.into_iter().map(DaemonMessage::parse).collect()),
        Value::Object(object) => Ok(vec![DaemonMessage::parse(Value::Object(object))]),
        other => Ok(vec![DaemonMessage::parse(other)]),
    }
}

/// Parse a chunk of newline-delimited output, returning complete messages and
/// any unterminated trailing fragment (which should be retained until more
/// bytes arrive).
pub struct LineDecoder {
    buffer: String,
}

impl Default for LineDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl LineDecoder {
    pub fn new() -> Self {
        Self {
            buffer: String::new(),
        }
    }

    /// Feed text and return decoded messages. Malformed lines are reported as
    /// errors alongside successfully decoded messages from other lines.
    pub fn feed(&mut self, chunk: &str) -> Vec<Result<DaemonMessage, ProtocolError>> {
        self.buffer.push_str(chunk);
        let mut messages = Vec::new();
        while let Some(newline) = self.buffer.find('\n') {
            let line = self.buffer[..newline].to_string();
            self.buffer.drain(..=newline);
            match parse_line(&line) {
                Ok(parsed) => messages.extend(parsed.into_iter().map(Ok)),
                Err(err) => messages.push(Err(err)),
            }
        }
        messages
    }

    /// Flush a final unterminated line at EOF.
    pub fn finish(&mut self) -> Option<Result<DaemonMessage, ProtocolError>> {
        let remaining = std::mem::take(&mut self.buffer);
        if remaining.trim().is_empty() {
            return None;
        }
        match parse_line(&remaining) {
            Ok(parsed) => parsed.into_iter().next().map(Ok),
            Err(err) => Some(Err(err)),
        }
    }

    pub fn pending(&self) -> &str {
        &self.buffer
    }
}

/// Serialize a request in Flutter's `[{...}]\n` framing.
pub fn encode_request(
    id: u64,
    method: &str,
    params: Option<&Value>,
) -> Result<String, ProtocolError> {
    let mut object = Map::new();
    object.insert("id".into(), Value::from(id));
    object.insert("method".into(), Value::from(method));
    if let Some(params) = params {
        object.insert("params".into(), params.clone());
    }
    let mut line = serde_json::to_string(&Value::Object(object))?;
    line.insert(0, '[');
    line.push(']');
    line.push('\n');
    Ok(line)
}

/// Serialize a typed params value and wrap it in a request line.
pub fn encode_typed_request<P: Serialize>(
    id: u64,
    method: &str,
    params: &P,
) -> Result<String, ProtocolError> {
    let value = serde_json::to_value(params)?;
    encode_request(id, method, Some(&value))
}

/// Response to a reverse request.
pub fn encode_response(id: &RequestId, result: Option<&Value>) -> Result<String, ProtocolError> {
    let mut object = Map::new();
    object.insert("id".into(), id.as_value());
    if let Some(result) = result {
        object.insert("result".into(), result.clone());
    }
    let mut line = serde_json::to_string(&Value::Object(object))?;
    line.insert(0, '[');
    line.push(']');
    line.push('\n');
    Ok(line)
}

/// Error response to a reverse request.
pub fn encode_error_response(
    id: &RequestId,
    error: &str,
    trace: Option<&str>,
) -> Result<String, ProtocolError> {
    let mut object = Map::new();
    object.insert("id".into(), id.as_value());
    object.insert("error".into(), Value::from(error));
    if let Some(trace) = trace {
        object.insert("trace".into(), Value::from(trace));
    }
    let mut line = serde_json::to_string(&Value::Object(object))?;
    line.insert(0, '[');
    line.push(']');
    line.push('\n');
    Ok(line)
}

/// Method names used by the Flutter machine protocol.
pub mod methods {
    pub const APP_RESTART: &str = "app.restart";
    pub const APP_STOP: &str = "app.stop";
    pub const APP_DETACH: &str = "app.detach";
    pub const APP_CALL_SERVICE_EXTENSION: &str = "app.callServiceExtension";
    pub const DAEMON_VERSION: &str = "daemon.version";
    pub const DAEMON_SHUTDOWN: &str = "daemon.shutdown";
    pub const DAEMON_GET_DEVICES: &str = "daemon.getDevices";
    pub const DEVICE_GET_DEVICES: &str = "device.getDevices";
    pub const DEVICE_DISCOVER_DEVICES: &str = "device.discoverDevices";
    pub const EMULATOR_GET_EMULATORS: &str = "emulator.getEmulators";
    pub const EMULATOR_LAUNCH: &str = "emulator.launch";
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartParams {
    pub app_id: String,
    pub full_restart: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub pause: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub debounce: bool,
}

impl RestartParams {
    pub fn hot_reload(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            full_restart: false,
            pause: false,
            reason: None,
            debounce: false,
        }
    }

    pub fn hot_restart(app_id: impl Into<String>) -> Self {
        Self {
            full_restart: true,
            ..Self::hot_reload(app_id)
        }
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    pub fn with_pause(mut self, pause: bool) -> Self {
        self.pause = pause;
        self
    }

    pub fn with_debounce(mut self, debounce: bool) -> Self {
        self.debounce = debounce;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppIdParams {
    pub app_id: String,
}

impl AppIdParams {
    pub fn new(app_id: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallServiceExtensionParams {
    pub app_id: String,
    pub method_name: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub params: Map<String, Value>,
}

impl CallServiceExtensionParams {
    pub fn new(app_id: impl Into<String>, method_name: impl Into<String>) -> Self {
        Self {
            app_id: app_id.into(),
            method_name: method_name.into(),
            params: Map::new(),
        }
    }

    pub fn with_param(mut self, key: impl Into<String>, value: Value) -> Self {
        self.params.insert(key.into(), value);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmulatorLaunchParams {
    pub emulator_id: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub cold_boot: bool,
}

/// Typed representation of a `daemon.getDevices`/`device.getDevices` result.
pub fn parse_device_list_result(result: &Value) -> Result<Vec<crate::devices::Device>, String> {
    let array = result
        .as_array()
        .ok_or_else(|| "expected an array of devices".to_string())?;
    array
        .iter()
        .map(|value| crate::devices::Device::from_value(value).map_err(|err| err.to_string()))
        .collect()
}

/// Typed representation of an `emulator.getEmulators` result.
pub fn parse_emulator_list_result(
    result: &Value,
) -> Result<Vec<crate::devices::Emulator>, String> {
    let array = result
        .as_array()
        .ok_or_else(|| "expected an array of emulators".to_string())?;
    array
        .iter()
        .map(|value| crate::devices::Emulator::from_value(value).map_err(|err| err.to_string()))
        .collect()
}

/// Render a daemon error payload (`String` or map with `message`) for display.
pub fn format_error(error: &Value) -> String {
    match error {
        Value::String(message) => message.clone(),
        Value::Object(map) => {
            let message = map
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Flutter daemon error");
            match map.get("details").and_then(Value::as_str) {
                Some(details) if !details.trim().is_empty() => {
                    format!("{message}: {}", details.trim())
                }
                _ => message.to_string(),
            }
        }
        Value::Null => "Flutter daemon error".into(),
        other => other.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStartEvent {
    pub app_id: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub directory: Option<String>,
    #[serde(default)]
    pub supports_restart: bool,
    #[serde(default)]
    pub launch_mode: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugPortEvent {
    pub app_id: String,
    #[serde(default)]
    pub port: Option<u16>,
    pub ws_uri: String,
    #[serde(default)]
    pub base_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub app_id: String,
    #[serde(default)]
    pub id: Option<Value>,
    #[serde(default)]
    pub progress_id: Option<Value>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub finished: bool,
}

impl ProgressEvent {
    /// Extract a trailing `(NN%)` from Flutter's progress message if present.
    pub fn percent(&self) -> Option<u8> {
        let start = self.message.rfind('(')?;
        let end = self.message.rfind("%)")?;
        if end <= start {
            return None;
        }
        self.message[start + 1..end].trim().parse::<u8>().ok()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DaemonEvent {
    AppStart(AppStartEvent),
    AppStarted { app_id: String },
    AppDebugPort(DebugPortEvent),
    AppDevTools { app_id: String, uri: String },
    AppDtd { app_id: String, uri: String },
    AppProgress(ProgressEvent),
    AppLog { app_id: String, log: String, error: bool },
    AppStop { app_id: String, error: Option<String> },
    DaemonConnected { version: Option<String>, pid: Option<u32> },
    DaemonLogMessage {
        level: String,
        message: String,
        stack_trace: Option<String>,
    },
    DeviceAdded(crate::devices::Device),
    DeviceRemoved(crate::devices::Device),
    Unknown { name: String, params: Value },
}

impl DaemonEvent {
    pub fn parse(name: &str, params: Value) -> Self {
        let app_id = params
            .get("appId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match name {
            "app.start" => match serde_json::from_value::<AppStartEvent>(params.clone()) {
                Ok(event) if !event.app_id.is_empty() => Self::AppStart(event),
                _ => Self::Unknown {
                    name: name.to_string(),
                    params,
                },
            },
            "app.started" => Self::AppStarted { app_id },
            "app.debugPort" => match serde_json::from_value::<DebugPortEvent>(params.clone()) {
                Ok(event) => Self::AppDebugPort(event),
                Err(_) => Self::Unknown {
                    name: name.to_string(),
                    params,
                },
            },
            "app.devTools" => Self::AppDevTools {
                app_id,
                uri: params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
            "app.dtd" => Self::AppDtd {
                app_id,
                uri: params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
            "app.progress" => match serde_json::from_value::<ProgressEvent>(params.clone()) {
                Ok(event) => Self::AppProgress(event),
                Err(_) => Self::Unknown {
                    name: name.to_string(),
                    params,
                },
            },
            "app.log" => Self::AppLog {
                app_id,
                log: params
                    .get("log")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                error: params
                    .get("error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
            "app.stop" => {
                let error = match params.get("error") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(format_error(value)),
                };
                Self::AppStop { app_id, error }
            }
            "daemon.connected" => Self::DaemonConnected {
                version: params
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                pid: params
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok()),
            },
            "daemon.logMessage" | "daemon.showMessage" => Self::DaemonLogMessage {
                level: params
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("info")
                    .to_string(),
                message: params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                stack_trace: params
                    .get("stackTrace")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            },
            "device.added" => match crate::devices::Device::from_value(&params) {
                Ok(device) => Self::DeviceAdded(device),
                Err(_) => Self::Unknown {
                    name: name.to_string(),
                    params,
                },
            },
            "device.removed" => match crate::devices::Device::from_value(&params) {
                Ok(device) => Self::DeviceRemoved(device),
                Err(_) => Self::Unknown {
                    name: name.to_string(),
                    params,
                },
            },
            _ => Self::Unknown {
                name: name.to_string(),
                params,
            },
        }
    }
}

/// Convenience builder for JSON params objects in tests and UI callers.
pub fn params_object(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

/// Empty params used for parameterless daemon calls.
pub fn empty_params() -> Value {
    json!({})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_requests_in_flutter_array_framing() {
        let line = encode_request(
            7,
            methods::APP_RESTART,
            Some(&serde_json::to_value(RestartParams::hot_reload("app-1")).unwrap()),
        )
        .unwrap();
        assert!(line.ends_with("]\n"));
        let parsed: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(
            parsed,
            json!([{
                "id": 7,
                "method": "app.restart",
                "params": {"appId": "app-1", "fullRestart": false}
            }])
        );
    }

    #[test]
    fn encodes_typed_restart_and_service_extension_requests() {
        let restart = encode_typed_request(
            1,
            methods::APP_RESTART,
            &RestartParams::hot_restart("app-42")
                .with_reason("save")
                .with_debounce(true),
        )
        .unwrap();
        let value: Value = serde_json::from_str(restart.trim()).unwrap();
        assert_eq!(value[0]["params"]["fullRestart"], true);
        assert_eq!(value[0]["params"]["reason"], "save");
        assert_eq!(value[0]["params"]["debounce"], true);
        assert_eq!(value[0]["params"]["appId"], "app-42");

        let extension = encode_typed_request(
            2,
            methods::APP_CALL_SERVICE_EXTENSION,
            &CallServiceExtensionParams::new("app-42", "ext.flutter.debugPaint")
                .with_param("enabled", Value::from("true")),
        )
        .unwrap();
        let value: Value = serde_json::from_str(extension.trim()).unwrap();
        assert_eq!(value[0]["params"]["methodName"], "ext.flutter.debugPaint");
        assert_eq!(value[0]["params"]["params"]["enabled"], "true");
    }

    #[test]
    fn parses_responses_errors_and_events() {
        let responses = parse_line(r#"[{"id":3,"result":{"code":0,"message":""}}]"#).unwrap();
        assert_eq!(
            responses,
            vec![DaemonMessage::Response {
                id: RequestId::Number(3),
                result: json!({"code": 0, "message": ""}),
            }]
        );

        let errors =
            parse_line(r##"[{"id":"abc","error":"app 'x' not found","trace":"#0 main"}]"##).unwrap();
        assert_eq!(
            errors,
            vec![DaemonMessage::Error {
                id: RequestId::String("abc".into()),
                error: Value::from("app 'x' not found"),
                trace: Some("#0 main".into()),
            }]
        );

        let events = parse_line(
            r#"[{"event":"app.log","params":{"appId":"a","log":"hello","error":false}}]"#,
        )
        .unwrap();
        assert_eq!(
            events,
            vec![DaemonMessage::Event {
                event: "app.log".into(),
                params: json!({"appId": "a", "log": "hello", "error": false}),
            }]
        );

        let reverse = parse_line(r#"[{"id":9,"method":"app.exposeUrl","params":{"url":"http://x"}}]"#)
            .unwrap();
        assert_eq!(
            reverse,
            vec![DaemonMessage::ReverseRequest {
                id: RequestId::Number(9),
                method: "app.exposeUrl".into(),
                params: json!({"url": "http://x"}),
            }]
        );
    }

    #[test]
    fn accepts_unframed_objects_and_blank_lines() {
        assert!(parse_line("   ").unwrap().is_empty());
        let response = parse_line(r#"{"id":1,"result":true}"#).unwrap();
        assert_eq!(
            response,
            vec![DaemonMessage::Response {
                id: RequestId::Number(1),
                result: Value::Bool(true),
            }]
        );
        assert!(parse_line("not json").is_err());
        assert_eq!(
            parse_line(r#"[1,2]"#).unwrap().len(),
            2
        );
    }

    #[test]
    fn line_decoder_handles_partial_chunks() {
        let mut decoder = LineDecoder::new();
        let first = decoder.feed(r#"[{"event":"app.started","pa"#);
        assert!(first.is_empty());
        let second = decoder.feed(
            "rams\":{\"appId\":\"a\"}}]\n[{\"id\":1,\"result\":{}}]\n[{\"event\":\"app.log\",\"params\":{\"appId\":\"a\",\"log\":\"hi\"}}]",
        );
        assert_eq!(second.len(), 2);
        assert!(second.iter().all(Result::is_ok));
        match &second[0] {
            Ok(DaemonMessage::Event { event, params }) => {
                assert_eq!(event, "app.started");
                assert_eq!(params["appId"], "a");
            }
            other => panic!("unexpected message: {other:?}"),
        }
        assert!(!decoder.pending().is_empty());
        let finished = decoder.finish().unwrap().unwrap();
        assert!(matches!(finished, DaemonMessage::Event { event, .. } if event == "app.log"));
        assert!(decoder.finish().is_none());
    }

    #[test]
    fn parses_app_lifecycle_events() {
        let start = DaemonEvent::parse(
            "app.start",
            json!({
                "appId": "app-1",
                "deviceId": "linux",
                "directory": "/work/app",
                "supportsRestart": true,
                "launchMode": "run",
                "mode": "debug"
            }),
        );
        match start {
            DaemonEvent::AppStart(event) => {
                assert_eq!(event.app_id, "app-1");
                assert_eq!(event.device_id, "linux");
                assert!(event.supports_restart);
                assert_eq!(event.mode.as_deref(), Some("debug"));
            }
            other => panic!("unexpected: {other:?}"),
        }

        assert_eq!(
            DaemonEvent::parse("app.debugPort", json!({"appId":"a","port":4321,"wsUri":"ws://127.0.0.1:4321/ws","baseUri":"http://127.0.0.1:4321/"}))
            ,
            DaemonEvent::AppDebugPort(DebugPortEvent {
                app_id: "a".into(),
                port: Some(4321),
                ws_uri: "ws://127.0.0.1:4321/ws".into(),
                base_uri: Some("http://127.0.0.1:4321/".into()),
            })
        );

        let progress = DaemonEvent::parse(
            "app.progress",
            json!({"appId":"a","id":"run","progressId":1,"message":"Building (45%)","finished":false}),
        );
        match progress {
            DaemonEvent::AppProgress(event) => {
                assert_eq!(event.percent(), Some(45));
                assert!(!event.finished);
            }
            other => panic!("unexpected: {other:?}"),
        }

        assert_eq!(
            DaemonEvent::parse("app.stop", json!({"appId":"a"})),
            DaemonEvent::AppStop { app_id: "a".into(), error: None }
        );
        match DaemonEvent::parse("app.stop", json!({"appId":"a","error":"lost connection"})) {
            DaemonEvent::AppStop { error, .. } => assert_eq!(error.as_deref(), Some("lost connection")),
            other => panic!("unexpected: {other:?}"),
        }

        assert_eq!(
            DaemonEvent::parse("daemon.connected", json!({"version":"0.6.1","pid":1234})),
            DaemonEvent::DaemonConnected { version: Some("0.6.1".into()), pid: Some(1234) }
        );

        match DaemonEvent::parse(
            "device.added",
            json!({"id":"linux","name":"Linux","platform":"linux-x64","platformType":"linux","isConnected":true}),
        ) {
            DaemonEvent::DeviceAdded(device) => assert_eq!(device.id, "linux"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn formats_error_payloads() {
        assert_eq!(format_error(&json!("boom")), "boom");
        assert_eq!(
            format_error(&json!({"message": "DaemonException", "details": "bad args"})),
            "DaemonException: bad args"
        );
        assert_eq!(format_error(&Value::Null), "Flutter daemon error");
    }
}

//! Connected Flutter devices and available emulators.
//!
//! Parses both `flutter devices --machine` output and the equivalent daemon
//! payloads (`device.getDevices` results and `device.added` events).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("failed to parse device JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("expected a JSON array of devices, found {0}")]
    NotAnArray(String),
    #[error("device entry must be an object")]
    InvalidDevice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DeviceCapabilities {
    pub hot_reload: bool,
    pub hot_restart: bool,
    pub screenshot: bool,
    pub fast_start: bool,
    pub flutter_exit: bool,
    pub hardware_rendering: bool,
    pub start_paused: bool,
}

impl Default for DeviceCapabilities {
    fn default() -> Self {
        Self {
            hot_reload: true,
            hot_restart: true,
            screenshot: true,
            fast_start: false,
            flutter_exit: true,
            hardware_rendering: false,
            start_paused: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub platform_type: String,
    #[serde(default)]
    pub emulator: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk: Option<String>,
    #[serde(default)]
    pub is_connected: bool,
    #[serde(default)]
    pub capabilities: DeviceCapabilities,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            platform: String::new(),
            platform_type: String::new(),
            emulator: false,
            category: None,
            ephemeral: false,
            emulator_id: None,
            sdk: None,
            is_connected: false,
            capabilities: DeviceCapabilities::default(),
        }
    }
}

impl Device {
    /// Parse the map emitted by `flutter devices --machine` or `device.*`.
    pub fn from_value(value: &Value) -> Result<Self, DeviceError> {
        let obj = value.as_object().ok_or(DeviceError::InvalidDevice)?;
        let string = |key: &str| -> Option<String> {
            match obj.get(key) {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            }
        };
        let Some(id) = string("id") else {
            return Err(DeviceError::InvalidDevice);
        };
        let name = string("name").unwrap_or_else(|| id.clone());
        let platform = string("platform").unwrap_or_else(|| "unknown".into());
        let platform_type = string("platformType").unwrap_or_else(|| platform.clone());
        let bool_field = |key: &str, default: bool| -> bool {
            obj.get(key).and_then(Value::as_bool).unwrap_or(default)
        };

        let mut capabilities = DeviceCapabilities::default();
        let mut capabilities_reported = false;
        if let Some(caps) = obj.get("capabilities").and_then(Value::as_object) {
            capabilities_reported = true;
            let cap_bool = |key: &str, default: bool| {
                caps.get(key).and_then(Value::as_bool).unwrap_or(default)
            };
            capabilities = DeviceCapabilities {
                hot_reload: cap_bool("hotReload", false),
                hot_restart: cap_bool("hotRestart", false),
                screenshot: cap_bool("screenshot", false),
                fast_start: cap_bool("fastStart", false),
                flutter_exit: cap_bool("flutterExit", false),
                hardware_rendering: cap_bool("hardwareRendering", false),
                start_paused: cap_bool("startPaused", false),
            };
        }
        if !capabilities_reported && platform_type == "web" {
            capabilities.hot_reload = false;
            capabilities.hot_restart = false;
            capabilities.start_paused = false;
        }

        // The daemon omits `isConnected`; every device it reports in
        // `getDevices` is connected. `flutter devices --machine` sets it.
        let is_connected = obj
            .get("isConnected")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        Ok(Self {
            id,
            name,
            platform,
            platform_type,
            emulator: bool_field("emulator", false),
            category: string("category"),
            ephemeral: bool_field("ephemeral", false),
            emulator_id: string("emulatorId").or_else(|| string("emulatorID")),
            sdk: string("sdk"),
            is_connected,
            capabilities,
        })
    }

    /// Short label for the status-bar device picker.
    pub fn label(&self) -> String {
        if self.platform.is_empty() || self.name.eq_ignore_ascii_case(&self.platform) {
            self.name.clone()
        } else {
            format!("{} ({})", self.name, self.platform)
        }
    }

    /// Whether a device is a usable run target (connected and not the
    /// ephemeral "web server" placeholder).
    pub fn is_runnable(&self) -> bool {
        self.is_connected && !self.ephemeral
    }

    pub fn supports_hot_reload(&self) -> bool {
        self.capabilities.hot_reload
    }

    pub fn supports_hot_restart(&self) -> bool {
        self.capabilities.hot_restart
    }

    /// True if this device is controlled by a mobile emulator entry.
    pub fn is_emulator(&self) -> bool {
        self.emulator || self.emulator_id.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Emulator {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub platform: String,
}

impl Emulator {
    pub fn from_value(value: &Value) -> Result<Self, DeviceError> {
        let obj = value.as_object().ok_or(DeviceError::InvalidDevice)?;
        let id = match obj.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return Err(DeviceError::InvalidDevice),
        };
        Ok(Self {
            name: obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string(),
            manufacturer: obj
                .get("manufacturer")
                .and_then(Value::as_str)
                .map(str::to_owned),
            platform: obj
                .get("platform")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            id,
        })
    }

    pub fn label(&self) -> String {
        if self.name.is_empty() || self.name == self.id {
            self.id.clone()
        } else {
            format!("{} ({})", self.name, self.id)
        }
    }
}

/// Parse the JSON array printed by `flutter devices --machine`.
///
/// The command occasionally emits progress/warning lines before the array, so
/// the first `[` through the last `]` is isolated when a direct parse fails.
pub fn parse_devices(json: &str) -> Result<Vec<Device>, DeviceError> {
    let value = parse_json_array(json)?;
    let arr = value.as_array().ok_or_else(|| {
        DeviceError::NotAnArray(
            value
                .as_object()
                .and_then(|o| o.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("non-array value")
                .to_string(),
        )
    })?;
    arr.iter().map(Device::from_value).collect()
}

/// Parse the array returned by `emulator.getEmulators` / `flutter emulators --machine`.
pub fn parse_emulators(json: &str) -> Result<Vec<Emulator>, DeviceError> {
    let value = parse_json_array(json)?;
    let arr = value
        .as_array()
        .ok_or_else(|| DeviceError::NotAnArray("non-array value".into()))?;
    arr.iter().map(Emulator::from_value).collect()
}

fn parse_json_array(json: &str) -> Result<Value, DeviceError> {
    match serde_json::from_str::<Value>(json.trim()) {
        Ok(value) => Ok(value),
        Err(first_error) => {
            let Some(start) = json.find('[') else {
                return Err(first_error.into());
            };
            let Some(end) = json.rfind(']') else {
                return Err(first_error.into());
            };
            if end < start {
                return Err(first_error.into());
            }
            Ok(serde_json::from_str::<Value>(&json[start..=end])?)
        }
    }
}

/// Choose the device to run on.
///
/// `preferred` may be an exact device id or a case-insensitive name/label
/// match (the value stored in settings or picked from the status-bar menu).
/// Otherwise prefer physical devices, then emulators, then anything runnable.
pub fn select_device<'a>(
    devices: &'a [Device],
    preferred: Option<&str>,
) -> Option<&'a Device> {
    if let Some(preferred) = preferred.map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(device) = devices
            .iter()
            .find(|d| d.id == preferred || d.emulator_id.as_deref() == Some(preferred))
        {
            return Some(device);
        }
        let lower = preferred.to_ascii_lowercase();
        if let Some(device) = devices.iter().find(|d| {
            d.name.to_ascii_lowercase() == lower || d.label().to_ascii_lowercase() == lower
        }) {
            return Some(device);
        }
    }

    devices
        .iter()
        .filter(|d| d.is_runnable())
        .min_by_key(|d| {
            (
                d.emulator,            // physical devices first
                d.platform_type == "web", // then native
                d.ephemeral,
            )
        })
        .or_else(|| devices.iter().find(|d| d.is_connected))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES_JSON: &str = r#"[
      {
        "name": "Linux",
        "id": "linux",
        "isSupported": true,
        "targetPlatform": "linux-x64",
        "emulator": false,
        "sdk": "Linux (desktop)",
        "capabilities": {
          "hotReload": true,
          "hotRestart": true,
          "screenshot": false,
          "fastStart": true,
          "flutterExit": true,
          "hardwareRendering": true,
          "startPaused": true
        },
        "platformType": "linux",
        "platform": "linux-x64",
        "category": "desktop",
        "ephemeral": false,
        "isConnected": true
      },
      {
        "name": "web-server",
        "id": "web-server",
        "platformType": "web",
        "platform": "web-javascript",
        "category": "web",
        "ephemeral": true,
        "isConnected": true
      },
      {
        "name": "sdk gphone64 x86 64",
        "id": "emulator-5554",
        "emulator": true,
        "emulatorId": "Pixel_8_API_35",
        "platformType": "android",
        "platform": "android-x64",
        "category": "mobile",
        "ephemeral": false,
        "isConnected": true,
        "capabilities": {
          "hotReload": true,
          "hotRestart": true,
          "screenshot": true,
          "fastStart": false,
          "flutterExit": true,
          "hardwareRendering": true,
          "startPaused": true
        }
      }
    ]"#;

    #[test]
    fn parses_flutter_devices_machine_output() {
        let devices = parse_devices(DEVICES_JSON).unwrap();
        assert_eq!(devices.len(), 3);
        let linux = &devices[0];
        assert_eq!(linux.id, "linux");
        assert_eq!(linux.name, "Linux");
        assert_eq!(linux.platform_type, "linux");
        assert_eq!(linux.category.as_deref(), Some("desktop"));
        assert!(linux.is_connected);
        assert!(linux.is_runnable());
        assert!(linux.supports_hot_reload());
        assert!(!linux.capabilities.screenshot);
        assert!(linux.capabilities.fast_start);

        let web = &devices[1];
        assert!(web.ephemeral);
        assert!(!web.is_runnable());
        assert!(!web.supports_hot_reload());

        let android = &devices[2];
        assert!(android.is_emulator());
        assert_eq!(android.emulator_id.as_deref(), Some("Pixel_8_API_35"));
        assert_eq!(android.label(), "sdk gphone64 x86 64 (android-x64)");
    }

    #[test]
    fn tolerates_warning_lines_before_json() {
        let noisy = format!("Waiting for another flutter command to release the startup lock...\n{DEVICES_JSON}\n");
        let devices = parse_devices(&noisy).unwrap();
        assert_eq!(devices.len(), 3);
    }

    #[test]
    fn selects_preferred_then_physical_device() {
        let devices = parse_devices(DEVICES_JSON).unwrap();
        let chosen = select_device(&devices, Some("Pixel_8_API_35")).unwrap();
        // Emulator id is matched through the device's emulatorId.
        assert_eq!(chosen.id, "emulator-5554");

        let chosen = select_device(&devices, Some("emulator-5554")).unwrap();
        assert_eq!(chosen.id, "emulator-5554");

        let chosen = select_device(&devices, Some("sdk gphone64 x86 64")).unwrap();
        assert_eq!(chosen.id, "emulator-5554");

        let chosen = select_device(&devices, None).unwrap();
        assert_eq!(chosen.id, "linux");
    }

    #[test]
    fn selects_only_runnable_when_web_server_is_alone() {
        let devices = parse_devices(
            r#"[{"id":"web-server","name":"web-server","platform":"web-javascript","platformType":"web","ephemeral":true,"isConnected":true}]"#,
        )
        .unwrap();
        // Ephemeral devices are still connected, so they are the last resort.
        assert_eq!(select_device(&devices, None).unwrap().id, "web-server");
    }

    #[test]
    fn parses_emulators() {
        let emulators = parse_emulators(
            r#"[{"id":"Pixel_8_API_35","name":"Pixel 8 API 35","manufacturer":"Google","platform":"android"}]"#,
        )
        .unwrap();
        assert_eq!(emulators.len(), 1);
        assert_eq!(emulators[0].id, "Pixel_8_API_35");
        assert_eq!(emulators[0].label(), "Pixel 8 API 35 (Pixel_8_API_35)");
    }

    #[test]
    fn rejects_malformed_entries() {
        assert!(parse_devices("not json").is_err());
        assert!(parse_devices(r#"[{"name":"missing id"}]"#).is_err());
        assert!(parse_devices(r#"{"message":"boom"}"#).is_err());
    }
}

//! Flutter DevTools URL handling.
//!
//! The Flutter tool announces a DevTools base URL through the `app.devTools`
//! event (or WebSocket-only tools via `app.debugPort`). DevTools pages use hash
//! routes with the VM Service URI and optional isolate id as query parameters:
//!
//! ```text
//! http://127.0.0.1:9100/#/inspector?uri=ws%3A%2F%2F127.0.0.1%3A4321%2Fws&isolateId=isolates%2F1
//! ```

use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum DevToolsError {
    #[error("invalid DevTools URL `{0}`")]
    InvalidUrl(String),
    #[error("unsupported DevTools URL scheme `{0}` (expected http or https)")]
    UnsupportedScheme(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevToolsPage {
    Inspector,
    Performance,
    Debugger,
    Logging,
    Network,
    Memory,
    WidgetInspector,
}

impl DevToolsPage {
    pub const ALL: [DevToolsPage; 6] = [
        Self::Inspector,
        Self::Performance,
        Self::Debugger,
        Self::Logging,
        Self::Network,
        Self::Memory,
    ];

    /// Route segment used in DevTools hash URLs.
    pub fn route(self) -> &'static str {
        match self {
            Self::Inspector => "inspector",
            Self::Performance => "performance",
            Self::Debugger => "debugger",
            Self::Logging => "logging",
            Self::Network => "network",
            Self::Memory => "memory",
            // The widget inspector lives in the inspector page; this alias is
            // accepted when parsing links produced by other IDEs.
            Self::WidgetInspector => "inspector",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Inspector => "Widget Inspector",
            Self::Performance => "Performance",
            Self::Debugger => "Debugger",
            Self::Logging => "Logging",
            Self::Network => "Network",
            Self::Memory => "Memory",
            Self::WidgetInspector => "Widget Inspector",
        }
    }

    pub fn from_route(route: &str) -> Option<Self> {
        match route.trim_matches('/') {
            "inspector" | "widget_inspector" => Some(Self::Inspector),
            "performance" => Some(Self::Performance),
            "debugger" => Some(Self::Debugger),
            "logging" => Some(Self::Logging),
            "network" => Some(Self::Network),
            "memory" => Some(Self::Memory),
            _ => None,
        }
    }
}

/// Parsed representation of a DevTools (deep) link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevToolsLink {
    /// Scheme + authority + path without query/fragment, e.g.
    /// `http://127.0.0.1:9100`.
    pub base: String,
    pub page: Option<DevToolsPage>,
    pub vm_service_uri: Option<String>,
    pub isolate_id: Option<String>,
}

impl DevToolsLink {
    pub fn to_url(&self) -> String {
        match self.page {
            Some(page) => deep_link_url(
                &self.base,
                page,
                self.vm_service_uri.as_deref(),
                self.isolate_id.as_deref(),
            )
            .unwrap_or_else(|| self.base.clone()),
            None => match self.vm_service_uri.as_deref() {
                Some(vm_uri) => {
                    let mut url = Url::parse(&self.base).ok();
                    if let Some(url) = url.as_mut() {
                        url.query_pairs_mut().append_pair("uri", vm_uri);
                        url.to_string()
                    } else {
                        self.base.clone()
                    }
                }
                None => self.base.clone(),
            },
        }
    }
}

/// Validate a DevTools URL and strip nothing (returns the original string).
pub fn sanitize_devtools_uri(uri: &str) -> Result<String, DevToolsError> {
    let trimmed = uri.trim();
    let url = Url::parse(trimmed).map_err(|_| DevToolsError::InvalidUrl(trimmed.to_string()))?;
    match url.scheme() {
        "http" | "https" => Ok(trimmed.to_string()),
        scheme => Err(DevToolsError::UnsupportedScheme(scheme.to_string())),
    }
}

/// Parse a DevTools base or deep link.
pub fn parse_link(uri: &str) -> Result<DevToolsLink, DevToolsError> {
    let url = Url::parse(uri.trim()).map_err(|_| DevToolsError::InvalidUrl(uri.to_string()))?;
    match url.scheme() {
        "http" | "https" => {}
        scheme => return Err(DevToolsError::UnsupportedScheme(scheme.to_string())),
    }

    let mut base = url.clone();
    base.set_query(None);
    base.set_fragment(None);
    let base = base.to_string();

    let mut vm_service_uri = query_param(&url, "uri");
    let mut isolate_id = query_param(&url, "isolateId").or_else(|| query_param(&url, "isolate"));

    let mut page = None;
    if let Some(fragment) = url.fragment() {
        let fragment = fragment.trim_start_matches('/');
        let (route, query) = fragment.split_once('?').unwrap_or((fragment, ""));
        if !route.is_empty() {
            page = DevToolsPage::from_route(route);
        }
        if !query.is_empty() {
            for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
                match key.as_ref() {
                    "uri" if vm_service_uri.is_none() => vm_service_uri = Some(value.into_owned()),
                    "isolateId" | "isolate" if isolate_id.is_none() => {
                        isolate_id = Some(value.into_owned())
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(DevToolsLink {
        base,
        page,
        vm_service_uri,
        isolate_id,
    })
}

fn query_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Build a link to a specific DevTools page.
///
/// `vm_service_ws_uri` and `isolate_id` are taken from the arguments when
/// supplied, otherwise inherited from the base URL's `uri=` query parameter.
pub fn deep_link_url(
    base_or_link: &str,
    page: DevToolsPage,
    vm_service_ws_uri: Option<&str>,
    isolate_id: Option<&str>,
) -> Option<String> {
    let link = parse_link(base_or_link).ok()?;
    let vm_uri = vm_service_ws_uri
        .filter(|u| !u.trim().is_empty())
        .map(str::to_owned)
        .or(link.vm_service_uri);
    let isolate = isolate_id
        .filter(|i| !i.trim().is_empty())
        .map(str::to_owned)
        .or(link.isolate_id);

    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    if let Some(vm_uri) = vm_uri.as_deref() {
        serializer.append_pair("uri", vm_uri);
    }
    if let Some(isolate) = isolate.as_deref() {
        serializer.append_pair("isolateId", isolate);
    }
    let query = serializer.finish();

    let mut url = Url::parse(&link.base).ok()?;
    let fragment = if query.is_empty() {
        format!("/{}", page.route())
    } else {
        format!("/{}?{}", page.route(), query)
    };
    url.set_fragment(Some(&fragment));
    Some(url.to_string())
}

/// Fallback DevTools URL when only a VM Service WebSocket URI is known.
///
/// Flutter normally hosts DevTools at `http://127.0.0.1:9100` when DDS starts
/// it automatically. This constructs the conventional URL for that server.
pub fn devtools_from_vm_service(vm_service_ws_uri: &str) -> Option<String> {
    let url = Url::parse(vm_service_ws_uri.trim()).ok()?;
    if !matches!(url.scheme(), "ws" | "wss") {
        return None;
    }
    Some(format!("http://127.0.0.1:9100/?uri={}", vm_service_ws_uri.trim()))
}

/// The homepage URL for DevTools connected to a VM Service.
pub fn home_url(
    devtools_base: Option<&str>,
    vm_service_ws_uri: Option<&str>,
) -> Option<String> {
    if let Some(base) = devtools_base.filter(|b| !b.trim().is_empty()) {
        let sanitized = sanitize_devtools_uri(base).ok()?;
        if let Ok(link) = parse_link(&sanitized) {
            if link.vm_service_uri.is_some() || vm_service_ws_uri.is_none() {
                return Some(sanitized);
            }
            return LinkBuilder::with_base(&link.base).build(vm_service_ws_uri, None);
        }
    }
    let vm = vm_service_ws_uri.filter(|u| !u.trim().is_empty())?;
    devtools_from_vm_service(vm)
}

struct LinkBuilder {
    base: String,
}

impl LinkBuilder {
    fn with_base(base: &str) -> Self {
        Self {
            base: base.to_string(),
        }
    }

    fn build(self, vm_service_ws_uri: Option<&str>, isolate_id: Option<&str>) -> Option<String> {
        let mut url = Url::parse(&self.base).ok()?;
        if let Some(vm_uri) = vm_service_ws_uri {
            url.query_pairs_mut().append_pair("uri", vm_uri);
        }
        if let Some(isolate) = isolate_id {
            url.query_pairs_mut().append_pair("isolateId", isolate);
        }
        Some(url.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_base_url_with_vm_service_query() {
        let link = parse_link("http://127.0.0.1:9100?uri=ws%3A%2F%2F127.0.0.1%3A4321%2Fws").unwrap();
        assert_eq!(link.base, "http://127.0.0.1:9100/?".trim_end_matches("?"));
        assert_eq!(link.page, None);
        assert_eq!(link.vm_service_uri.as_deref(), Some("ws://127.0.0.1:4321/ws"));
        assert_eq!(link.isolate_id, None);
    }

    #[test]
    fn builds_and_parses_inspector_deep_link() {
        let url = deep_link_url(
            "http://127.0.0.1:9100",
            DevToolsPage::Inspector,
            Some("ws://127.0.0.1:4321/ws"),
            Some("isolates/123"),
        )
        .unwrap();
        assert!(url.starts_with("http://127.0.0.1:9100/#/inspector?"));
        assert!(url.contains("isolateId=isolates%2F123"));

        let link = parse_link(&url).unwrap();
        assert_eq!(link.base, "http://127.0.0.1:9100/");
        assert_eq!(link.page, Some(DevToolsPage::Inspector));
        assert_eq!(link.vm_service_uri.as_deref(), Some("ws://127.0.0.1:4321/ws"));
        assert_eq!(link.isolate_id.as_deref(), Some("isolates/123"));

        // Round-trip through `to_url`.
        let rebuilt = link.to_url();
        let reparsed = parse_link(&rebuilt).unwrap();
        assert_eq!(reparsed, link);
    }

    #[test]
    fn inherits_vm_service_from_base_link() {
        let url = deep_link_url(
            "http://127.0.0.1:9100?uri=ws%3A%2F%2F127.0.0.1%3A5555%2Fws",
            DevToolsPage::Performance,
            None,
            Some("isolates/1"),
        )
        .unwrap();
        let link = parse_link(&url).unwrap();
        assert_eq!(link.page, Some(DevToolsPage::Performance));
        assert_eq!(link.vm_service_uri.as_deref(), Some("ws://127.0.0.1:5555/ws"));
        assert_eq!(link.isolate_id.as_deref(), Some("isolates/1"));
    }

    #[test]
    fn accepts_widget_inspector_route_alias() {
        let link = parse_link("http://localhost:9100/#/widget_inspector?uri=ws://127.0.0.1:1/ws").unwrap();
        assert_eq!(link.page, Some(DevToolsPage::Inspector));
        assert_eq!(DevToolsPage::from_route("inspector"), Some(DevToolsPage::Inspector));
        assert_eq!(DevToolsPage::from_route("unknown"), None);
        assert_eq!(DevToolsPage::WidgetInspector.route(), "inspector");
    }

    #[test]
    fn all_pages_build_valid_links() {
        for page in DevToolsPage::ALL {
            let url = deep_link_url(
                "https://devtools.example.test/subpath",
                page,
                Some("wss://host/ws"),
                None,
            )
            .unwrap();
            assert!(url.starts_with("https://devtools.example.test/subpath#/"));
            let link = parse_link(&url).unwrap();
            assert_eq!(link.page, Some(page));
            assert_eq!(link.vm_service_uri.as_deref(), Some("wss://host/ws"));
            assert_eq!(link.isolate_id, None);
        }
    }

    #[test]
    fn rejects_unsafe_urls() {
        assert!(matches!(
            sanitize_devtools_uri("javascript:alert(1)"),
            Err(DevToolsError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            parse_link("file:///etc/passwd"),
            Err(DevToolsError::UnsupportedScheme(_))
        ));
        assert!(matches!(sanitize_devtools_uri("not a url"), Err(DevToolsError::InvalidUrl(_))));
        assert!(deep_link_url("ftp://host", DevToolsPage::Inspector, None, None).is_none());
    }

    #[test]
    fn home_url_and_fallback() {
        assert_eq!(
            home_url(Some("http://127.0.0.1:9100?uri=ws://127.0.0.1:2/ws"), None).as_deref(),
            Some("http://127.0.0.1:9100?uri=ws://127.0.0.1:2/ws")
        );
        assert_eq!(
            home_url(None, Some("ws://127.0.0.1:4321/ws")).as_deref(),
            Some("http://127.0.0.1:9100/?uri=ws://127.0.0.1:4321/ws")
        );
        let combined = home_url(Some("http://127.0.0.1:9100"), Some("ws://127.0.0.1:4321/ws")).unwrap();
        assert!(combined.contains("uri=ws%3A%2F%2F127.0.0.1%3A4321%2Fws"));
        assert_eq!(home_url(None, None), None);
        assert_eq!(home_url(Some("javascript:x"), Some("ws://x")), None);
    }
}

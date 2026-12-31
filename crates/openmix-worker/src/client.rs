//! HTTP client for the local analysis worker.
//!
//! The worker is an *optional* process: it reads the user's audio files, so it
//! may be missing, still booting, or killed. Every failure here is typed so the
//! pipeline can degrade ("no stems", "no analysis") instead of throwing into
//! the UI. Nothing in this client blocks playback.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::types::{AnalysisResult, SeparateRequest, SeparateResult, WorkerCapabilities, WorkerHealth};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerErrorKind {
    /// Worker is not reachable (not started, crashed, wrong port).
    Unavailable,
    /// Worker is up but stem separation cannot run (missing model, no torch).
    StemsUnavailable,
    /// Any other HTTP-level failure.
    Http,
    /// Body was not readable JSON.
    Unreadable,
    /// Caller input mistake (empty path, non-loopback url).
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerError {
    pub kind: WorkerErrorKind,
    pub status: Option<u16>,
    pub message: String,
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for WorkerError {}

/// Transport seam: JSON over HTTP POST/GET. `ReqwestTransport` for production,
/// canned maps in tests.
pub trait Transport: Send + Sync {
    fn request(&self, method: &str, url: &str, json_body: Option<Value>) -> Result<(u16, String, String), WorkerError>;
}

pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
}

impl ReqwestTransport {
    pub fn new(timeout: Duration) -> Self {
        Self {
            client: reqwest::blocking::Client::builder()
                .timeout(timeout)
                .build()
                .expect("reqwest client"),
        }
    }
}

impl Transport for ReqwestTransport {
    fn request(&self, method: &str, url: &str, json_body: Option<Value>) -> Result<(u16, String, String), WorkerError> {
        let mut builder = match method {
            "GET" => self.client.get(url),
            "POST" => self.client.post(url),
            other => return Err(WorkerError { kind: WorkerErrorKind::Invalid, status: None, message: format!("bad method {other}") }),
        };
        if let Some(body) = json_body {
            builder = builder.json(&body);
        }
        let response = builder.header("accept", "application/json").send().map_err(|error| WorkerError {
            kind: WorkerErrorKind::Unavailable,
            status: None,
            message: format!("analysis worker unreachable: {error}"),
        })?;
        let status = response.status().as_u16();
        let reason = response.status().canonical_reason().unwrap_or("").to_string();
        let text = response.text().unwrap_or_default();
        Ok((status, reason, text))
    }
}

pub struct WorkerClient {
    base_url: String,
    transport: Arc<dyn Transport>,
}

impl WorkerClient {
    /// `base_url` must be loopback: the worker reads private files, so it must
    /// never be pointed at a remote host by accident (same guard as the TS client).
    pub fn new(base_url: &str, transport: Arc<dyn Transport>) -> Result<Self, WorkerError> {
        let trimmed = base_url.trim_end_matches('/');
        let rest = trimmed
            .strip_prefix("http://")
            .or_else(|| trimmed.strip_prefix("http://[::]:"));
        let ok = rest.is_some_and(|rest| {
            let host = rest.split("://").next().unwrap_or("");
            let host = host.split('/').next().unwrap_or("");
            let host = host.split(':').next().unwrap_or("");
            matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
        });
        if !ok {
            return Err(WorkerError {
                kind: WorkerErrorKind::Invalid,
                status: None,
                message: format!("analysis worker must be reached over loopback, got {base_url}"),
            });
        }
        Ok(Self { base_url: trimmed.to_string(), transport })
    }

    pub fn health(&self) -> Result<WorkerHealth, WorkerError> {
        self.request("GET", "/healthz", None)
    }

    pub fn capabilities(&self) -> Result<WorkerCapabilities, WorkerError> {
        self.request("GET", "/capabilities", None)
    }

    /// BPM, key and the starting beat grid for a decoded file on disk.
    pub fn analyze(&self, path: &str, sample_rate: Option<u32>, max_duration_sec: Option<f64>) -> Result<AnalysisResult, WorkerError> {
        if path.trim().is_empty() {
            return Err(WorkerError { kind: WorkerErrorKind::Invalid, status: None, message: "analyze requires a file path".into() });
        }
        let mut body = serde_json::json!({ "path": path });
        if let Some(rate) = sample_rate {
            body["sampleRate"] = Value::from(rate);
        }
        if let Some(seconds) = max_duration_sec {
            body["maxDurationSec"] = Value::from(seconds);
        }
        self.request("POST", "/analyze", Some(body))
    }

    pub fn separate(&self, request: &SeparateRequest) -> Result<SeparateResult, WorkerError> {
        if request.path.trim().is_empty() || request.out_dir.trim().is_empty() {
            return Err(WorkerError {
                kind: WorkerErrorKind::Invalid,
                status: None,
                message: "separate requires both path and outDir".into(),
            });
        }
        self.request("POST", "/separate", Some(serde_json::to_value(request).expect("serializable")))
    }

    /// True only when the worker reports a runnable stem backend.
    pub fn stems_available(&self) -> bool {
        self.capabilities().is_ok_and(|capabilities| capabilities.stems)
    }

    fn request<T: serde::de::DeserializeOwned>(&self, method: &str, path: &str, body: Option<Value>) -> Result<T, WorkerError> {
        let (status, reason, text) = self.transport.request(method, &format!("{}{path}", self.base_url), body)?;
        let parsed: Option<Value> = if text.is_empty() { None } else { serde_json::from_str(&text).ok() };
        if status == 503 {
            return Err(WorkerError { kind: WorkerErrorKind::StemsUnavailable, status: Some(503), message: extract_detail(&parsed, &text, &reason) });
        }
        if !(200..300).contains(&status) {
            return Err(WorkerError {
                kind: WorkerErrorKind::Http,
                status: Some(status),
                message: format!("analysis worker returned {status}: {}", extract_detail(&parsed, &text, &reason)),
            });
        }
        let value = parsed.ok_or_else(|| WorkerError {
            kind: WorkerErrorKind::Unreadable,
            status: Some(status),
            message: "analysis worker returned an unreadable body".into(),
        })?;
        serde_json::from_value(value).map_err(|error| WorkerError {
            kind: WorkerErrorKind::Unreadable,
            status: Some(status),
            message: format!("analysis worker payload mismatch: {error}"),
        })
    }
}

/// FastAPI puts the human message in `detail` (string or validation array).
fn extract_detail(body: &Option<Value>, text: &str, reason: &str) -> String {
    if let Some(value) = body {
        if let Some(detail) = value.get("detail") {
            match detail {
                Value::String(text) => return text.clone(),
                Value::Array(items) => {
                    if let Some(first) = items.first() {
                        return first.to_string();
                    }
                }
                other => return other.to_string(),
            }
        }
    }
    let fallback: String = text.chars().take(200).collect();
    if fallback.is_empty() {
        reason.to_string()
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Device;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct Stub {
        routes: HashMap<String, (u16, String)>,
        seen: Mutex<Vec<(String, String, Option<Value>)>>,
    }

    impl Transport for Stub {
        fn request(&self, method: &str, url: &str, json_body: Option<Value>) -> Result<(u16, String, String), WorkerError> {
            self.seen.lock().unwrap().push((method.to_string(), url.to_string(), json_body));
            // match by trailing route name
            let route = match url.rsplit_once('/').map(|(_, tail)| tail) {
                Some("healthz") if method == "GET" => "/healthz",
                Some("capabilities") if method == "GET" => "/capabilities",
                Some("analyze") if method == "POST" => "/analyze",
                Some("separate") if method == "POST" => "/separate",
                _ => "unknown",
            };
            self.routes
                .get(route)
                .cloned()
                .map(|(status, body)| (status, "reason".to_string(), body))
                .ok_or_else(|| WorkerError { kind: WorkerErrorKind::Unavailable, status: None, message: format!("no canned route {route}") })
        }
    }

    fn client(routes: HashMap<String, (u16, String)>) -> WorkerClient {
        WorkerClient::new("http://127.0.0.1:8765", Arc::new(Stub { routes, seen: Mutex::new(Vec::new()) })).unwrap()
    }

    #[test]
    fn refuses_non_loopback_urls() {
        assert!(WorkerClient::new("https://evil.example", Arc::new(Stub { routes: HashMap::new(), seen: Mutex::new(Vec::new()) })).is_err());
        assert!(WorkerClient::new("http://127.0.0.1:8765", Arc::new(Stub { routes: HashMap::new(), seen: Mutex::new(Vec::new()) })).is_ok());
        assert!(WorkerClient::new("http://localhost:9/", Arc::new(Stub { routes: HashMap::new(), seen: Mutex::new(Vec::new()) })).is_ok());
    }

    #[test]
    fn health_and_capabilities_round_trip() {
        let mut routes = HashMap::new();
        routes.insert(
            "/healthz".to_string(),
            (200, r#"{"status":"ok","version":"0.1.0","analysisVersion":"openmix-analysis-1"}"#.to_string()),
        );
        routes.insert(
            "/capabilities".to_string(),
            (200, r#"{"ffmpeg":true,"ffprobe":true,"numpy":true,"torch":true,"demucs":true,"device":"cuda","stems":true,"realtime":false,"reasons":[]}"#.to_string()),
        );
        let client = client(routes);
        let health = client.health().unwrap();
        assert_eq!(health.analysis_version, "openmix-analysis-1");
        let caps = client.capabilities().unwrap();
        assert_eq!(caps.device, Some(Device::Cuda));
        assert!(client.stems_available());
    }

    #[test]
    fn status_503_becomes_stems_unavailable() {
        let mut routes = HashMap::new();
        routes.insert("/separate".to_string(), (503, r#"{"detail":"stem separation unavailable: torch not installed"}"#.to_string()));
        let error = client(routes)
            .separate(&SeparateRequest { path: "C:\\a.mp3".into(), out_dir: "C:\\out".into(), model: None, vocal_only: None })
            .unwrap_err();
        assert_eq!(error.kind, WorkerErrorKind::StemsUnavailable);
        assert_eq!(error.status, Some(503));
        assert!(error.message.contains("torch not installed"));
    }

    #[test]
    fn status_422_validation_array_is_flattened() {
        let mut routes = HashMap::new();
        routes.insert(
            "/analyze".to_string(),
            (422, r#"{"detail":[{"loc":["body","path"],"msg":"field required","type":"missing"}]}"#.to_string()),
        );
        let error = client(routes).analyze("x", None, None).unwrap_err();
        assert_eq!(error.kind, WorkerErrorKind::Http);
        assert_eq!(error.status, Some(422));
        assert!(error.message.contains("field required"), "{}", error.message);
    }

    #[test]
    fn garbage_body_is_not_silently_accepted() {
        let mut routes = HashMap::new();
        routes.insert("/capabilities".to_string(), (200, "<html>proxy error</html>".to_string()));
        let error = client(routes).capabilities().unwrap_err();
        assert_eq!(error.kind, WorkerErrorKind::Unreadable);
    }

    #[test]
    fn input_validation_before_the_network() {
        let routes = HashMap::new();
        let client = client(routes);
        assert_eq!(client.analyze("  ", None, None).unwrap_err().kind, WorkerErrorKind::Invalid);
        let stub_error = client
            .separate(&SeparateRequest { path: "".into(), out_dir: "x".into(), model: None, vocal_only: None })
            .unwrap_err();
        assert_eq!(stub_error.kind, WorkerErrorKind::Invalid);
    }

    #[test]
    fn stems_available_false_when_worker_is_down() {
        let client = client(HashMap::new()); // every route yields Unavailable
        assert!(!client.stems_available());
    }
}

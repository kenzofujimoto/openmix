//! HTTP JSON plumbing shared by every networked source.
//!
//! The fetcher is an injectable trait so provider logic is unit-testable with
//! canned payloads and zero network — the same pattern the TypeScript version
//! used with an injected `fetch`.

use std::thread;
use std::time::{Duration, Instant};

use openmix_core::types::SourceError;
use serde_json::Value;

/// Fetch a URL and parse a JSON body. Implementations must be Send+Sync.
pub trait JsonFetcher: Send + Sync {
    /// Err carries the human-readable failure (HTTP status, timeout, bad JSON).
    fn get_json(&self, url: &str) -> Result<Value, SourceError>;
}

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_RETRIES: u32 = 1;
pub const DEFAULT_RETRY_BASE: Duration = Duration::from_millis(300);

pub struct ReqwestFetcher {
    client: reqwest::blocking::Client,
    retries: u32,
    retry_base: Duration,
    source: String,
}

impl ReqwestFetcher {
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            // reqwest::blocking builds its own runtime internally.
            client: reqwest::blocking::Client::builder()
                .timeout(DEFAULT_TIMEOUT)
                .user_agent(concat!("openmix/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("reqwest client"),
            retries: DEFAULT_RETRIES,
            retry_base: DEFAULT_RETRY_BASE,
            source: source.into(),
        }
    }
}

impl JsonFetcher for ReqwestFetcher {
    fn get_json(&self, url: &str) -> Result<Value, SourceError> {
        let mut attempt = 0u32;
        loop {
            let result = self
                .client
                .get(url)
                .header(reqwest::header::ACCEPT, "application/json")
                .send();
            match result {
                Ok(response) => {
                    let status = response.status();
                    if status.is_success() {
                        let text = read_body(response, &self.source)?;
                        return serde_json::from_str::<Value>(&text)
                            .map_err(|error| SourceError::new(&self.source, format!("response was not valid JSON: {error}")));
                    }
                    let retryable = status.as_u16() == 429 || status.is_server_error();
                    if retryable && attempt < self.retries {
                        attempt += 1;
                        let wait = retry_after_or_backoff(response.headers().get("retry-after"), self.retry_base, attempt);
                        thread::sleep(wait);
                        continue;
                    }
                    return Err(SourceError::new(&self.source, format!("HTTP {status} for {url}")));
                }
                Err(error) => {
                    if attempt < self.retries {
                        attempt += 1;
                        thread::sleep(self.retry_base * 2u32.pow(attempt - 1));
                        continue;
                    }
                    return Err(SourceError::new(&self.source, format!("request failed: {error}")));
                }
            }
        }
    }
}

fn read_body(response: reqwest::blocking::Response, source: &str) -> Result<String, SourceError> {
    response.text().map_err(|error| SourceError::new(source, format!("unreadable body: {error}")))
}

fn retry_after_or_backoff(header: Option<&reqwest::header::HeaderValue>, base: Duration, attempt: u32) -> Duration {
    let seconds = header
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(|secs| Duration::from_secs(secs));
    seconds.unwrap_or_else(|| base * 2u32.pow(attempt - 1))
}

/// Build `base+path?k=v&k2=v2` with percent-encoding. `None` values are skipped.
pub fn build_url(base: &str, path: &str, params: &[(&str, Option<String>)]) -> String {
    let trimmed_base = base.trim_end_matches('/');
    let mut url = if path.is_empty() {
        trimmed_base.to_string()
    } else if path.starts_with('/') {
        format!("{trimmed_base}{path}")
    } else {
        format!("{trimmed_base}/{path}")
    };
    let query: Vec<String> = params
        .iter()
        .filter_map(|(key, value)| value.as_ref().map(|value| format!("{}={}", urlencode(key), urlencode(value))))
        .collect();
    if !query.is_empty() {
        url.push('?');
        url.push_str(&query.join("&"));
    }
    url
}

/// Minimal `application/x-www-form-urlencoded` escaping (spaces as %20).
pub fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_encodes_urls() {
        assert_eq!(
            build_url("https://api.x/v3.0/", "/tracks/", &[("q", Some("acid jazz".into())), ("skip", None)]),
            "https://api.x/v3.0/tracks/?q=acid%20jazz"
        );
        assert_eq!(build_url("https://api.x", "search", &[("q", Some("a+b&c".into()))]), "https://api.x/search?q=a%2Bb%26c");
    }

    #[test]
    fn percent_encodes_reserved_bytes() {
        assert_eq!(urlencode("é& x"), "%C3%A9%26%20x");
    }
}

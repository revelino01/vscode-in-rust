//! Native Rust HTTP/TLS transport powered by `reqwest` + `rustls` (zero external `curl` binary).
//!
//! Honors VS Code's `http.proxy`, `http.proxyStrictSSL`, `http.proxyAuthorization`,
//! `http.proxySupport`, `http.noProxy` settings and standard environment variables
//! (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`).

use super::types::MarketplaceError;
use parking_lot::Mutex;
use rustcode_platform::configuration::ConfigurationService;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Default maximum response body size (256 MiB) guarding against unbounded downloads.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 256 * 1024 * 1024;
/// Default `User-Agent` header sent on marketplace requests.
pub const DEFAULT_USER_AGENT: &str = "RustCode/1.0";

/// HTTP response including status code and optional `Content-Type` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// Pluggable async HTTP transport trait (exported as both `HttpTransport` and `MarketplaceHttpClient`).
pub trait HttpTransport: Send + Sync {
    fn get<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, MarketplaceError>>;

    fn get_with_meta<'a>(
        &'a self,
        url: &'a str,
    ) -> BoxFuture<'a, Result<HttpResponse, MarketplaceError>> {
        Box::pin(async move {
            let body = self.get(url).await?;
            Ok(HttpResponse {
                status: 200,
                content_type: None,
                body,
            })
        })
    }
}

pub use self::HttpTransport as MarketplaceHttpClient;

/// VS Code `http.proxySupport` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HttpProxySupport {
    #[default]
    Override,
    Fallback,
    On,
    Off,
}

impl HttpProxySupport {
    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "false" => Self::Off,
            "on" | "true" => Self::On,
            "fallback" => Self::Fallback,
            _ => Self::Override,
        }
    }
}

/// Configuration for [`ReqwestHttpClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientConfig {
    pub proxy: Option<String>,
    pub proxy_strict_ssl: bool,
    pub proxy_authorization: Option<String>,
    pub proxy_support: HttpProxySupport,
    pub no_proxy: Vec<String>,
    pub connect_timeout_secs: u64,
    pub timeout_secs: u64,
    pub max_redirects: usize,
    pub user_agent: String,
    pub max_response_bytes: usize,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            proxy: None,
            proxy_strict_ssl: true,
            proxy_authorization: None,
            proxy_support: HttpProxySupport::Override,
            no_proxy: read_env_no_proxy(),
            connect_timeout_secs: 10,
            timeout_secs: 90,
            max_redirects: 10,
            user_agent: DEFAULT_USER_AGENT.to_string(),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }
}

fn read_non_empty_env(keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn read_env_no_proxy() -> Vec<String> {
    read_non_empty_env(&["NO_PROXY", "no_proxy"])
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn read_no_proxy_setting(config: &ConfigurationService) -> Vec<String> {
    let mut out = Vec::new();
    match config.get_value("http.noProxy") {
        Some(serde_json::Value::Array(arr)) => {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(s.to_string());
                }
            }
        }
        Some(serde_json::Value::String(s)) => {
            for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                out.push(part.to_string());
            }
        }
        _ => {}
    }
    for env_entry in read_env_no_proxy() {
        if !out
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&env_entry))
        {
            out.push(env_entry);
        }
    }
    out
}

impl HttpClientConfig {
    /// Populate HTTP/proxy/TLS settings from VS Code-compatible [`ConfigurationService`] keys
    /// (`http.proxy`, `http.proxyStrictSSL`, `http.proxyAuthorization`, `http.proxySupport`,
    /// `http.noProxy`) merged with standard proxy environment variables.
    pub fn from_configuration(config: &ConfigurationService) -> Self {
        let proxy = config
            .get::<String>("http.proxy")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let proxy_strict_ssl = config.get::<bool>("http.proxyStrictSSL").unwrap_or(true);
        let proxy_authorization = config
            .get::<String>("http.proxyAuthorization")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let proxy_support = config
            .get::<String>("http.proxySupport")
            .map(|s| HttpProxySupport::from_config_str(&s))
            .unwrap_or_default();
        let no_proxy = read_no_proxy_setting(config);

        Self {
            proxy,
            proxy_strict_ssl,
            proxy_authorization,
            proxy_support,
            no_proxy,
            ..Self::default()
        }
    }

    /// Resolve the active proxy URL honoring `proxy_support` and environment fallbacks.
    pub fn effective_proxy_url(&self) -> Option<String> {
        let env_proxy = read_non_empty_env(&[
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ]);
        match self.proxy_support {
            HttpProxySupport::Off => None,
            HttpProxySupport::Override | HttpProxySupport::On => {
                self.proxy.clone().or(env_proxy)
            }
            HttpProxySupport::Fallback => env_proxy.or_else(|| self.proxy.clone()),
        }
    }

    /// Check whether `url` matches any `http.noProxy` / `NO_PROXY` bypass pattern.
    pub fn should_bypass_proxy(&self, url: &str) -> bool {
        if self.proxy_support == HttpProxySupport::Off || self.no_proxy.is_empty() {
            return self.proxy_support == HttpProxySupport::Off;
        }
        let Ok(parsed) = reqwest::Url::parse(url) else {
            return false;
        };
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let host_low = host.trim_matches(['[', ']']).to_ascii_lowercase();
        let port = parsed.port_or_known_default();

        for raw_rule in &self.no_proxy {
            let rule = raw_rule.trim().to_ascii_lowercase();
            if rule.is_empty() {
                continue;
            }
            if rule == "*" {
                return true;
            }
            let (rule_host, rule_port) = if let Some((h, p)) = rule.rsplit_once(':') {
                if !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) {
                    (h, p.parse::<u16>().ok())
                } else {
                    (rule.as_str(), None)
                }
            } else {
                (rule.as_str(), None)
            };
            if let Some(rp) = rule_port {
                if port != Some(rp) {
                    continue;
                }
            }
            let normalized_rule = rule_host
                .trim_start_matches("*.")
                .trim_start_matches('.')
                .trim_matches(['[', ']']);
            if normalized_rule.is_empty() {
                continue;
            }
            if host_low == normalized_rule
                || host_low
                    .strip_suffix(normalized_rule)
                    .is_some_and(|prefix| prefix.ends_with('.'))
            {
                return true;
            }
        }
        false
    }
}

/// Validate that a marketplace URL uses strictly `http://` or `https://` with no control chars.
pub fn validate_http_url(url: &str) -> Result<reqwest::Url, MarketplaceError> {
    if url.chars().any(char::is_control) {
        return Err(MarketplaceError::Http(format!(
            "Invalid marketplace URL '{}': contains control characters",
            url
        )));
    }
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(MarketplaceError::Http(
            "Invalid marketplace URL: cannot be empty".to_string(),
        ));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| MarketplaceError::Http(format!("Malformed URL '{}': {}", trimmed, e)))?;
    match parsed.scheme() {
        "https" | "http" => Ok(parsed),
        scheme => Err(MarketplaceError::Http(format!(
            "Unsupported URL scheme '{}' in '{}': only http and https are permitted",
            scheme, trimmed
        ))),
    }
}

/// Native Rust HTTP/TLS client backed by `reqwest` + `rustls`.
#[derive(Clone)]
pub struct ReqwestHttpClient {
    config: HttpClientConfig,
    client: reqwest::Client,
}

impl std::fmt::Debug for ReqwestHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReqwestHttpClient")
            .field("proxy_configured", &self.config.proxy.is_some())
            .field("proxy_strict_ssl", &self.config.proxy_strict_ssl)
            .field("proxy_support", &self.config.proxy_support)
            .field("no_proxy", &self.config.no_proxy)
            .field("connect_timeout_secs", &self.config.connect_timeout_secs)
            .field("timeout_secs", &self.config.timeout_secs)
            .field("max_redirects", &self.config.max_redirects)
            .field("user_agent", &self.config.user_agent)
            .finish()
    }
}

fn build_reqwest_client(config: &HttpClientConfig) -> Result<reqwest::Client, MarketplaceError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(config.connect_timeout_secs.max(1)))
        .timeout(Duration::from_secs(config.timeout_secs.max(2)))
        .redirect(reqwest::redirect::Policy::limited(config.max_redirects))
        .user_agent(config.user_agent.as_str())
        .danger_accept_invalid_certs(!config.proxy_strict_ssl);

    match config.proxy_support {
        HttpProxySupport::Off => {
            builder = builder.no_proxy();
        }
        HttpProxySupport::Override | HttpProxySupport::On | HttpProxySupport::Fallback => {
            if let Some(proxy_url) = config.effective_proxy_url() {
                let mut proxy = reqwest::Proxy::all(&proxy_url).map_err(|e| {
                    MarketplaceError::Http(format!("Invalid http.proxy '{}': {}", proxy_url, e))
                })?;
                if let Some(auth) = config
                    .proxy_authorization
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let hv = reqwest::header::HeaderValue::from_str(auth).map_err(|e| {
                        MarketplaceError::Http(format!(
                            "Invalid http.proxyAuthorization header: {}",
                            e
                        ))
                    })?;
                    proxy = proxy.custom_http_auth(hv);
                }
                if !config.no_proxy.is_empty() {
                    let joined = config.no_proxy.join(",");
                    proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&joined));
                }
                builder = builder.proxy(proxy);
            }
        }
    }

    builder
        .build()
        .map_err(|e| MarketplaceError::Http(format!("Failed to initialize HTTP/TLS client: {}", e)))
}

impl ReqwestHttpClient {
    pub fn new() -> Self {
        let config = HttpClientConfig::default();
        let client = build_reqwest_client(&config).unwrap_or_else(|_| reqwest::Client::new());
        Self { config, client }
    }

    pub fn with_config(config: HttpClientConfig) -> Result<Self, MarketplaceError> {
        let client = build_reqwest_client(&config)?;
        Ok(Self { config, client })
    }

    pub fn from_configuration(config: &ConfigurationService) -> Result<Self, MarketplaceError> {
        Self::with_config(HttpClientConfig::from_configuration(config))
    }

    pub fn with_timeouts(connect_timeout_secs: u64, max_time_secs: u64) -> Self {
        let config = HttpClientConfig {
            connect_timeout_secs: connect_timeout_secs.max(1),
            timeout_secs: max_time_secs.max(2),
            ..HttpClientConfig::default()
        };
        let client = build_reqwest_client(&config).unwrap_or_else(|_| reqwest::Client::new());
        Self { config, client }
    }

    pub fn config(&self) -> &HttpClientConfig {
        &self.config
    }
}

impl Default for ReqwestHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

fn map_reqwest_error(err: reqwest::Error, url: &str) -> MarketplaceError {
    if err.is_timeout() {
        MarketplaceError::Http(format!("Marketplace request timed out for {}: {}", url, err))
    } else if err.is_connect() {
        MarketplaceError::Http(format!(
            "Unable to connect to marketplace (offline?): {}",
            err
        ))
    } else if err.is_redirect() {
        MarketplaceError::Http(format!("Too many redirects fetching {}: {}", url, err))
    } else {
        let msg = err.to_string();
        if msg.to_ascii_lowercase().contains("certificate")
            || msg.to_ascii_lowercase().contains("tls")
        {
            MarketplaceError::Http(format!(
                "TLS certificate verification failed for {} (check http.proxyStrictSSL): {}",
                url, msg
            ))
        } else {
            MarketplaceError::Http(format!("HTTP request failed for {}: {}", url, msg))
        }
    }
}

impl HttpTransport for ReqwestHttpClient {
    fn get<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, MarketplaceError>> {
        Box::pin(async move { Ok(self.get_with_meta(url).await?.body) })
    }

    fn get_with_meta<'a>(
        &'a self,
        url: &'a str,
    ) -> BoxFuture<'a, Result<HttpResponse, MarketplaceError>> {
        let url_owned = url.to_string();
        let client = self.client.clone();
        let max_bytes = self.config.max_response_bytes;
        Box::pin(async move {
            let parsed = validate_http_url(&url_owned)?;
            let mut resp = client
                .get(parsed)
                .send()
                .await
                .map_err(|e| map_reqwest_error(e, &url_owned))?;

            let status = resp.status();
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(MarketplaceError::NotFound(format!(
                    "Resource not found (HTTP 404): {}",
                    url_owned
                )));
            }
            if !status.is_success() {
                return Err(MarketplaceError::Http(format!(
                    "HTTP request failed (status {}): {}",
                    status.as_u16(),
                    url_owned
                )));
            }

            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_string());

            if let Some(len) = resp.content_length() {
                if len > max_bytes as u64 {
                    return Err(MarketplaceError::Http(format!(
                        "Response size {} bytes exceeds maximum allowed {} bytes for {}",
                        len, max_bytes, url_owned
                    )));
                }
            }

            let mut body = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| map_reqwest_error(e, &url_owned))?
            {
                if body.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(MarketplaceError::Http(format!(
                        "Response body exceeded maximum allowed {} bytes for {}",
                        max_bytes, url_owned
                    )));
                }
                body.extend_from_slice(&chunk);
            }

            Ok(HttpResponse {
                status: status.as_u16(),
                content_type,
                body,
            })
        })
    }
}

/// Backwards-compatible alias delegating entirely to native [`ReqwestHttpClient`]
/// (zero external `curl` binary invocation).
pub type CurlHttpTransport = ReqwestHttpClient;

#[derive(Clone)]
struct MockEntry {
    content_type: Option<String>,
    body: Vec<u8>,
}

/// In-memory mock HTTP transport for deterministic offline unit testing.
#[derive(Default)]
pub struct MockHttpTransport {
    responses: Mutex<HashMap<String, Result<MockEntry, String>>>,
    requested_urls: Mutex<Vec<String>>,
}

pub type MockHttpClient = MockHttpTransport;

impl MockHttpTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_response(&self, url: impl Into<String>, body: impl Into<Vec<u8>>) {
        self.responses.lock().insert(
            url.into(),
            Ok(MockEntry {
                content_type: None,
                body: body.into(),
            }),
        );
    }

    pub fn set_response_with_content_type(
        &self,
        url: impl Into<String>,
        content_type: impl Into<String>,
        body: impl Into<Vec<u8>>,
    ) {
        self.responses.lock().insert(
            url.into(),
            Ok(MockEntry {
                content_type: Some(content_type.into()),
                body: body.into(),
            }),
        );
    }

    pub fn set_error(&self, url: impl Into<String>, error_message: impl Into<String>) {
        self.responses
            .lock()
            .insert(url.into(), Err(error_message.into()));
    }

    pub fn requested_urls(&self) -> Vec<String> {
        self.requested_urls.lock().clone()
    }
}

impl HttpTransport for MockHttpTransport {
    fn get<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, MarketplaceError>> {
        Box::pin(async move { Ok(self.get_with_meta(url).await?.body) })
    }

    fn get_with_meta<'a>(
        &'a self,
        url: &'a str,
    ) -> BoxFuture<'a, Result<HttpResponse, MarketplaceError>> {
        self.requested_urls.lock().push(url.to_string());
        let guard = self.responses.lock();
        let res = match guard.get(url) {
            Some(Ok(entry)) => Ok(HttpResponse {
                status: 200,
                content_type: entry.content_type.clone(),
                body: entry.body.clone(),
            }),
            Some(Err(err)) => Err(MarketplaceError::Http(err.clone())),
            None => Err(MarketplaceError::NotFound(format!(
                "Mock URL not mapped: {}",
                url
            ))),
        };
        Box::pin(std::future::ready(res))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::configuration::ConfigurationTarget;
    use serde_json::json;

    #[test]
    fn test_http_client_config_honors_proxy_settings_and_no_proxy() {
        let cfg = ConfigurationService::new();
        cfg.update(
            "http.proxy",
            json!("http://proxy.corp.local:8080"),
            ConfigurationTarget::User,
        )
        .unwrap();
        cfg.update("http.proxyStrictSSL", json!(false), ConfigurationTarget::User)
            .unwrap();
        cfg.update(
            "http.proxyAuthorization",
            json!("Basic dXNlcjpwYXNz"),
            ConfigurationTarget::User,
        )
        .unwrap();
        cfg.update(
            "http.proxySupport",
            json!("override"),
            ConfigurationTarget::User,
        )
        .unwrap();
        cfg.update(
            "http.noProxy",
            json!(["localhost", ".internal.corp", "127.0.0.1:9000"]),
            ConfigurationTarget::User,
        )
        .unwrap();

        let http_cfg = HttpClientConfig::from_configuration(&cfg);
        assert_eq!(
            http_cfg.effective_proxy_url().as_deref(),
            Some("http://proxy.corp.local:8080")
        );
        assert!(!http_cfg.proxy_strict_ssl);
        assert_eq!(
            http_cfg.proxy_authorization.as_deref(),
            Some("Basic dXNlcjpwYXNz")
        );
        assert!(http_cfg.should_bypass_proxy("http://localhost:3000/api"));
        assert!(http_cfg.should_bypass_proxy("https://registry.internal.corp/vsix"));
        assert!(http_cfg.should_bypass_proxy("http://127.0.0.1:9000/pkg"));
        assert!(!http_cfg.should_bypass_proxy("http://127.0.0.1:8000/pkg"));
        assert!(!http_cfg.should_bypass_proxy("https://open-vsx.org/api/-/search"));

        // Building real ReqwestHttpClient succeeds offline with proxy + auth + strictSSL=false
        let client = ReqwestHttpClient::with_config(http_cfg).unwrap();
        assert!(!client.config().proxy_strict_ssl);

        // `proxySupport = "off"` disables proxy completely
        cfg.update("http.proxySupport", json!("off"), ConfigurationTarget::User)
            .unwrap();
        let off_cfg = HttpClientConfig::from_configuration(&cfg);
        assert_eq!(off_cfg.effective_proxy_url(), None);
        assert!(off_cfg.should_bypass_proxy("https://open-vsx.org/api"));
        let _off_client = ReqwestHttpClient::with_config(off_cfg).unwrap();

        // Reject invalid proxy auth header containing CRLF injection
        let mut bad_cfg = HttpClientConfig::from_configuration(&cfg);
        bad_cfg.proxy_support = HttpProxySupport::Override;
        bad_cfg.proxy = Some("http://proxy.corp.local:8080".to_string());
        bad_cfg.proxy_authorization = Some("Basic abc\r\nX-Injected: 1".to_string());
        assert!(ReqwestHttpClient::with_config(bad_cfg).is_err());

        // URL scheme validation
        assert!(validate_http_url("https://open-vsx.org/api").is_ok());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("https://open-vsx.org/\n").is_err());
    }
}

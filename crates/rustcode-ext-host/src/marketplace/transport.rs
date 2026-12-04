//! HTTP transport abstraction supporting pluggable implementations and mock testing.

use super::types::MarketplaceError;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait HttpTransport: Send + Sync {
    fn get<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, MarketplaceError>>;
}

/// In-memory mock HTTP transport for deterministic testing without network dependencies.
#[derive(Default)]
pub struct MockHttpTransport {
    responses: Mutex<HashMap<String, Result<Vec<u8>, String>>>,
}

impl MockHttpTransport {
    pub fn new() -> Self {
        Self {
            responses: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_response(&self, url: impl Into<String>, body: impl Into<Vec<u8>>) {
        self.responses
            .lock()
            .insert(url.into(), Ok(body.into()));
    }

    pub fn set_error(&self, url: impl Into<String>, error_message: impl Into<String>) {
        self.responses
            .lock()
            .insert(url.into(), Err(error_message.into()));
    }
}

impl HttpTransport for MockHttpTransport {
    fn get<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, MarketplaceError>> {
        let guard = self.responses.lock();
        let res = match guard.get(url) {
            Some(Ok(bytes)) => Ok(bytes.clone()),
            Some(Err(err)) => Err(MarketplaceError::Http(err.clone())),
            None => Err(MarketplaceError::NotFound(format!("Mock URL not mapped: {}", url))),
        };
        Box::pin(std::future::ready(res))
    }
}

/// Lightweight Curl-backed HTTP transport utilizing pre-installed `curl` utility.
///
/// Uses strict connect and total timeouts, redirect caps, `kill_on_drop(true)`, and
/// `CREATE_NO_WINDOW` on Windows so requests never flash a console window or hang forever.
pub struct CurlHttpTransport {
    connect_timeout_secs: u64,
    max_time_secs: u64,
}

impl CurlHttpTransport {
    pub fn new() -> Self {
        Self {
            connect_timeout_secs: 10,
            max_time_secs: 90,
        }
    }

    pub fn with_timeouts(connect_timeout_secs: u64, max_time_secs: u64) -> Self {
        Self {
            connect_timeout_secs: connect_timeout_secs.max(1),
            max_time_secs: max_time_secs.max(2),
        }
    }
}

impl Default for CurlHttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpTransport for CurlHttpTransport {
    fn get<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Vec<u8>, MarketplaceError>> {
        let url_owned = url.to_string();
        let connect_timeout = self.connect_timeout_secs;
        let max_time = self.max_time_secs;
        Box::pin(async move {
            let connect_arg = connect_timeout.to_string();
            let max_arg = max_time.to_string();
            let mut cmd = tokio::process::Command::new("curl");
            cmd.args([
                "-sS",
                "-L",
                "--max-redirs",
                "10",
                "--fail",
                "--connect-timeout",
                &connect_arg,
                "--max-time",
                &max_arg,
                "--user-agent",
                "RustCode/1.0",
                "--",
                &url_owned,
            ]);
            cmd.kill_on_drop(true);
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }

            let hard_timeout = std::time::Duration::from_secs(max_time.saturating_add(5));
            let output = tokio::time::timeout(hard_timeout, cmd.output())
                .await
                .map_err(|_| {
                    MarketplaceError::Http(format!(
                        "Marketplace request timed out after {}s",
                        max_time
                    ))
                })?
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        MarketplaceError::Http(
                            "Required HTTP tool 'curl' was not found in PATH".to_string(),
                        )
                    } else {
                        MarketplaceError::Http(format!("Failed to execute curl: {}", e))
                    }
                })?;

            if !output.status.success() {
                let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let code = output.status.code();
                if code == Some(22) && err_msg.contains("404") {
                    return Err(MarketplaceError::NotFound(format!(
                        "Resource not found (HTTP 404): {}",
                        url_owned
                    )));
                }
                let friendly = match code {
                    Some(6) => format!("Unable to resolve marketplace host (offline?): {}", err_msg),
                    Some(7) => format!("Unable to connect to marketplace (offline?): {}", err_msg),
                    Some(28) => format!("Marketplace request timed out: {}", err_msg),
                    _ => format!("HTTP request failed (curl exit {:?}): {}", code, err_msg),
                };
                return Err(MarketplaceError::Http(friendly));
            }

            Ok(output.stdout)
        })
    }
}

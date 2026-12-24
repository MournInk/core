//! Tuned HTTP client with mirror failover and retry.
//!
//! All network traffic of the launcher funnels through [`HttpClient`], which owns
//! a single `reqwest::Client`. One client means one connection pool: keep-alive
//! is reused across the tens of thousands of asset requests in a full install
//! instead of paying a TCP+TLS handshake per file.

use crate::error::{Error, Result};
use crate::net::mirror::Mirrors;
use serde::de::DeserializeOwned;
use std::time::Duration;

/// Default user agent (`mcl-core/<version>`).
pub fn default_user_agent() -> String {
    format!("mcl-core/{} (Rust)", crate::VERSION)
}

/// Knobs for the HTTP layer.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    /// User-Agent header.
    pub user_agent: String,
    /// Idle connections kept per host.
    pub pool_max_idle_per_host: usize,
    /// Idle connection timeout.
    pub pool_idle_timeout: Duration,
    /// TCP connect timeout.
    pub connect_timeout: Duration,
    /// Whole-request timeout.
    pub request_timeout: Duration,
    /// Mirror configuration.
    pub mirrors: Mirrors,
    /// Accept compressed metadata responses (gzip).
    pub gzip: bool,
    /// Additional CA bundle in PEM format (for corporate MITM proxies).
    pub extra_root_pem: Option<Vec<u8>>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            user_agent: default_user_agent(),
            pool_max_idle_per_host: 64,
            pool_idle_timeout: Duration::from_secs(90),
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(300),
            mirrors: Mirrors::default(),
            gzip: true,
            extra_root_pem: None,
        }
    }
}

/// A shared HTTP client.
#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    mirrors: Mirrors,
}

impl HttpClient {
    /// Build a client from configuration.
    pub fn new(config: HttpConfig) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .user_agent(&config.user_agent)
            .pool_max_idle_per_host(config.pool_max_idle_per_host)
            .pool_idle_timeout(Some(config.pool_idle_timeout))
            .tcp_nodelay(true)
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            // Keep identity encoding for range requests correct; the client only
            // requests compression for JSON metadata (reqwest gzip feature).
            .gzip(config.gzip)
            .http1_only();
        if let Some(pem) = &config.extra_root_pem {
            let cert = reqwest::Certificate::from_pem(pem)
                .map_err(|e| Error::other(format!("invalid extra root certificate: {e}")))?;
            builder = builder.add_root_certificate(cert);
        }
        let client = builder
            .build()
            .map_err(|e| Error::other(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            client,
            mirrors: config.mirrors,
        })
    }

    /// Shared connection pool for internal streaming requests.
    #[cfg(feature = "download")]
    pub(crate) fn reqwest(&self) -> &reqwest::Client {
        &self.client
    }

    /// Mirror configuration in use.
    pub fn mirrors(&self) -> &Mirrors {
        &self.mirrors
    }

    /// Fetch a URL into memory, trying mirrors in order with retries.
    pub async fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let mut last_err: Option<String> = None;
        for candidate in self.mirrors.candidates(url, None) {
            for attempt in 0..3u32 {
                match self.client.get(&candidate).send().await {
                    Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                        Ok(b) => return Ok(b.to_vec()),
                        Err(e) => last_err = Some(format!("{candidate}: body error: {e}")),
                    },
                    Ok(resp) => {
                        let status = resp.status();
                        last_err = Some(format!("{candidate}: HTTP {status}"));
                        // 4xx other than 429 will not get better with retries.
                        if status.is_client_error() && status.as_u16() != 429 {
                            break;
                        }
                    }
                    Err(e) => last_err = Some(format!("{candidate}: {e}")),
                }
                backoff(attempt).await;
            }
        }
        Err(Error::Download {
            url: url.to_string(),
            message: last_err.unwrap_or_else(|| "no candidates".to_string()),
        })
    }

    /// Fetch and parse JSON, trying mirrors in order.
    pub async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        let bytes = self.get_bytes(url).await?;
        serde_json::from_slice(&bytes).map_err(Error::from)
    }

    /// Perform a GET and return the raw response (mirror + retry applied).
    ///
    /// The caller owns the body; used by the download engine which needs to
    /// stream.
    #[cfg(feature = "download")]
    pub(crate) async fn get_response(&self, url: &str) -> Result<reqwest::Response> {
        let mut last_err: Option<String> = None;
        for candidate in self.mirrors.candidates(url, None) {
            match self.client.get(&candidate).send().await {
                Ok(resp) => {
                    if resp.status().is_success() {
                        return Ok(resp);
                    }
                    last_err = Some(format!("{candidate}: HTTP {}", resp.status()));
                }
                Err(e) => last_err = Some(format!("{candidate}: {e}")),
            }
        }
        Err(Error::Download {
            url: url.to_string(),
            message: last_err.unwrap_or_else(|| "no candidates".to_string()),
        })
    }

    /// Send a single request with explicit headers (no mirror rewriting).
    pub(crate) fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        self.client.request(method, url)
    }
}

/// Exponential backoff with jitter, without a randomness dependency.
pub async fn backoff(attempt: u32) {
    let base_ms = 150u64.saturating_mul(1 << attempt.min(6));
    // Cheap xorshift jitter from the clock.
    let jitter = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0)
        % 250)
        + 1;
    tokio::time::sleep(Duration::from_millis(base_ms + jitter)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_client() {
        let c = HttpClient::new(HttpConfig::default()).unwrap();
        assert!(c.mirrors().bmclapi);
    }
}

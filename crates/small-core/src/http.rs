//! Synchronous HTTPS client over nagoya, nago-http, nago-rustls, and ps-rustcrypto.
//!
//! Follows the house-style transport pattern from `pathscale/agy-swap-rs`.

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::time::Duration;

use crate::{Error, Result};

const DEFAULT_TIMEOUT_SECS: u64 = 180;
const RETRY_BACKOFF_MS: [u64; 3] = [300, 800, 1500];

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> Result<&str> {
        core::str::from_utf8(&self.body)
            .map_err(|e| Error::Network(format!("non-UTF-8 response body: {e}")))
    }
}

pub struct HttpClient {
    client: nago_http::Client,
    _reactor: nagoya::reactor::Reactor,
}

impl HttpClient {
    pub fn new(timeout_secs: Option<u64>) -> Result<Self> {
        if nago_rustls::rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = ps_rustcrypto::provider_with_rsa_pss().install_default();
        }
        let tls_config = nago_rustls::default_client_config();
        let client = nago_http::Client::with_tls_config(tls_config)
            .map_err(|e| Error::Network(e.to_string()))?
            .with_timeout(Duration::from_secs(timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS)));
        let reactor = nagoya::reactor::Reactor::start()
            .map_err(|e| Error::Network(format!("nagoya reactor start failed: {e:?}")))?;
        Ok(Self {
            client,
            _reactor: reactor,
        })
    }

    fn send_with_retry(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<(&str, &[u8])>,
    ) -> Result<HttpResponse> {
        let mut last_err: Option<Error> = None;
        for attempt in 0..=RETRY_BACKOFF_MS.len() {
            match nagoya::block_on(self.client.send(method, url, headers, body)) {
                Ok(resp) => {
                    let out = HttpResponse {
                        status: resp.status,
                        body: resp.body,
                    };
                    if !is_retryable_status(out.status) || attempt == RETRY_BACKOFF_MS.len() {
                        return Ok(out);
                    }
                    nagoya::block_on(nagoya::sleep(Duration::from_millis(RETRY_BACKOFF_MS[attempt])));
                }
                Err(e) => {
                    last_err = Some(Error::Network(e.to_string()));
                    if attempt < RETRY_BACKOFF_MS.len() {
                        nagoya::block_on(nagoya::sleep(Duration::from_millis(RETRY_BACKOFF_MS[attempt])));
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| Error::Network("request failed after retries".to_string())))
    }

    pub fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse> {
        let mut all_headers: Vec<(&str, &str)> = Vec::with_capacity(headers.len() + 2);
        for &(k, v) in headers {
            all_headers.push((k, v));
        }
        all_headers.push(("Accept", "application/json"));
        all_headers.push(("User-Agent", "small-cli/0.2.8"));

        self.send_with_retry("GET", url, &all_headers, None)
    }

    pub fn post_json(
        &self,
        url: &str,
        body: &[u8],
        headers: &[(&str, &str)],
    ) -> Result<HttpResponse> {
        let mut all_headers: Vec<(&str, &str)> = Vec::with_capacity(headers.len() + 1);
        for &(k, v) in headers {
            if k.eq_ignore_ascii_case("content-type") || k.eq_ignore_ascii_case("content-length") {
                continue;
            }
            all_headers.push((k, v));
        }
        all_headers.push(("User-Agent", "small-cli/0.2.8"));

        self.send_with_retry("POST", url, &all_headers, Some(("application/json", body)))
    }
}

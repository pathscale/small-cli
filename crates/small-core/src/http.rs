//! Synchronous HTTPS client over nagoya, nago-http, nago-rustls, and ps-rustcrypto.
//!
//! Follows the house-style transport pattern from `pathscale/agy-swap-rs`.

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::time::Duration;

use crate::{Error, Result};

const DEFAULT_TIMEOUT_SECS: u64 = 180;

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

    pub fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse> {
        let mut all_headers: Vec<(&str, &str)> = Vec::with_capacity(headers.len() + 2);
        for &(k, v) in headers {
            all_headers.push((k, v));
        }
        all_headers.push(("Accept", "application/json"));
        all_headers.push(("User-Agent", "small-cli/0.2.0"));

        let resp = nagoya::block_on(self.client.send("GET", url, &all_headers, None))
            .map_err(|e| Error::Network(e.to_string()))?;

        Ok(HttpResponse {
            status: resp.status,
            body: resp.body,
        })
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
        all_headers.push(("User-Agent", "small-cli/0.1.0"));

        let resp = nagoya::block_on(self.client.send(
            "POST",
            url,
            &all_headers,
            Some(("application/json", body)),
        ))
        .map_err(|e| Error::Network(e.to_string()))?;

        Ok(HttpResponse {
            status: resp.status,
            body: resp.body,
        })
    }
}

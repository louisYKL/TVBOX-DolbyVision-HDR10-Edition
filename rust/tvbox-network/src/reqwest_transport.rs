//! Pooled, blocking HTTP/HTTPS transport backed by reqwest and Rustls.
//!
//! Build one [`ReqwestTransport`] before starting workers, then clone it in the
//! [`crate::ParallelNetworkClient`] factory. Clones share reqwest's connection
//! pool and its single internal runtime thread; they do not build worker runtimes.
//! Certificate chains and hostnames are always validated. Redirects and application
//! retries belong to [`crate::NetworkClient`], not this adapter.
//!
//! HTTP/1.1 is used deliberately: reqwest 0.11 otherwise internally replays some
//! HTTP/2 failures. Hyper may still recover an idle pooled connection when a request
//! has not started on the wire; reqwest 0.11 does not expose a switch for that recovery.
//! No request/status retry loop is implemented here.
//!
//! Cancellation is cooperative: it is checked before and after sending and around
//! body reads, but cannot immediately interrupt an in-progress blocking operation.
//! Connect and whole-request deadlines bound those waits.

use crate::{
    CancellationToken, Header, Headers, Request, Transport, TransportError, TransportResponse,
};
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING};
use std::collections::HashMap;
use std::io::{self, Read};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Finite timeouts and optional, explicitly trusted additional CA certificates.
#[derive(Clone, Debug)]
pub struct ReqwestTransportConfig {
    pub connect_timeout: Duration,
    /// Covers connection, response headers, and streaming the entire response body.
    pub request_timeout: Duration,
    /// DER-encoded roots added to the normal WebPKI trust store. This does not
    /// disable certificate-chain or hostname validation.
    pub additional_root_certificates_der: Vec<Vec<u8>>,
}

impl Default for ReqwestTransportConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            additional_root_certificates_der: Vec::new(),
        }
    }
}

/// A cheap clone of a single shared, pooled blocking client.
#[derive(Clone, Debug)]
pub struct ReqwestTransport {
    client: Client,
    request_timeout: Duration,
    doh_url: Option<String>,
    doh_clients: Arc<Mutex<HashMap<String, (std::time::Instant, Client)>>>,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, TransportError> {
        Self::with_config(ReqwestTransportConfig::default())
    }

    /// Share the same connection pool while tightening a caller's whole-request
    /// deadline (e.g. the remaining QuickJS host budget). No new runtime is built.
    pub fn with_maximum_timeout(&self, timeout: Duration) -> Result<Self, TransportError> {
        if timeout.is_zero() {
            return Err(TransportError::Other("request deadline exhausted".into()));
        }
        Ok(Self {
            client: self.client.clone(),
            request_timeout: self.request_timeout.min(timeout),
            doh_url: self.doh_url.clone(),
            doh_clients: Arc::clone(&self.doh_clients),
        })
    }

    pub fn with_config(config: ReqwestTransportConfig) -> Result<Self, TransportError> {
        // Besides ruling out disabled timeouts, this prevents oversized durations
        // from overflowing the clocks used by the blocking/runtime deadlines.
        for (name, timeout) in [
            ("connect_timeout", config.connect_timeout),
            ("request_timeout", config.request_timeout),
        ] {
            if timeout.is_zero() || timeout > Duration::from_secs(300) {
                return Err(TransportError::Other(format!(
                    "{name} must be greater than zero and at most 300 seconds"
                )));
            }
        }

        let mut builder = Client::builder()
            .use_rustls_tls()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .no_brotli()
            .no_deflate()
            // Do not route TVBox requests (including loopback media) through
            // ambient process proxy settings.
            .no_proxy()
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8);
        for der in &config.additional_root_certificates_der {
            let certificate = reqwest::Certificate::from_der(der).map_err(map_reqwest_error)?;
            builder = builder.add_root_certificate(certificate);
        }
        Ok(Self {
            client: builder.build().map_err(map_reqwest_error)?,
            request_timeout: config.request_timeout,
            doh_url: None,
            doh_clients: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Use a DNS over HTTPS endpoint for host lookup. The media request still
    /// validates TLS against the original hostname and sends the original Host
    /// header. Resolution is refreshed per request so stale answers do not
    /// persist indefinitely.
    pub fn with_doh_url(mut self, doh_url: Option<String>) -> Result<Self, TransportError> {
        if let Some(url) = &doh_url {
            let parsed = url::Url::parse(url)
                .map_err(|_| TransportError::Other("invalid DoH URL".into()))?;
            if parsed.scheme() != "https" || parsed.host_str().is_none() {
                return Err(TransportError::Other("DoH URL must be HTTPS".into()));
            }
        }
        self.doh_url = doh_url;
        if let Ok(mut cache) = self.doh_clients.lock() {
            cache.clear();
        }
        Ok(self)
    }
}

impl Transport for ReqwestTransport {
    fn send(&mut self, request: &Request) -> Result<TransportResponse, TransportError> {
        let cancellation = request.cancellation_token();
        check_cancelled(&cancellation)?;
        let method = reqwest::Method::from_bytes(request.method().as_str().as_bytes())
            .map_err(|_| TransportError::Other("invalid request method".into()))?;
        let mut headers = HeaderMap::new();
        for header in request.headers() {
            let name = HeaderName::from_bytes(header.name().as_bytes())
                .map_err(|_| TransportError::Other("invalid request header name".into()))?;
            let value = HeaderValue::from_bytes(header.value().as_bytes())
                .map_err(|_| TransportError::Other("invalid request header value".into()))?;
            headers.append(name, value);
        }
        // Always request the representation whose byte positions the core uses.
        // Explicit no_* settings above also prevent decompression if dependency
        // feature unification enables reqwest's optional decoders in another crate.
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        let client = if let Some(doh_url) = &self.doh_url {
            let parsed = url::Url::parse(request.url().as_str())
                .map_err(|_| TransportError::Other("invalid request URL".into()))?;
            if let Some(host) = parsed.host_str() {
                self.doh_client(doh_url, host, parsed.port_or_known_default().unwrap_or(443))?
            } else {
                self.client.clone()
            }
        } else {
            self.client.clone()
        };
        let outgoing = client
            .request(method, request.url().as_str())
            .headers(headers)
            .body(request.body().to_vec())
            // Unlike only the blocking ClientBuilder timeout, the request timeout
            // propagates into the async body and is a whole-request deadline.
            .timeout(self.request_timeout)
            .build()
            .map_err(map_reqwest_error)?;
        check_cancelled(&cancellation)?;
        let result = client.execute(outgoing);
        // Cancellation wins even when a blocking send ended with an I/O error.
        check_cancelled(&cancellation)?;
        let response = result.map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let mut headers = Headers::new();
        for (name, value) in response.headers() {
            let value = std::str::from_utf8(value.as_bytes())
                .map_err(|_| TransportError::Other("response header is not UTF-8".into()))?;
            let header = Header::new(name.as_str(), value)
                .map_err(|error| TransportError::Other(error.to_string()))?;
            headers
                .push(header)
                .map_err(|error| TransportError::Other(error.to_string()))?;
        }
        check_cancelled(&cancellation)?;
        Ok(TransportResponse::new(
            status,
            headers,
            Box::new(CancellableResponse {
                response,
                cancellation,
            }),
        ))
    }
}

impl ReqwestTransport {
    fn doh_client(&self, endpoint: &str, host: &str, port: u16) -> Result<Client, TransportError> {
        if host.parse::<IpAddr>().is_ok() {
            return Ok(self.client.clone());
        }
        let key = format!("{host}:{port}");
        let now = std::time::Instant::now();
        if let Ok(cache) = self.doh_clients.lock() {
            if let Some((expires, client)) = cache.get(&key) {
                if *expires > now {
                    return Ok(client.clone());
                }
            }
        }
        let Some(address) = resolve_doh(&self.client, endpoint, host, port)? else {
            return Ok(self.client.clone());
        };
        let client = Client::builder()
            .use_rustls_tls()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .timeout(self.request_timeout)
            .resolve(host, address)
            .build()
            .map_err(map_reqwest_error)?;
        if let Ok(mut cache) = self.doh_clients.lock() {
            cache.insert(key, (now + Duration::from_secs(60), client.clone()));
            if cache.len() > 64 {
                cache.retain(|_, (expires, _)| *expires > now);
            }
        }
        Ok(client)
    }
}

fn resolve_doh(
    client: &Client,
    endpoint: &str,
    host: &str,
    port: u16,
) -> Result<Option<std::net::SocketAddr>, TransportError> {
    for record_type in ["A", "AAAA"] {
        let response = client
            .get(endpoint)
            .query(&[("name", host), ("type", record_type)])
            .header("accept", "application/dns-json")
            .timeout(Duration::from_secs(5))
            .send()
            .map_err(map_reqwest_error)?;
        if !response.status().is_success() {
            return Err(TransportError::Io(format!(
                "DoH returned HTTP {}",
                response.status()
            )));
        }
        let body = response.bytes().map_err(map_reqwest_error)?;
        let value: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| TransportError::Other("DoH response is not JSON".into()))?;
        let address = value
            .get("Answer")
            .and_then(serde_json::Value::as_array)
            .and_then(|answers| answers.iter().find_map(|answer| answer.get("data")))
            .and_then(serde_json::Value::as_str)
            .and_then(|value| value.trim_end_matches('.').parse::<IpAddr>().ok());
        if let Some(address) = address {
            return Ok(Some(std::net::SocketAddr::new(address, port)));
        }
    }
    Ok(None)
}

fn check_cancelled(cancellation: &CancellationToken) -> Result<(), TransportError> {
    if cancellation.is_cancelled() {
        Err(TransportError::Cancelled)
    } else {
        Ok(())
    }
}

fn map_reqwest_error(error: reqwest::Error) -> TransportError {
    // Request URLs can contain signed query parameters; do not copy them into errors.
    let error = error.without_url();
    if error.is_builder() {
        TransportError::Other(error.to_string())
    } else {
        TransportError::Io(error.to_string())
    }
}

struct CancellableResponse {
    response: Response,
    cancellation: CancellationToken,
}

impl Read for CancellableResponse {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancellation.is_cancelled() {
            return Ok(0);
        }
        let result = self.response.read(buffer);
        if self.cancellation.is_cancelled() {
            // TransportResponse's reader is consumed only by the core. EOF makes
            // it reach its token check and return NetworkError::Cancelled rather
            // than incorrectly converting cancellation into a transport I/O error.
            return Ok(0);
        }
        result
    }
}

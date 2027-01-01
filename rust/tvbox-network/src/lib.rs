//! Synchronous, transport-independent HTTP boundary types for TVBox.
//!
//! This crate deliberately does not contain an Android HTTP implementation.  A platform
//! adapter implements [`Transport`] and returns a streaming [`TransportResponse`].  The
//! boundary in this crate owns validation, limits, redirects, retries, cancellation,
//! range semantics, and bounded scratch-buffer reuse.

pub mod http_transport;
pub mod local_server;
pub mod reqwest_transport;

pub use http_transport::{HttpTransportConfig, StdHttpTransport};
pub use local_server::{LocalHandler, LocalRequest, LocalResponse, LocalServer};
pub use reqwest_transport::{ReqwestTransport, ReqwestTransportConfig};

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{Cursor, Read};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

pub const MAX_URL_LENGTH: usize = 8 * 1024;
pub const MAX_REQUEST_BODY_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Independent playback range cap; subscription responses use MAX_RESPONSE_BODY_BYTES.
pub const MAX_RANGE_BUFFER_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_RANGE_POOL_BUFFERS: usize = 2;
pub const MAX_HEADERS: usize = 64;
pub const MAX_HEADER_NAME_LENGTH: usize = 128;
pub const MAX_HEADER_VALUE_LENGTH: usize = 8 * 1024;
pub const DEFAULT_BUFFER_POOL_SIZE: usize = 2;
pub const DEFAULT_BUFFER_SIZE: usize = 16 * 1024;

/// Errors raised before a platform transport is allowed to cross the boundary, or while
/// a response is being bounded and validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkError {
    InvalidUrl(String),
    InvalidMethod(String),
    InvalidHeader(String),
    TooManyHeaders,
    RequestBodyTooLarge { actual: usize, limit: usize },
    ResponseBodyTooLarge { limit: usize },
    InvalidResponseStatus(u16),
    InvalidContentLength,
    ContentLengthMismatch { declared: u64, actual: usize },
    InvalidRange(String),
    RangeMismatch(String),
    RedirectLimitExceeded,
    RedirectLocationMissing,
    CrossOriginRedirect,
    Cancelled,
    Transport(TransportError),
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(message) => write!(f, "invalid URL: {message}"),
            Self::InvalidMethod(message) => write!(f, "invalid HTTP method: {message}"),
            Self::InvalidHeader(message) => write!(f, "invalid HTTP header: {message}"),
            Self::TooManyHeaders => write!(f, "too many HTTP headers"),
            Self::RequestBodyTooLarge { actual, limit } => {
                write!(f, "request body is {actual} bytes, limit is {limit}")
            }
            Self::ResponseBodyTooLarge { limit } => {
                write!(f, "response body exceeds the {limit}-byte limit")
            }
            Self::InvalidResponseStatus(status) => write!(f, "invalid HTTP status {status}"),
            Self::InvalidContentLength => write!(f, "invalid Content-Length header"),
            Self::ContentLengthMismatch { declared, actual } => write!(
                f,
                "Content-Length declares {declared} bytes but transport returned {actual}"
            ),
            Self::InvalidRange(message) => write!(f, "invalid byte range: {message}"),
            Self::RangeMismatch(message) => {
                write!(f, "response does not satisfy byte range: {message}")
            }
            Self::RedirectLimitExceeded => write!(f, "redirect limit exceeded"),
            Self::RedirectLocationMissing => write!(f, "redirect response has no Location header"),
            Self::CrossOriginRedirect => write!(f, "cross-origin redirect is not allowed"),
            Self::Cancelled => write!(f, "request cancelled"),
            Self::Transport(error) => write!(f, "transport error: {error}"),
        }
    }
}

impl std::error::Error for NetworkError {}

impl From<TransportError> for NetworkError {
    fn from(error: TransportError) -> Self {
        if matches!(error, TransportError::Cancelled) {
            Self::Cancelled
        } else {
            Self::Transport(error)
        }
    }
}

/// Errors returned by a platform adapter implementing [`Transport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Io(String),
    Unavailable(String),
    Other(String),
    Cancelled,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "I/O error: {message}"),
            Self::Unavailable(message) => write!(f, "transport unavailable: {message}"),
            Self::Other(message) => f.write_str(message),
            Self::Cancelled => f.write_str("cancelled by transport"),
        }
    }
}

impl std::error::Error for TransportError {}

/// A cheap, cloneable cancellation signal.  A transport should check it between blocking
/// operations; the core checks it before attempts and while consuming a response body.
#[derive(Clone)]
pub struct CancellationToken(Arc<CancellationState>);

struct CancellationState {
    cancelled: AtomicBool,
    observer: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self(Arc::new(CancellationState {
            cancelled: AtomicBool::new(false),
            observer: None,
        }))
    }

    /// Observe an external task scope without allocating a watcher thread. The
    /// observer must be nonblocking and nonpanicking; it is checked during queued
    /// admission, transport calls and response reads, not just after completion.
    pub fn with_observer(observer: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(CancellationState {
            cancelled: AtomicBool::new(false),
            observer: Some(Box::new(observer)),
        }))
    }

    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
            || self.0.observer.as_ref().is_some_and(|observer| observer())
    }

    pub fn check(&self) -> Result<(), NetworkError> {
        if self.is_cancelled() {
            Err(NetworkError::Cancelled)
        } else {
            Ok(())
        }
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ValidatedUrl(String);

pub type Url = ValidatedUrl;

impl ValidatedUrl {
    pub fn new(value: &str) -> Result<Self, NetworkError> {
        validate_url(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ValidatedUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ValidatedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TryFrom<&str> for ValidatedUrl {
    type Error = NetworkError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<String> for ValidatedUrl {
    type Error = NetworkError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
    Options,
    Trace,
    Custom(String),
}

pub type Method = HttpMethod;

impl HttpMethod {
    pub fn custom(value: &str) -> Result<Self, NetworkError> {
        validate_token(value, "method")?;
        if value.len() > 32 {
            return Err(NetworkError::InvalidMethod("method is too long".into()));
        }
        Ok(Self::Custom(value.to_ascii_uppercase()))
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Options => "OPTIONS",
            Self::Trace => "TRACE",
            Self::Custom(value) => value.as_str(),
        }
    }

    pub fn is_idempotent(&self) -> bool {
        matches!(
            self,
            Self::Get | Self::Head | Self::Put | Self::Delete | Self::Options | Self::Trace
        )
    }
}

impl Default for HttpMethod {
    fn default() -> Self {
        Self::Get
    }
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    name: String,
    value: String,
}

impl Header {
    pub fn new(name: &str, value: &str) -> Result<Self, NetworkError> {
        validate_header_name(name)?;
        validate_header_value(value)?;
        Ok(Self {
            name: name.to_ascii_lowercase(),
            value: value.to_string(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn value(&self) -> &str {
        &self.value
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers(Vec<Header>);

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_pairs<I, N, V>(pairs: I) -> Result<Self, NetworkError>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let mut headers = Self::new();
        for (name, value) in pairs {
            headers.push(Header::new(name.as_ref(), value.as_ref())?)?;
        }
        Ok(headers)
    }

    pub fn push(&mut self, header: Header) -> Result<(), NetworkError> {
        if self.0.len() >= MAX_HEADERS {
            return Err(NetworkError::TooManyHeaders);
        }
        self.0.push(header);
        Ok(())
    }

    pub fn insert(&mut self, name: &str, value: &str) -> Result<(), NetworkError> {
        self.set(name, value)
    }

    pub fn set(&mut self, name: &str, value: &str) -> Result<(), NetworkError> {
        let header = Header::new(name, value)?;
        if let Some(existing) = self
            .0
            .iter_mut()
            .find(|existing| existing.name.eq_ignore_ascii_case(&header.name))
        {
            *existing = header;
            return Ok(());
        }
        self.push(header)
    }

    pub fn remove(&mut self, name: &str) -> Option<Header> {
        let index = self
            .0
            .iter()
            .position(|header| header.name.eq_ignore_ascii_case(name))?;
        Some(self.0.remove(index))
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(Header::value)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Header> {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a Headers {
    type Item = &'a Header;
    type IntoIter = std::slice::Iter<'a, Header>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    start: u64,
    end: Option<u64>,
}

impl ByteRange {
    pub fn new(start: u64, end: Option<u64>) -> Result<Self, NetworkError> {
        if let Some(end) = end {
            if end < start {
                return Err(NetworkError::InvalidRange("end precedes start".into()));
            }
        }
        Ok(Self { start, end })
    }

    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn end(&self) -> Option<u64> {
        self.end
    }

    pub fn header_value(&self) -> String {
        match self.end {
            Some(end) => format!("bytes={}-{}", self.start, end),
            None => format!("bytes={}-", self.start),
        }
    }

    pub fn expected_length(&self) -> Option<u64> {
        self.end.map(|end| end - self.start + 1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedirectPolicy {
    pub max_redirects: u8,
    pub allow_cross_origin: bool,
    pub preserve_method: bool,
}

impl RedirectPolicy {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn limited(max_redirects: u8) -> Self {
        Self {
            max_redirects,
            ..Self::default()
        }
    }
}

impl Default for RedirectPolicy {
    fn default() -> Self {
        Self {
            max_redirects: 0,
            allow_cross_origin: false,
            preserve_method: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: u8,
    pub retry_statuses: Vec<u16>,
    pub retry_transport_errors: bool,
    pub retry_non_idempotent: bool,
    pub backoff: Duration,
}

impl RetryPolicy {
    pub fn new(max_retries: u8) -> Self {
        Self {
            max_retries,
            ..Self::default()
        }
    }

    pub fn with_backoff(mut self, backoff: Duration) -> Self {
        self.backoff = backoff;
        self
    }

    pub fn with_retry_statuses<I>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = u16>,
    {
        self.retry_statuses = statuses.into_iter().take(16).collect();
        self
    }

    fn should_retry_status(&self, status: u16) -> bool {
        self.retry_statuses.contains(&status)
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 0,
            retry_statuses: vec![408, 429, 500, 502, 503, 504],
            retry_transport_errors: true,
            retry_non_idempotent: false,
            backoff: Duration::ZERO,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    method: HttpMethod,
    url: ValidatedUrl,
    headers: Headers,
    body: Vec<u8>,
    range: Option<ByteRange>,
    redirect_policy: RedirectPolicy,
    retry_policy: RetryPolicy,
    max_response_body_bytes: usize,
    cancellation: CancellationToken,
}

pub type RequestDto = Request;

impl Request {
    pub fn builder<U: AsRef<str>>(url: U) -> Result<RequestBuilder, NetworkError> {
        Ok(RequestBuilder {
            method: HttpMethod::Get,
            url: ValidatedUrl::new(url.as_ref())?,
            headers: Headers::new(),
            body: Vec::new(),
            range: None,
            redirect_policy: RedirectPolicy::default(),
            retry_policy: RetryPolicy::default(),
            max_response_body_bytes: MAX_RESPONSE_BODY_BYTES,
            cancellation: CancellationToken::new(),
        })
    }

    pub fn new<U: AsRef<str>>(method: HttpMethod, url: U) -> Result<Self, NetworkError> {
        Self::builder(url)?.method(method).build()
    }

    pub fn with_body<U: AsRef<str>>(
        method: HttpMethod,
        url: U,
        body: Vec<u8>,
    ) -> Result<Self, NetworkError> {
        Self::builder(url)?.method(method).body(body)?.build()
    }

    pub fn method(&self) -> &HttpMethod {
        &self.method
    }

    pub fn url(&self) -> &ValidatedUrl {
        &self.url
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn range(&self) -> Option<ByteRange> {
        self.range
    }

    pub fn redirect_policy(&self) -> &RedirectPolicy {
        &self.redirect_policy
    }

    pub fn retry_policy(&self) -> &RetryPolicy {
        &self.retry_policy
    }

    pub fn max_response_body_bytes(&self) -> usize {
        self.max_response_body_bytes
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }
}

pub struct RequestBuilder {
    method: HttpMethod,
    url: ValidatedUrl,
    headers: Headers,
    body: Vec<u8>,
    range: Option<ByteRange>,
    redirect_policy: RedirectPolicy,
    retry_policy: RetryPolicy,
    max_response_body_bytes: usize,
    cancellation: CancellationToken,
}

impl RequestBuilder {
    pub fn method(mut self, method: HttpMethod) -> Self {
        self.method = method;
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Result<Self, NetworkError> {
        if name.eq_ignore_ascii_case("range") {
            return Err(NetworkError::InvalidRange(
                "set the Range header with ByteRange".into(),
            ));
        }
        self.headers.set(name, value)?;
        Ok(self)
    }

    pub fn headers(mut self, headers: Headers) -> Result<Self, NetworkError> {
        if headers.contains("range") {
            return Err(NetworkError::InvalidRange(
                "set the Range header with ByteRange".into(),
            ));
        }
        self.headers = headers;
        Ok(self)
    }

    pub fn body(mut self, body: Vec<u8>) -> Result<Self, NetworkError> {
        if body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(NetworkError::RequestBodyTooLarge {
                actual: body.len(),
                limit: MAX_REQUEST_BODY_BYTES,
            });
        }
        self.body = body;
        Ok(self)
    }

    pub fn range(mut self, range: ByteRange) -> Self {
        self.range = Some(range);
        self
    }

    pub fn redirect_policy(mut self, policy: RedirectPolicy) -> Self {
        self.redirect_policy = policy;
        self
    }

    pub fn retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    pub fn max_response_body_bytes(mut self, limit: usize) -> Self {
        self.max_response_body_bytes = limit;
        self
    }

    pub fn cancellation_token(mut self, token: CancellationToken) -> Self {
        self.cancellation = token;
        self
    }

    pub fn build(mut self) -> Result<Request, NetworkError> {
        validate_method(&self.method)?;
        if self.body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(NetworkError::RequestBodyTooLarge {
                actual: self.body.len(),
                limit: MAX_REQUEST_BODY_BYTES,
            });
        }
        let response_limit = if self.range.is_some() {
            if self.max_response_body_bytes == MAX_RESPONSE_BODY_BYTES {
                self.max_response_body_bytes = MAX_RANGE_BUFFER_BYTES;
            }
            MAX_RANGE_BUFFER_BYTES
        } else {
            MAX_RESPONSE_BODY_BYTES
        };
        if self.max_response_body_bytes > response_limit {
            return Err(NetworkError::ResponseBodyTooLarge {
                limit: response_limit,
            });
        }
        if let Some(range) = self.range {
            self.headers.set("range", &range.header_value())?;
        }
        Ok(Request {
            method: self.method,
            url: self.url,
            headers: self.headers,
            body: self.body,
            range: self.range,
            redirect_policy: self.redirect_policy,
            retry_policy: self.retry_policy,
            max_response_body_bytes: self.max_response_body_bytes,
            cancellation: self.cancellation,
        })
    }
}

/// Playback-specific range DTO. It uses two bounded 24 MiB scratch buffers and never
/// inherits the smaller subscription response cap.
#[derive(Clone, Debug)]
pub struct RangeSession {
    url: ValidatedUrl,
    buffer_pool: BufferPool,
    max_buffer_bytes: usize,
}

impl RangeSession {
    pub fn new<U: AsRef<str>>(url: U) -> Result<Self, NetworkError> {
        Self::with_pool(
            url,
            BufferPool::new(MAX_RANGE_POOL_BUFFERS, MAX_RANGE_BUFFER_BYTES),
        )
    }

    pub fn with_pool<U: AsRef<str>>(url: U, buffer_pool: BufferPool) -> Result<Self, NetworkError> {
        if buffer_pool.max_buffers() == 0 || buffer_pool.max_buffers() > MAX_RANGE_POOL_BUFFERS {
            return Err(NetworkError::InvalidRange(
                "range pool may contain at most two buffers".into(),
            ));
        }
        if buffer_pool.buffer_size() > MAX_RANGE_BUFFER_BYTES {
            return Err(NetworkError::InvalidRange(
                "range pool buffers may not exceed 24 MiB".into(),
            ));
        }
        Ok(Self {
            url: ValidatedUrl::new(url.as_ref())?,
            buffer_pool,
            max_buffer_bytes: MAX_RANGE_BUFFER_BYTES,
        })
    }

    pub fn url(&self) -> &ValidatedUrl {
        &self.url
    }

    pub fn max_buffer_bytes(&self) -> usize {
        self.max_buffer_bytes
    }

    pub fn buffer_pool(&self) -> BufferPool {
        self.buffer_pool.clone()
    }

    pub fn request(&self, range: ByteRange) -> Result<Request, NetworkError> {
        self.request_with_cancellation(range, CancellationToken::new())
    }

    pub fn request_with_cancellation(
        &self,
        range: ByteRange,
        cancellation: CancellationToken,
    ) -> Result<Request, NetworkError> {
        Request::builder(&self.url)?
            .range(range)
            .max_response_body_bytes(self.max_buffer_bytes)
            .cancellation_token(cancellation)
            .build()
    }

    pub fn network_client<T: Transport>(&self, transport: T) -> NetworkClient<T> {
        NetworkClient::with_config(
            transport,
            ClientConfig {
                max_response_body_bytes: MAX_RESPONSE_BODY_BYTES,
                buffer_pool: BufferPool::default(),
                range_buffer_pool: self.buffer_pool.clone(),
            },
        )
    }
}

/// A response supplied by a platform adapter.  The body remains a reader until the core
/// consumes it, so a transport cannot bypass the response-size limit with a large Vec.
pub struct TransportResponse {
    status: u16,
    headers: Headers,
    body: Box<dyn Read>,
}

impl TransportResponse {
    pub fn new(status: u16, headers: Headers, body: Box<dyn Read>) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }

    pub fn from_bytes(status: u16, headers: Headers, body: Vec<u8>) -> Self {
        Self::new(status, headers, Box::new(Cursor::new(body)))
    }

    /// Add cancellation/deadline checks around a platform reader without copying
    /// its body or exposing mutable response header/status fields.
    pub fn map_body(self, map: impl FnOnce(Box<dyn Read>) -> Box<dyn Read>) -> Self {
        Self {
            status: self.status,
            headers: self.headers,
            body: map(self.body),
        }
    }

    /// Transfer the streaming reader to bounded consumers such as an atomic
    /// module publisher. The caller must enforce its own byte and cancellation limits.
    pub fn into_reader(self) -> Box<dyn Read> {
        self.body
    }

    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }
}

/// Replaceable synchronous transport boundary.  This is intentionally the only place a
/// platform-specific HTTP implementation needs to be connected.
pub trait Transport {
    fn send(&mut self, request: &Request) -> Result<TransportResponse, TransportError>;
}

#[derive(Debug)]
pub struct Response {
    status: u16,
    headers: Headers,
    body: Vec<u8>,
    url: ValidatedUrl,
    range_pool: Option<BufferPool>,
}

pub type ResponseDto = Response;

impl Response {
    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn headers(&self) -> &Headers {
        &self.headers
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn into_body(mut self) -> Vec<u8> {
        let body = std::mem::take(&mut self.body);
        if let Some(pool) = self.range_pool.take() {
            pool.release_without_reuse();
        }
        body
    }

    pub fn url(&self) -> &ValidatedUrl {
        &self.url
    }
}

impl Drop for Response {
    fn drop(&mut self) {
        if let Some(pool) = self.range_pool.take() {
            pool.give_back(std::mem::take(&mut self.body));
        }
    }
}

impl PartialEq for Response {
    fn eq(&self, other: &Self) -> bool {
        self.status == other.status
            && self.headers == other.headers
            && self.body == other.body
            && self.url == other.url
    }
}

impl Eq for Response {}

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub max_response_body_bytes: usize,
    pub buffer_pool: BufferPool,
    /// Dedicated playback pool; it is independent from the subscription scratch pool.
    pub range_buffer_pool: BufferPool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            max_response_body_bytes: MAX_RESPONSE_BODY_BYTES,
            buffer_pool: BufferPool::default(),
            range_buffer_pool: BufferPool::new(MAX_RANGE_POOL_BUFFERS, MAX_RANGE_BUFFER_BYTES),
        }
    }
}

/// A small bounded pool for response-reader scratch buffers.  It never grows beyond
/// `max_buffers`, and returned buffers retain their allocation for the next request.
#[derive(Clone, Debug)]
pub struct BufferPool {
    state: Arc<Mutex<PoolState>>,
    changed: Arc<Condvar>,
    max_buffers: usize,
    buffer_size: usize,
}

#[derive(Debug)]
struct PoolState {
    available: VecDeque<Vec<u8>>,
    active: usize,
}

impl BufferPool {
    pub fn new(max_buffers: usize, buffer_size: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(PoolState {
                available: VecDeque::with_capacity(max_buffers),
                active: 0,
            })),
            changed: Arc::new(Condvar::new()),
            max_buffers,
            buffer_size: buffer_size.max(1),
        }
    }

    pub fn max_buffers(&self) -> usize {
        self.max_buffers
    }

    pub fn buffer_size(&self) -> usize {
        self.buffer_size
    }

    pub fn available(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .available
            .len()
    }

    pub fn active(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active
    }

    pub fn take(&self) -> PooledBuffer {
        self.take_cancellable(&CancellationToken::new())
            .unwrap_or_else(|_| PooledBuffer {
                pool: self.clone(),
                buffer: Some(Vec::with_capacity(self.buffer_size)),
            })
    }

    pub fn take_cancellable(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<PooledBuffer, NetworkError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            cancellation.check()?;
            if self.max_buffers == 0 || state.active < self.max_buffers {
                let buffer = state
                    .available
                    .pop_front()
                    .unwrap_or_else(|| Vec::with_capacity(self.buffer_size));
                state.active += 1;
                return Ok(PooledBuffer {
                    pool: self.clone(),
                    buffer: Some(buffer),
                });
            }
            let (next_state, _) = self
                .changed
                .wait_timeout(state, Duration::from_millis(10))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next_state;
        }
    }

    fn give_back(&self, mut buffer: Vec<u8>) {
        if self.max_buffers > 0 {
            buffer.clear();
            if buffer.capacity() < self.buffer_size {
                buffer.reserve(self.buffer_size - buffer.capacity());
            }
        }
        let mut buffers = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        buffers.active = buffers.active.saturating_sub(1);
        if self.max_buffers > 0 && buffers.available.len() < self.max_buffers {
            buffers.available.push_back(buffer);
        }
        self.changed.notify_one();
    }

    fn release_without_reuse(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active = state.active.saturating_sub(1);
        self.changed.notify_one();
    }
}

impl Default for BufferPool {
    fn default() -> Self {
        Self::new(DEFAULT_BUFFER_POOL_SIZE, DEFAULT_BUFFER_SIZE)
    }
}

pub struct PooledBuffer {
    pool: BufferPool,
    buffer: Option<Vec<u8>>,
}

impl PooledBuffer {
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        let buffer = self
            .buffer
            .get_or_insert_with(|| Vec::with_capacity(self.pool.buffer_size));
        if buffer.len() != self.pool.buffer_size {
            buffer.resize(self.pool.buffer_size, 0);
        }
        buffer.as_mut_slice()
    }

    pub fn capacity(&self) -> usize {
        self.buffer.as_ref().map_or(0, Vec::capacity)
    }

    fn into_body_storage(mut self) -> (BufferPool, Vec<u8>) {
        let pool = self.pool.clone();
        let mut buffer = self.buffer.take().unwrap_or_default();
        buffer.clear();
        (pool, buffer)
    }
}

impl Drop for PooledBuffer {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            self.pool.give_back(buffer);
        }
    }
}

pub struct NetworkClient<T> {
    transport: T,
    config: ClientConfig,
}

impl<T> NetworkClient<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            config: ClientConfig::default(),
        }
    }

    pub fn with_config(transport: T, config: ClientConfig) -> Self {
        Self { transport, config }
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    pub fn into_transport(self) -> T {
        self.transport
    }
}

impl<T: Transport> NetworkClient<T> {
    pub fn execute(&mut self, request: Request) -> Result<Response, NetworkError> {
        let mut current = request;
        let mut redirects = 0u8;

        loop {
            let response = self.execute_with_retries(&current)?;
            if !is_redirect_status(response.status()) {
                return Ok(response);
            }

            let policy = current.redirect_policy().clone();
            if policy.max_redirects == 0 {
                return Ok(response);
            }
            if redirects >= policy.max_redirects {
                return Err(NetworkError::RedirectLimitExceeded);
            }
            let location = response
                .headers()
                .get("location")
                .ok_or(NetworkError::RedirectLocationMissing)?;
            let next_url = resolve_redirect(current.url(), location)?;
            if !policy.allow_cross_origin && origin(current.url())? != origin(&next_url)? {
                return Err(NetworkError::CrossOriginRedirect);
            }
            redirects = redirects.saturating_add(1);
            current = redirected_request(current, next_url, response.status(), &policy)?;
        }
    }

    fn execute_with_retries(&mut self, request: &Request) -> Result<Response, NetworkError> {
        let policy = request.retry_policy().clone();
        let retry_allowed = request.method().is_idempotent() || policy.retry_non_idempotent;
        let mut retries = 0u8;

        loop {
            request.cancellation.check()?;
            let raw = match self.transport.send(request) {
                Ok(response) => response,
                Err(error) => {
                    if matches!(error, TransportError::Cancelled) {
                        return Err(error.into());
                    }
                    if retry_allowed
                        && policy.retry_transport_errors
                        && retries < policy.max_retries
                    {
                        retries = retries.saturating_add(1);
                        wait_with_cancellation(&request.cancellation, policy.backoff)?;
                        continue;
                    }
                    return Err(error.into());
                }
            };
            let response = self.read_response(request, raw)?;
            if retry_allowed
                && policy.should_retry_status(response.status())
                && retries < policy.max_retries
            {
                retries = retries.saturating_add(1);
                wait_with_cancellation(&request.cancellation, policy.backoff)?;
                continue;
            }
            request.cancellation.check()?;
            if !is_redirect_status(response.status()) {
                validate_range_response(
                    request.range(),
                    response.status(),
                    response.headers(),
                    response.body().len(),
                )?;
            }
            return Ok(response);
        }
    }

    fn read_response(
        &self,
        request: &Request,
        mut raw: TransportResponse,
    ) -> Result<Response, NetworkError> {
        if !(100..=599).contains(&raw.status) {
            return Err(NetworkError::InvalidResponseStatus(raw.status));
        }
        request.cancellation.check()?;
        let limit = if request.range().is_some() {
            request
                .max_response_body_bytes()
                .min(MAX_RANGE_BUFFER_BYTES)
        } else {
            request
                .max_response_body_bytes()
                .min(self.config.max_response_body_bytes)
        };
        let declared_length = raw
            .headers
            .get("content-length")
            .map(parse_content_length)
            .transpose()?;
        if request.method() != &HttpMethod::Head
            && declared_length.is_some_and(|length| length > limit as u64)
        {
            return Err(NetworkError::ResponseBodyTooLarge { limit });
        }

        let capacity = if request.method() == &HttpMethod::Head {
            0
        } else {
            declared_length
                .and_then(|length| usize::try_from(length).ok())
                .unwrap_or(0)
                .min(limit)
        };
        let mut range_pool = None;
        let mut scratch = None;
        let mut body = if request.range().is_some() {
            let pooled = self
                .config
                .range_buffer_pool
                .take_cancellable(&request.cancellation)?;
            let (pool, buffer) = pooled.into_body_storage();
            range_pool = Some(pool);
            buffer
        } else {
            scratch = Some(
                self.config
                    .buffer_pool
                    .take_cancellable(&request.cancellation)?,
            );
            Vec::with_capacity(capacity)
        };
        let mut range_scratch = [0u8; DEFAULT_BUFFER_SIZE];
        let result = (|| -> Result<Response, NetworkError> {
            loop {
                request.cancellation.check()?;
                let read = if request.range().is_some() {
                    raw.body.read(&mut range_scratch)
                } else {
                    let Some(scratch) = scratch.as_mut() else {
                        return Err(NetworkError::Transport(TransportError::Other(
                            "subscription scratch buffer is unavailable".into(),
                        )));
                    };
                    let buffer = scratch.as_mut_slice();
                    raw.body.read(buffer)
                }
                .map_err(|error| NetworkError::Transport(TransportError::Io(error.to_string())))?;
                if read == 0 {
                    break;
                }
                if read > limit.saturating_sub(body.len()) {
                    return Err(NetworkError::ResponseBodyTooLarge { limit });
                }
                if request.range().is_some() {
                    body.extend_from_slice(&range_scratch[..read]);
                } else {
                    let Some(scratch) = scratch.as_mut() else {
                        return Err(NetworkError::Transport(TransportError::Other(
                            "subscription scratch buffer is unavailable".into(),
                        )));
                    };
                    let buffer = scratch.as_mut_slice();
                    body.extend_from_slice(&buffer[..read]);
                }
            }

            request.cancellation.check()?;
            if request.method() != &HttpMethod::Head {
                if let Some(declared) = declared_length {
                    if declared != body.len() as u64 {
                        return Err(NetworkError::ContentLengthMismatch {
                            declared,
                            actual: body.len(),
                        });
                    }
                }
            }
            Ok(Response {
                status: raw.status,
                headers: raw.headers,
                body: std::mem::take(&mut body),
                url: request.url.clone(),
                range_pool: range_pool.take(),
            })
        })();
        if result.is_err() {
            if let Some(pool) = range_pool.take() {
                pool.give_back(std::mem::take(&mut body));
            }
        }
        result
    }
}

/// Controls how the bounded executor shares work between origins and identical ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParallelPolicy {
    /// Zero means no per-origin limit beyond the worker count.
    pub max_in_flight_per_origin: usize,
    pub same_range: SameRangePolicy,
}

impl Default for ParallelPolicy {
    fn default() -> Self {
        Self {
            max_in_flight_per_origin: 0,
            same_range: SameRangePolicy::Allow,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameRangePolicy {
    /// Identical URL and byte range requests may run in parallel.
    Allow,
    /// Identical URL and byte range requests are serialized by a shared gate.
    Serialize,
}

pub type SameRangeMode = SameRangePolicy;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParallelError {
    InvalidWorkerCount,
    InvalidQueueCapacity,
    QueueFull,
    Closed,
    Thread(String),
}

impl fmt::Display for ParallelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWorkerCount => f.write_str("worker count must be greater than zero"),
            Self::InvalidQueueCapacity => f.write_str("queue capacity must be greater than zero"),
            Self::QueueFull => f.write_str("bounded network queue is full"),
            Self::Closed => f.write_str("bounded network executor is closed"),
            Self::Thread(error) => write!(f, "failed to start network worker: {error}"),
        }
    }
}

impl std::error::Error for ParallelError {}

struct ParallelJob {
    request: Request,
    reply: Sender<Result<Response, NetworkError>>,
    cancellation_id: usize,
}

struct ParallelCancellationRegistry {
    next_id: AtomicUsize,
    tokens: Mutex<HashMap<usize, CancellationToken>>,
}

impl ParallelCancellationRegistry {
    fn new() -> Self {
        Self {
            next_id: AtomicUsize::new(0),
            tokens: Mutex::new(HashMap::new()),
        }
    }

    fn register(&self, token: CancellationToken) -> usize {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, token);
        id
    }

    fn unregister(&self, id: usize) {
        self.tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
    }

    fn cancel_all(&self) {
        let tokens = self
            .tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for token in tokens.values() {
            token.cancel();
        }
    }
}

/// A handle for one submitted request. Dropping a handle cancels work that has not completed.
pub struct ResponseHandle {
    reply: Receiver<Result<Response, NetworkError>>,
    cancellation: CancellationToken,
}

impl ResponseHandle {
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub fn wait(self) -> Result<Response, NetworkError> {
        self.reply.recv().map_err(|_| NetworkError::Cancelled)?
    }

    pub fn wait_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Option<Result<Response, NetworkError>>, ParallelError> {
        match self.reply.recv_timeout(timeout) {
            Ok(result) => Ok(Some(result)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(ParallelError::Closed),
        }
    }
}

impl Drop for ResponseHandle {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

struct GateState {
    origins: HashMap<String, usize>,
    ranges: HashSet<String>,
}

struct ParallelGate {
    state: Mutex<GateState>,
    changed: Condvar,
    policy: ParallelPolicy,
}

impl ParallelGate {
    fn new(policy: ParallelPolicy) -> Self {
        Self {
            state: Mutex::new(GateState {
                origins: HashMap::new(),
                ranges: HashSet::new(),
            }),
            changed: Condvar::new(),
            policy,
        }
    }

    fn acquire(self: &Arc<Self>, request: &Request) -> Result<ParallelPermit, NetworkError> {
        let origin = origin(request.url())?;
        let range_key = match (request.range(), self.policy.same_range) {
            (Some(range), SameRangePolicy::Serialize) => Some(format!(
                "{}\0{}-{}",
                request.url(),
                range.start(),
                range
                    .end()
                    .map_or_else(|| "*".to_string(), |end| end.to_string())
            )),
            _ => None,
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            request.cancellation.check()?;
            let origin_available = self.policy.max_in_flight_per_origin == 0
                || state.origins.get(&origin).copied().unwrap_or(0)
                    < self.policy.max_in_flight_per_origin;
            let range_available = range_key
                .as_ref()
                .map(|key| !state.ranges.contains(key))
                .unwrap_or(true);
            if origin_available && range_available {
                *state.origins.entry(origin.clone()).or_insert(0) += 1;
                if let Some(key) = &range_key {
                    state.ranges.insert(key.clone());
                }
                return Ok(ParallelPermit {
                    gate: Arc::clone(self),
                    origin,
                    range_key,
                });
            }
            let (next_state, _) = self
                .changed
                .wait_timeout(state, Duration::from_millis(10))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next_state;
        }
    }

    fn release(&self, origin: &str, range_key: Option<&str>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = state.origins.get_mut(origin) {
            *count -= 1;
            if *count == 0 {
                state.origins.remove(origin);
            }
        }
        if let Some(key) = range_key {
            state.ranges.remove(key);
        }
        self.changed.notify_all();
    }
}

struct ParallelPermit {
    gate: Arc<ParallelGate>,
    origin: String,
    range_key: Option<String>,
}

impl Drop for ParallelPermit {
    fn drop(&mut self) {
        self.gate.release(&self.origin, self.range_key.as_deref());
    }
}

/// A real bounded multi-threaded request boundary. Each worker owns one platform transport
/// created by `factory`; the sync channel bounds queued work and [`ParallelPolicy`] controls
/// per-origin and identical-range concurrency. No Android HTTP implementation is assumed.
pub struct ParallelNetworkClient<F, T>
where
    F: Fn() -> T + Send + Sync + 'static,
    T: Transport + Send + 'static,
{
    sender: Option<SyncSender<ParallelJob>>,
    workers: Vec<thread::JoinHandle<()>>,
    worker_count: usize,
    queue_capacity: usize,
    cancellations: Arc<ParallelCancellationRegistry>,
    _factory: Arc<F>,
}

pub type BoundedNetworkClient<F, T> = ParallelNetworkClient<F, T>;
pub type NetworkExecutor<F, T> = ParallelNetworkClient<F, T>;

impl<F, T> ParallelNetworkClient<F, T>
where
    F: Fn() -> T + Send + Sync + 'static,
    T: Transport + Send + 'static,
{
    pub fn new(
        factory: F,
        worker_count: usize,
        queue_capacity: usize,
        config: ClientConfig,
        policy: ParallelPolicy,
    ) -> Result<Self, ParallelError> {
        if worker_count == 0 {
            return Err(ParallelError::InvalidWorkerCount);
        }
        if queue_capacity == 0 {
            return Err(ParallelError::InvalidQueueCapacity);
        }
        let factory = Arc::new(factory);
        let gate = Arc::new(ParallelGate::new(policy));
        let cancellations = Arc::new(ParallelCancellationRegistry::new());
        let worker_count = worker_count.min(128);
        let stack_size = if cfg!(target_pointer_width = "64") {
            512 * 1024
        } else {
            256 * 1024
        };
        let (sender, receiver) = sync_channel::<ParallelJob>(queue_capacity);
        let receiver = Arc::new(Mutex::new(receiver));
        let mut workers: Vec<thread::JoinHandle<()>> = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let worker_receiver = Arc::clone(&receiver);
            let worker_factory = Arc::clone(&factory);
            let worker_gate = Arc::clone(&gate);
            let worker_cancellations = Arc::clone(&cancellations);
            let worker_config = config.clone();
            let handle = match thread::Builder::new()
                .name(format!("tvbox-net-worker-{index}"))
                .stack_size(stack_size)
                .spawn(move || {
                    let mut client = NetworkClient::with_config(worker_factory(), worker_config);
                    loop {
                        let job = {
                            let receiver = worker_receiver
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            receiver.recv()
                        };
                        let Ok(job) = job else { break };
                        let cancellation_id = job.cancellation_id;
                        let result = match worker_gate.acquire(&job.request) {
                            Ok(permit) => {
                                let result = client.execute(job.request);
                                drop(permit);
                                result
                            }
                            Err(error) => Err(error),
                        };
                        let _ = job.reply.send(result);
                        worker_cancellations.unregister(cancellation_id);
                    }
                }) {
                Ok(handle) => handle,
                Err(error) => {
                    drop(sender);
                    for worker in workers {
                        let _ = worker.join();
                    }
                    return Err(ParallelError::Thread(error.to_string()));
                }
            };
            workers.push(handle);
        }
        Ok(Self {
            sender: Some(sender),
            workers,
            worker_count,
            queue_capacity,
            cancellations,
            _factory: factory,
        })
    }

    pub fn with_defaults(
        factory: F,
        worker_count: usize,
        queue_capacity: usize,
    ) -> Result<Self, ParallelError> {
        Self::new(
            factory,
            worker_count,
            queue_capacity,
            ClientConfig::default(),
            ParallelPolicy::default(),
        )
    }

    /// Auto-scale worker threads to the current device's logical core count
    /// (up to 128 threads on 64-bit, capped at 32 on 32-bit for VA safety).
    pub fn for_device(factory: F) -> Result<Self, ParallelError> {
        let cores = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 128);
        let max_workers = if cfg!(target_pointer_width = "64") {
            128
        } else {
            32
        };
        let workers = cores.saturating_mul(2).clamp(2, max_workers);
        let queue_capacity = workers.saturating_mul(4).max(16);
        Self::with_defaults(factory, workers, queue_capacity)
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    pub fn queue_capacity(&self) -> usize {
        self.queue_capacity
    }

    pub fn submit(&self, request: Request) -> Result<ResponseHandle, ParallelError> {
        let sender = self.sender.as_ref().ok_or(ParallelError::Closed)?;
        let cancellation = request.cancellation_token();
        let cancellation_id = self.cancellations.register(cancellation.clone());
        let (reply, receiver) = std::sync::mpsc::channel();
        let job = ParallelJob {
            request,
            reply,
            cancellation_id,
        };
        match sender.try_send(job) {
            Ok(()) => Ok(ResponseHandle {
                reply: receiver,
                cancellation,
            }),
            Err(TrySendError::Full(_)) => {
                self.cancellations.unregister(cancellation_id);
                Err(ParallelError::QueueFull)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.cancellations.unregister(cancellation_id);
                Err(ParallelError::Closed)
            }
        }
    }

    pub fn submit_blocking(&self, request: Request) -> Result<ResponseHandle, ParallelError> {
        let sender = self.sender.as_ref().ok_or(ParallelError::Closed)?;
        let cancellation = request.cancellation_token();
        let cancellation_id = self.cancellations.register(cancellation.clone());
        let (reply, receiver) = std::sync::mpsc::channel();
        let job = ParallelJob {
            request,
            reply,
            cancellation_id,
        };
        if sender.send(job).is_err() {
            self.cancellations.unregister(cancellation_id);
            return Err(ParallelError::Closed);
        }
        Ok(ResponseHandle {
            reply: receiver,
            cancellation,
        })
    }
}

impl<F, T> Drop for ParallelNetworkClient<F, T>
where
    F: Fn() -> T + Send + Sync + 'static,
    T: Transport + Send + 'static,
{
    fn drop(&mut self) {
        self.cancellations.cancel_all();
        self.sender.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn validate_url(value: &str) -> Result<ValidatedUrl, NetworkError> {
    if value.is_empty() || value.len() > MAX_URL_LENGTH {
        return Err(NetworkError::InvalidUrl("empty or oversized URL".into()));
    }
    if value
        .chars()
        .any(|character| character.is_ascii_control() || character.is_ascii_whitespace())
    {
        return Err(NetworkError::InvalidUrl(
            "URL contains whitespace or control characters".into(),
        ));
    }
    let scheme_end = value
        .find("://")
        .ok_or_else(|| NetworkError::InvalidUrl("URL must include a scheme".into()))?;
    let scheme = &value[..scheme_end];
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(NetworkError::InvalidUrl(
            "only http and https are allowed".into(),
        ));
    }
    let authority_start = scheme_end + 3;
    let remainder = &value[authority_start..];
    let authority_end = remainder
        .find(|character| matches!(character, '/' | '?' | '#'))
        .unwrap_or(remainder.len());
    let authority = &remainder[..authority_end];
    parse_authority(authority)?;
    if value.contains('#') {
        return Err(NetworkError::InvalidUrl(
            "URL fragments are not requests".into(),
        ));
    }
    // Keep ordinary URLs byte-for-byte stable. Unicode DNS labels are
    // canonicalized through the URL crate so the standard HTTP transport can
    // resolve the resulting ASCII IDNA hostname as well as reqwest can.
    let canonical = if authority.chars().any(|character| !character.is_ascii()) {
        url::Url::parse(value)
            .map_err(|_| NetworkError::InvalidUrl("invalid internationalized URL".into()))?
            .to_string()
    } else {
        value.to_owned()
    };
    Ok(ValidatedUrl(canonical))
}

#[derive(Debug)]
struct Authority {
    host: String,
    port: Option<u16>,
}

fn parse_authority(authority: &str) -> Result<Authority, NetworkError> {
    if authority.is_empty() || authority.contains('@') {
        return Err(NetworkError::InvalidUrl(
            "authority must contain a host and no credentials".into(),
        ));
    }
    if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| NetworkError::InvalidUrl("unterminated IPv6 host".into()))?;
        let host = &authority[1..close];
        if host.parse::<Ipv6Addr>().is_err() {
            return Err(NetworkError::InvalidUrl("invalid IPv6 host".into()));
        }
        let rest = &authority[close + 1..];
        let port = if rest.is_empty() {
            None
        } else if let Some(port) = rest.strip_prefix(':') {
            if port.is_empty() {
                return Err(NetworkError::InvalidUrl("port is empty".into()));
            }
            parse_port(port)?
        } else {
            return Err(NetworkError::InvalidUrl("invalid IPv6 authority".into()));
        };
        return Ok(Authority {
            host: host.to_ascii_lowercase(),
            port,
        });
    }
    if authority.contains('[') || authority.contains(']') {
        return Err(NetworkError::InvalidUrl("invalid bracketed host".into()));
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => {
            if port.is_empty() {
                return Err(NetworkError::InvalidUrl("port is empty".into()));
            }
            (host, parse_port(port)?)
        }
        None => (authority, None),
    };
    let normalized_host = if host.parse::<Ipv4Addr>().is_ok() {
        host.to_owned()
    } else if valid_dns_name(host) {
        host.to_ascii_lowercase()
    } else {
        // `url` applies IDNA2008 conversion and returns the ASCII form used
        // by HTTP clients. Keep the same strict label checks after conversion
        // so Unicode support does not widen the accepted hostname grammar.
        match url::Host::parse(host) {
            Ok(url::Host::Domain(domain)) if valid_dns_name(&domain) => domain,
            _ => return Err(NetworkError::InvalidUrl("invalid host name".into())),
        }
    };
    Ok(Authority {
        host: normalized_host,
        port,
    })
}

fn parse_port(value: &str) -> Result<Option<u16>, NetworkError> {
    if value.is_empty() {
        return Ok(None);
    }
    if !value.chars().all(|character| character.is_ascii_digit()) {
        return Err(NetworkError::InvalidUrl("port is not numeric".into()));
    }
    let port = value
        .parse::<u16>()
        .map_err(|_| NetworkError::InvalidUrl("port is out of range".into()))?;
    if port == 0 {
        return Err(NetworkError::InvalidUrl("port must not be zero".into()));
    }
    Ok(Some(port))
}

fn valid_dns_name(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 || value.starts_with('.') || value.ends_with('.') {
        return false;
    }
    value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
    })
}

fn validate_token(value: &str, kind: &str) -> Result<(), NetworkError> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
    {
        return Err(if kind == "method" {
            NetworkError::InvalidMethod("method is not an HTTP token".into())
        } else {
            NetworkError::InvalidHeader(format!("{kind} is not an HTTP token"))
        });
    }
    Ok(())
}

fn validate_method(method: &HttpMethod) -> Result<(), NetworkError> {
    validate_token(method.as_str(), "method")
}

fn validate_header_name(name: &str) -> Result<(), NetworkError> {
    if name.len() > MAX_HEADER_NAME_LENGTH {
        return Err(NetworkError::InvalidHeader(
            "header name is too long".into(),
        ));
    }
    validate_token(name, "header name")
}

fn validate_header_value(value: &str) -> Result<(), NetworkError> {
    if value.len() > MAX_HEADER_VALUE_LENGTH {
        return Err(NetworkError::InvalidHeader(
            "header value is too long".into(),
        ));
    }
    if value
        .bytes()
        .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0 || (byte < 0x20 && byte != b'\t'))
    {
        return Err(NetworkError::InvalidHeader(
            "header value contains a control character".into(),
        ));
    }
    Ok(())
}

fn parse_content_length(value: &str) -> Result<u64, NetworkError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(NetworkError::InvalidContentLength);
    }
    value
        .parse::<u64>()
        .map_err(|_| NetworkError::InvalidContentLength)
}

fn parse_content_range(value: &str) -> Result<(u64, u64, Option<u64>), NetworkError> {
    let (unit, range) = value
        .split_once(' ')
        .ok_or_else(|| NetworkError::RangeMismatch("missing Content-Range unit".into()))?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(NetworkError::RangeMismatch(
            "Content-Range is not bytes".into(),
        ));
    }
    let (span, total) = range
        .split_once('/')
        .ok_or_else(|| NetworkError::RangeMismatch("missing Content-Range total".into()))?;
    let (start, end) = span
        .split_once('-')
        .ok_or_else(|| NetworkError::RangeMismatch("missing Content-Range span".into()))?;
    let start = start
        .parse::<u64>()
        .map_err(|_| NetworkError::RangeMismatch("invalid Content-Range start".into()))?;
    let end = end
        .parse::<u64>()
        .map_err(|_| NetworkError::RangeMismatch("invalid Content-Range end".into()))?;
    if end < start {
        return Err(NetworkError::RangeMismatch(
            "Content-Range end precedes start".into(),
        ));
    }
    let total = if total == "*" {
        None
    } else {
        Some(
            total
                .parse::<u64>()
                .map_err(|_| NetworkError::RangeMismatch("invalid Content-Range total".into()))?,
        )
    };
    if total.is_some_and(|total| total <= end) {
        return Err(NetworkError::RangeMismatch(
            "Content-Range exceeds total".into(),
        ));
    }
    Ok((start, end, total))
}

fn validate_range_response(
    requested: Option<ByteRange>,
    status: u16,
    headers: &Headers,
    body_length: usize,
) -> Result<(), NetworkError> {
    let Some(requested) = requested else {
        return Ok(());
    };
    if status != 206 {
        return Err(NetworkError::RangeMismatch(format!(
            "expected 206 Partial Content, got {status}"
        )));
    }
    let value = headers
        .get("content-range")
        .ok_or_else(|| NetworkError::RangeMismatch("missing Content-Range".into()))?;
    let (start, end, _) = parse_content_range(value)?;
    if start != requested.start {
        return Err(NetworkError::RangeMismatch(
            "response start differs from request".into(),
        ));
    }
    if requested
        .end
        .is_some_and(|requested_end| end > requested_end)
    {
        return Err(NetworkError::RangeMismatch(
            "response exceeds requested end".into(),
        ));
    }
    let expected = end
        .checked_sub(start)
        .and_then(|length| length.checked_add(1))
        .ok_or_else(|| NetworkError::RangeMismatch("range length overflow".into()))?;
    if expected != body_length as u64 {
        return Err(NetworkError::RangeMismatch(
            "body length differs from Content-Range".into(),
        ));
    }
    Ok(())
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn redirected_request(
    mut request: Request,
    next_url: ValidatedUrl,
    status: u16,
    policy: &RedirectPolicy,
) -> Result<Request, NetworkError> {
    let convert_to_get =
        status == 303 || ((status == 301 || status == 302) && !policy.preserve_method);
    request.url = next_url;
    if convert_to_get {
        request.method = HttpMethod::Get;
        request.body.clear();
        request.range = None;
        request.headers.remove("range");
        request.headers.remove("content-length");
        request.headers.remove("content-type");
    }
    Ok(request)
}

fn resolve_redirect(base: &ValidatedUrl, location: &str) -> Result<ValidatedUrl, NetworkError> {
    if location.is_empty()
        || location
            .chars()
            .any(|character| character.is_ascii_control() || character.is_ascii_whitespace())
    {
        return Err(NetworkError::InvalidUrl("invalid redirect Location".into()));
    }
    if location.contains("://") {
        return ValidatedUrl::new(location);
    }
    if location.starts_with('#') {
        return Err(NetworkError::InvalidUrl(
            "fragment redirects are not requests".into(),
        ));
    }
    let base_text = base.as_str();
    let scheme_end = base_text
        .find("://")
        .ok_or_else(|| NetworkError::InvalidUrl("base URL has no scheme".into()))?;
    let scheme = &base_text[..scheme_end];
    let authority_start = scheme_end + 3;
    let authority_end = base_text[authority_start..]
        .find(|character| matches!(character, '/' | '?' | '#'))
        .map(|offset| authority_start + offset)
        .unwrap_or(base_text.len());
    let origin = &base_text[..authority_end];
    let resolved = if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        format!("{origin}{location}")
    } else {
        let path_end = base_text[authority_end..]
            .find('?')
            .map(|offset| authority_end + offset)
            .unwrap_or(base_text.len());
        let path = &base_text[authority_start..path_end];
        let directory_end = path
            .rfind('/')
            .map(|index| authority_start + index + 1)
            .unwrap_or(authority_start);
        let prefix = if directory_end == authority_start {
            format!("{origin}/")
        } else {
            base_text[..directory_end].to_string()
        };
        if location.starts_with('?') {
            let current_path = if path.is_empty() { "/" } else { path };
            format!("{origin}{current_path}{location}")
        } else {
            format!("{prefix}{location}")
        }
    };
    ValidatedUrl::new(&resolved)
}

fn origin(url: &ValidatedUrl) -> Result<String, NetworkError> {
    let text = url.as_str();
    let scheme_end = text
        .find("://")
        .ok_or_else(|| NetworkError::InvalidUrl("URL has no scheme".into()))?;
    let scheme = text[..scheme_end].to_ascii_lowercase();
    let authority_start = scheme_end + 3;
    let authority_end = text[authority_start..]
        .find(|character| matches!(character, '/' | '?' | '#'))
        .map(|offset| authority_start + offset)
        .unwrap_or(text.len());
    let authority = parse_authority(&text[authority_start..authority_end])?;
    let port = authority
        .port
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    let host = if authority.host.contains(':') {
        format!("[{}]", authority.host)
    } else {
        authority.host
    };
    Ok(format!("{scheme}://{host}:{port}"))
}

fn wait_with_cancellation(
    token: &CancellationToken,
    duration: Duration,
) -> Result<(), NetworkError> {
    let mut remaining = duration;
    let quantum = Duration::from_millis(10);
    while !remaining.is_zero() {
        token.check()?;
        let sleep_for = remaining.min(quantum);
        thread::sleep(sleep_for);
        remaining = remaining.saturating_sub(sleep_for);
    }
    token.check()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_http_url_and_rejects_credentials() {
        assert!(ValidatedUrl::new("https://example.com/video.m3u8").is_ok());
        assert!(ValidatedUrl::new("file:///tmp/video").is_err());
        assert!(ValidatedUrl::new("https://user@example.com/video").is_err());
    }

    #[test]
    fn validates_idn_http_hosts_and_normalizes_the_origin() {
        let url = ValidatedUrl::new("http://www.饭太硬.cc/tv").unwrap();
        let origin = origin(&url).unwrap();
        assert!(origin.starts_with("http://www.xn--"));
        assert!(origin.ends_with(":80"));
    }

    #[test]
    fn range_header_is_bounded_and_canonical() {
        let request = Request::builder("https://example.com/video")
            .unwrap()
            .range(ByteRange::new(4, Some(8)).unwrap())
            .build()
            .unwrap();
        assert_eq!(request.headers().get("range"), Some("bytes=4-8"));
    }

    #[test]
    fn pool_returns_scratch_buffer() {
        let pool = BufferPool::new(1, 32);
        {
            let mut buffer = pool.take();
            assert_eq!(buffer.as_mut_slice().len(), 32);
        }
        assert_eq!(pool.available(), 1);
    }
}

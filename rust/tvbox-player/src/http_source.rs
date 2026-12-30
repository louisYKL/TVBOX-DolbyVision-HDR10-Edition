//! HTTP/HTTPS random-access media source, backed by the caller's shared range pool.
//!
//! Android API 28 is required. There is deliberately no range-less, HLS or DASH
//! fallback. Each read returns at most one window (short reads are legal), consumes
//! its pooled response before returning the permit, and retains no movie-sized Vec.
//! There is no prefetch worker and no cache lock is held during network/admission.
//! Persistent cache files belong in a caller-owned, app-private directory; only
//! strong-ETag representations are reused across opens. Names and metadata contain
//! hashes, never the URL, authorization headers, cookies or the ETag itself.

// The portable helpers are exercised by host fixtures; the owning public handle
// exists only on Android. Do not apply this allowance to Android builds.
#![cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]

use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tvbox_network::{
    BufferPool, ByteRange, CancellationToken, Headers, NetworkError, RangeSession, Request,
    ReqwestTransport, ReqwestTransportConfig, Response, Transport, TransportError,
    TransportResponse, MAX_HEADERS,
};

const OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_BYTES: usize = 512;
const CACHE_MAGIC: &[u8; 8] = b"TVBXRNG1";
const CACHE_HEADER_BYTES: u64 = 56; // magic + length + window size + identity SHA-256
const EIO: isize = -5;
const EINVAL: isize = -22;
const ECANCELED: isize = -125;

#[derive(Debug)]
pub enum HttpSourceError {
    Network(NetworkError),
    Unsupported(&'static str),
    InvalidResponse(&'static str),
    InvalidOffset,
    ResourceChanged,
    Cancelled,
    NdkAllocation,
}

impl fmt::Display for HttpSourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(error) => write!(f, "HTTP media source: {error}"),
            Self::Unsupported(reason) => write!(f, "unsupported HTTP media source: {reason}"),
            Self::InvalidResponse(reason) => write!(f, "invalid HTTP range response: {reason}"),
            Self::InvalidOffset => f.write_str("invalid HTTP media offset"),
            Self::ResourceChanged => {
                f.write_str("HTTP media representation changed during playback")
            }
            Self::Cancelled => f.write_str("HTTP media source cancelled, closed or timed out"),
            Self::NdkAllocation => f.write_str("AMediaDataSource allocation failed"),
        }
    }
}
impl std::error::Error for HttpSourceError {}
impl From<NetworkError> for HttpSourceError {
    fn from(error: NetworkError) -> Self {
        if error == NetworkError::Cancelled {
            Self::Cancelled
        } else {
            Self::Network(error)
        }
    }
}

struct Representation {
    length: u64,
    // Weak/missing ETags do not provide a persistent byte identity.
    strong_etag: Option<String>,
}

fn single_header<'a>(headers: &'a Headers, name: &str) -> Result<Option<&'a str>, HttpSourceError> {
    let mut matches = headers
        .iter()
        .filter(|header| header.name().eq_ignore_ascii_case(name));
    let value = matches.next().map(|header| header.value());
    if matches.next().is_some() {
        return Err(HttpSourceError::InvalidResponse(
            "duplicate representation header",
        ));
    }
    Ok(value)
}

fn decimal(value: &str) -> Result<u64, HttpSourceError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(HttpSourceError::InvalidResponse(
            "invalid Content-Range integer",
        ));
    }
    value
        .parse()
        .map_err(|_| HttpSourceError::InvalidResponse("Content-Range integer overflow"))
}

fn content_range(headers: &Headers) -> Result<(u64, u64, u64), HttpSourceError> {
    let value = single_header(headers, "content-range")?.ok_or(HttpSourceError::Unsupported(
        "206 response has no Content-Range",
    ))?;
    let (unit, value) = value
        .split_once(' ')
        .ok_or(HttpSourceError::InvalidResponse(
            "missing Content-Range unit",
        ))?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(HttpSourceError::Unsupported("range unit is not bytes"));
    }
    let (span, total) = value
        .split_once('/')
        .ok_or(HttpSourceError::InvalidResponse(
            "missing Content-Range total",
        ))?;
    if total == "*" {
        return Err(HttpSourceError::Unsupported(
            "range response has unknown total length",
        ));
    }
    let (start, end) = span
        .split_once('-')
        .ok_or(HttpSourceError::InvalidResponse(
            "missing Content-Range span",
        ))?;
    let (start, end, total) = (decimal(start)?, decimal(end)?, decimal(total)?);
    if start > end || end >= total || total > i64::MAX as u64 {
        return Err(HttpSourceError::InvalidResponse(
            "Content-Range exceeds finite off64_t length",
        ));
    }
    Ok((start, end, total))
}

fn strong_etag(headers: &Headers) -> Result<Option<String>, HttpSourceError> {
    let Some(value) = single_header(headers, "etag")? else {
        return Ok(None);
    };
    // RFC 9110 etagc: 0x21, 0x23..0x7e, obs-text. No embedded quotes/controls.
    let tag = value.strip_prefix("W/").unwrap_or(value);
    if tag.len() < 2
        || !tag.starts_with('"')
        || !tag.ends_with('"')
        || tag.as_bytes()[1..tag.len() - 1]
            .iter()
            .any(|byte| *byte < 0x21 || *byte == b'"' || *byte == 0x7f)
    {
        return Err(HttpSourceError::InvalidResponse("invalid ETag"));
    }
    Ok((tag == value).then(|| value.to_owned()))
}

fn reject_playlist(headers: &Headers, body: &[u8]) -> Result<(), HttpSourceError> {
    let mime = single_header(headers, "content-type")?
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if [
        "application/vnd.apple.mpegurl",
        "application/x-mpegurl",
        "audio/mpegurl",
        "audio/x-mpegurl",
        "application/dash+xml",
    ]
    .iter()
    .any(|value| mime.eq_ignore_ascii_case(value))
        || body.starts_with(b"#EXTM3U")
        || body.starts_with(b"\xef\xbb\xbf#EXTM3U")
    {
        return Err(HttpSourceError::Unsupported(
            "HLS/DASH manifests require a streaming backend",
        ));
    }
    Ok(())
}

fn validate_response_headers(
    request: &Request,
    response: &TransportResponse,
    expected: Option<&Representation>,
) -> Result<Representation, HttpSourceError> {
    match response.status() {
        206 => {}
        200 => {
            return Err(HttpSourceError::Unsupported(
                "server ignored byte ranges (HTTP 200)",
            ))
        }
        301 | 302 | 303 | 307 | 308 => {
            return Err(HttpSourceError::Unsupported(
                "HTTP redirects are not followed",
            ))
        }
        412 => return Err(HttpSourceError::ResourceChanged),
        416 if expected.is_some() => return Err(HttpSourceError::ResourceChanged),
        _ => {
            return Err(HttpSourceError::InvalidResponse(
                "expected HTTP 206 Partial Content",
            ))
        }
    }
    let headers = response.headers();
    if single_header(headers, "content-encoding")?
        .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
    {
        return Err(HttpSourceError::Unsupported(
            "encoded representations do not have stable byte offsets",
        ));
    }
    reject_playlist(headers, &[])?;
    let (start, end, total) = content_range(headers)?;
    if expected.is_some_and(|representation| representation.length != total) {
        return Err(HttpSourceError::ResourceChanged);
    }
    let range = request.range().ok_or(HttpSourceError::InvalidOffset)?;
    let requested_end = range.end().ok_or(HttpSourceError::InvalidOffset)?;
    if start != range.start() || end != requested_end.min(total - 1) {
        return Err(HttpSourceError::InvalidResponse(
            "server returned a short or different range",
        ));
    }
    if let Some(value) = single_header(headers, "content-length")? {
        if decimal(value)? != end - start + 1 {
            return Err(HttpSourceError::InvalidResponse(
                "Content-Length differs from range span",
            ));
        }
    }
    let etag = strong_etag(headers)?;
    if let Some(expected) = expected {
        if expected
            .strong_etag
            .as_ref()
            .is_some_and(|tag| etag.as_ref() != Some(tag))
        {
            return Err(HttpSourceError::ResourceChanged);
        }
    }
    Ok(Representation {
        length: total,
        strong_etag: etag,
    })
}

// Reject unsupported responses before reading their (possibly movie-sized) bodies.
struct StrictRangeTransport<'a, T> {
    inner: T,
    expected: Option<&'a Representation>,
    rejected: Option<HttpSourceError>,
}
impl<T: Transport> Transport for StrictRangeTransport<'_, T> {
    fn send(&mut self, request: &Request) -> Result<TransportResponse, TransportError> {
        let response = self.inner.send(request)?;
        if let Err(error) = validate_response_headers(request, &response, self.expected) {
            self.rejected = Some(error);
            return Err(TransportError::Other(
                "media range response rejected".into(),
            ));
        }
        Ok(response)
    }
}

fn fetch<T: Transport>(
    session: &RangeSession,
    headers: &Headers,
    transport: T,
    range: ByteRange,
    expected: Option<&Representation>,
    cancellation: CancellationToken,
) -> Result<Response, HttpSourceError> {
    let mut headers = headers.clone();
    if let Some(tag) = expected.and_then(|value| value.strong_etag.as_ref()) {
        headers.set("if-match", tag)?;
    }
    let limit = usize::try_from(
        range
            .expected_length()
            .ok_or(HttpSourceError::InvalidOffset)?,
    )
    .map_err(|_| HttpSourceError::InvalidOffset)?;
    let request = Request::builder(session.url())?
        .headers(headers)?
        .range(range)
        .max_response_body_bytes(limit)
        .cancellation_token(cancellation.clone())
        .build()?;
    let mut client = session.network_client(StrictRangeTransport {
        inner: transport,
        expected,
        rejected: None,
    });
    let result = client.execute(request);
    if let Some(error) = client.into_transport().rejected {
        return Err(error);
    }
    let response = result?;
    cancellation.check()?;
    if range.start() == 0 {
        reject_playlist(response.headers(), response.body())?;
    }
    Ok(response)
}

fn validated_headers(pairs: &[(String, String)]) -> Result<Headers, HttpSourceError> {
    // Leave room for Accept-Encoding, Range and If-Match.
    if pairs.len() > MAX_HEADERS - 3 {
        return Err(NetworkError::TooManyHeaders.into());
    }
    let mut headers = Headers::new();
    for (name, value) in pairs {
        if [
            "range",
            "if-range",
            "if-match",
            "if-none-match",
            "if-modified-since",
            "if-unmodified-since",
            "host",
            "content-length",
            "transfer-encoding",
        ]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
        {
            return Err(HttpSourceError::Unsupported(
                "caller header conflicts with random-access requests",
            ));
        }
        if headers.contains(name) || value.bytes().any(|byte| byte == 0x7f) {
            return Err(NetworkError::InvalidHeader(
                "duplicate header or DEL control character".into(),
            )
            .into());
        }
        headers.set(name, value)?;
    }
    headers.set("accept-encoding", "identity")?;
    Ok(headers)
}

struct Operation {
    cancellation: CancellationToken,
    deadline: Instant,
}
impl Operation {
    fn new(source: &CancellationToken) -> Self {
        let deadline = Instant::now() + OPERATION_TIMEOUT;
        let source = source.clone();
        Self {
            deadline,
            cancellation: CancellationToken::with_observer(move || {
                source.is_cancelled() || Instant::now() >= deadline
            }),
        }
    }
    fn transport(&self, transport: &ReqwestTransport) -> Result<ReqwestTransport, HttpSourceError> {
        self.cancellation.check()?;
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        transport
            .with_maximum_timeout(remaining)
            .map_err(|error| NetworkError::from(error).into())
    }
}

struct SourceContext {
    session: RangeSession,
    headers: Headers,
    representation: Representation,
    window_bytes: usize,
    cancellation: CancellationToken,
    closed: Arc<AtomicBool>,
    // These locks protect only ownership/short disk operations, never HTTP calls.
    transport: Mutex<Option<ReqwestTransport>>,
    cache: Mutex<Option<DiskCache>>,
}
impl SourceContext {
    fn open(
        uri: &str,
        pairs: &[(String, String)],
        cache_directory: Option<&Path>,
        range_pool: BufferPool,
        cancellation: CancellationToken,
    ) -> Result<Box<Self>, HttpSourceError> {
        let session = RangeSession::with_pool(uri, range_pool)?;
        let path = uri.split('?').next().unwrap_or(uri).to_ascii_lowercase();
        if path.ends_with(".m3u8") || path.ends_with(".m3u") || path.ends_with(".mpd") {
            return Err(HttpSourceError::Unsupported(
                "HLS/DASH manifests require a streaming backend",
            ));
        }
        let headers = validated_headers(pairs)?;
        let window_bytes = session.buffer_pool().buffer_size();
        let closed = Arc::new(AtomicBool::new(false));
        let observe_closed = closed.clone();
        let cancellation = CancellationToken::with_observer(move || {
            observe_closed.load(Ordering::Acquire) || cancellation.is_cancelled()
        });
        let operation = Operation::new(&cancellation);
        let transport = ReqwestTransport::with_config(ReqwestTransportConfig {
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: OPERATION_TIMEOUT,
            additional_root_certificates_der: Vec::new(),
        })
        .map_err(NetworkError::from)?;
        let probe_end = window_bytes.min(PROBE_BYTES) as u64 - 1;
        let probe = fetch(
            &session,
            &headers,
            operation.transport(&transport)?,
            ByteRange::new(0, Some(probe_end))?,
            None,
            operation.cancellation.clone(),
        )?;
        let (_, _, length) = content_range(probe.headers())?;
        let representation = Representation {
            length,
            strong_etag: strong_etag(probe.headers())?,
        };
        // A probe is consumed, not detached into an unaccounted Vec.
        drop(probe);
        operation.cancellation.check()?;
        let cache = cache_directory.and_then(|directory| {
            representation.strong_etag.as_ref()?;
            DiskCache::open(
                directory,
                session.url().as_str(),
                &headers,
                &representation,
                window_bytes,
            )
            .ok()
        });
        operation.cancellation.check()?;
        Ok(Box::new(Self {
            session,
            headers,
            representation,
            window_bytes,
            cancellation,
            closed,
            transport: Mutex::new(Some(transport)),
            cache: Mutex::new(cache),
        }))
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<usize, HttpSourceError> {
        if output.is_empty() {
            return Ok(0);
        }
        self.cancellation.check()?;
        if offset > i64::MAX as u64 {
            return Err(HttpSourceError::InvalidOffset);
        }
        let length = self.representation.length;
        if offset >= length {
            return Ok(0);
        }
        let operation = Operation::new(&self.cancellation);
        let window = self.window_bytes as u64;
        let start = (offset / window) * window;
        let end = start
            .checked_add(window - 1)
            .ok_or(HttpSourceError::InvalidOffset)?
            .min(length - 1);
        let count = output
            .len()
            .min(usize::try_from(end - offset + 1).map_err(|_| HttpSourceError::InvalidOffset)?);
        let slot = start / window;
        let (hit, cacheable) = {
            let mut cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
            match cache
                .as_mut()
                .map(|disk| disk.read(slot, offset, &mut output[..count]))
            {
                Some(Ok(hit)) => (hit, true),
                Some(Err(_)) => {
                    *cache = None;
                    (false, false)
                }
                None => (false, false),
            }
        };
        self.release_closed_cache();
        operation.cancellation.check()?;
        if hit {
            return Ok(count);
        }
        let transport = {
            let transport = self
                .transport
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            operation.transport(transport.as_ref().ok_or(HttpSourceError::Cancelled)?)?
        };
        // With no persistent cache, fetch only bytes the caller will consume;
        // a tiny extractor header read must not repeatedly download a 24 MiB window.
        let (fetch_start, fetch_end) = if cacheable {
            (start, end)
        } else {
            (
                offset,
                offset
                    .checked_add(count as u64 - 1)
                    .ok_or(HttpSourceError::InvalidOffset)?,
            )
        };
        let within =
            usize::try_from(offset - fetch_start).map_err(|_| HttpSourceError::InvalidOffset)?;
        // The cache mutex has been released before shared-pool admission and HTTP.
        let response = match fetch(
            &self.session,
            &self.headers,
            transport,
            ByteRange::new(fetch_start, Some(fetch_end))?,
            Some(&self.representation),
            operation.cancellation.clone(),
        ) {
            Err(HttpSourceError::ResourceChanged) => {
                self.close(); // never serve an old cached window after an identity failure
                return Err(HttpSourceError::ResourceChanged);
            }
            result => result?,
        };
        let body = response.body();
        let expected_bytes = usize::try_from(fetch_end - fetch_start + 1)
            .map_err(|_| HttpSourceError::InvalidOffset)?;
        if body.len() != expected_bytes {
            return Err(HttpSourceError::InvalidResponse("truncated range body"));
        }
        operation.cancellation.check()?;
        {
            let mut cache = self.cache.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(disk) = cache.as_mut() {
                // Cache failures are an optional optimization failure, not media EOF.
                if disk.write(slot, start, body).is_err() {
                    *cache = None;
                }
            }
        }
        self.release_closed_cache();
        operation.cancellation.check()?;
        output[..count].copy_from_slice(&body[within..within + count]);
        // Response::drop returns the reusable body storage AND its permit together.
        drop(response);
        Ok(count)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.cancellation.cancel();
        self.transport
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        self.release_closed_cache();
    }
    fn release_closed_cache(&self) {
        if self.closed.load(Ordering::Acquire) {
            // close can race a disk read/write; never wait for it from close.
            if let Ok(mut cache) = self.cache.try_lock() {
                cache.take();
            }
        }
    }
    fn disk_cache_enabled(&self) -> bool {
        self.cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }
}

fn hash_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}
fn cache_identity(
    uri: &str,
    headers: &Headers,
    representation: &Representation,
    window: usize,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash_field(&mut hash, CACHE_MAGIC);
    hash_field(&mut hash, uri.as_bytes());
    let mut fields: Vec<_> = headers.iter().collect();
    fields.sort_unstable_by(|left, right| left.name().cmp(right.name()));
    for header in fields {
        hash_field(&mut hash, header.name().as_bytes());
        hash_field(&mut hash, header.value().as_bytes());
    }
    hash_field(
        &mut hash,
        representation
            .strong_etag
            .as_deref()
            .unwrap_or("")
            .as_bytes(),
    );
    hash.update(representation.length.to_le_bytes());
    hash.update((window as u64).to_le_bytes());
    hash.finalize().into()
}

// One file-backed validity byte per aligned window, never a movie-sized bitmap in RAM.
// The sparse data file and index live in the SAME directory. Only complete windows
// are marked; data is synced before its validity byte for crash-safe reuse.
struct DiskCache {
    data: File,
    index: File,
    slots: u64,
    length: u64,
    window: u64,
}
impl DiskCache {
    fn open(
        directory: &Path,
        uri: &str,
        headers: &Headers,
        representation: &Representation,
        window: usize,
    ) -> io::Result<Self> {
        if representation.strong_etag.is_none() || representation.length == 0 || window == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "persistent ranges require a strong ETag and nonzero length/window",
            ));
        }
        std::fs::create_dir_all(directory)?;
        let identity = cache_identity(uri, headers, representation, window);
        let name: String = identity.iter().map(|byte| format!("{byte:02x}")).collect();
        let data_path = directory.join(format!("{name}.data"));
        let index_path = directory.join(format!("{name}.ranges"));
        let slots = (representation.length - 1) / window as u64 + 1;
        let mut expected = [0u8; CACHE_HEADER_BYTES as usize];
        expected[..8].copy_from_slice(CACHE_MAGIC);
        expected[8..16].copy_from_slice(&representation.length.to_le_bytes());
        expected[16..24].copy_from_slice(&(window as u64).to_le_bytes());
        expected[24..].copy_from_slice(&identity);
        let data = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(data_path)?;
        let (mut index, created) = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&index_path)
        {
            Ok(file) => (file, true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&index_path)?,
                false,
            ),
            Err(error) => return Err(error),
        };
        let index_length = CACHE_HEADER_BYTES.checked_add(slots).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "cache index length overflow")
        })?;
        if created {
            data.set_len(representation.length)?; // sparse; no zero-filled movie allocation
            index.set_len(index_length)?;
            index.write_all(&expected)?;
            data.sync_data()?;
            index.sync_data()?;
        } else {
            let mut actual = [0u8; CACHE_HEADER_BYTES as usize];
            index.read_exact(&mut actual)?;
            if actual != expected
                || index.metadata()?.len() != index_length
                || data.metadata()?.len() != representation.length
            {
                // Do not truncate another source's cache or trust partial initialization.
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "cache identity or sparse file length mismatch",
                ));
            }
        }
        Ok(Self {
            data,
            index,
            slots,
            length: representation.length,
            window: window as u64,
        })
    }
    fn marker(&mut self, slot: u64) -> io::Result<u8> {
        if slot >= self.slots {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cache slot out of bounds",
            ));
        }
        self.index
            .seek(SeekFrom::Start(CACHE_HEADER_BYTES + slot))?;
        let mut marker = [0];
        self.index.read_exact(&mut marker)?;
        Ok(marker[0])
    }
    fn read(&mut self, slot: u64, offset: u64, output: &mut [u8]) -> io::Result<bool> {
        if output.is_empty() {
            return Ok(false);
        }
        offset
            .checked_add(output.len() as u64)
            .filter(|end| {
                *end <= self.length
                    && offset / self.window == slot
                    && (*end - 1) / self.window == slot
            })
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "cache read out of bounds")
            })?;
        if self.marker(slot)? != 1 {
            return Ok(false);
        }
        self.data.seek(SeekFrom::Start(offset))?;
        if self.data.read_exact(output).is_err() {
            self.index
                .seek(SeekFrom::Start(CACHE_HEADER_BYTES + slot))?;
            self.index.write_all(&[0])?;
            return Ok(false);
        }
        Ok(true)
    }
    fn write(&mut self, slot: u64, start: u64, body: &[u8]) -> io::Result<()> {
        if slot >= self.slots
            || start != slot * self.window
            || body.len() as u64 != (self.length - start).min(self.window)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cache write is not a complete window",
            ));
        }
        self.data.seek(SeekFrom::Start(start))?;
        self.data.write_all(body)?;
        self.data.sync_data()?;
        self.index
            .seek(SeekFrom::Start(CACHE_HEADER_BYTES + slot))?;
        self.index.write_all(&[1])?;
        self.index.sync_data()
    }
}

// NdkMediaDataSource.h: readAt(userdata, off64_t, void*, size_t) -> ssize_t;
// getSize(userdata) -> ssize_t (NOT int64_t). This matters on armeabi-v7a.
unsafe extern "C" fn read_at_callback(
    userdata: *mut c_void,
    offset: i64,
    buffer: *mut c_void,
    size: usize,
) -> isize {
    if size == 0 {
        return 0;
    }
    if userdata.is_null() || buffer.is_null() || offset < 0 {
        return EINVAL;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // Context stays boxed until AMediaDataSource_delete has returned.
        let context = unsafe { &*userdata.cast::<SourceContext>() };
        // Never create an oversized slice, including on 32-bit targets.
        let count = size.min(context.window_bytes).min(isize::MAX as usize);
        let output = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), count) };
        match context.read_at(offset as u64, output) {
            Ok(0) => -1, // NDK EOF, not the size-zero outcome above
            Ok(count) => count as isize,
            Err(HttpSourceError::Cancelled) => ECANCELED,
            Err(HttpSourceError::InvalidOffset) => EINVAL,
            Err(_) => EIO, // a truncated/failed range is never reported as EOF
        }
    }))
    .unwrap_or(EIO)
}
unsafe extern "C" fn get_size_callback(userdata: *mut c_void) -> isize {
    if userdata.is_null() {
        return -1;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let context = unsafe { &*userdata.cast::<SourceContext>() };
        if context.cancellation.is_cancelled() {
            return -1;
        }
        // ARM32's ssize_t cannot express >2 GiB. -1 means unknown, while the
        // owner still exposes the full validated u64 length to Rust callers.
        isize::try_from(context.representation.length).unwrap_or(-1)
    }))
    .unwrap_or(-1)
}
unsafe extern "C" fn close_callback(userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        unsafe { &*userdata.cast::<SourceContext>() }.close();
    }));
}

#[cfg(target_os = "android")]
mod ndk {
    use super::*;
    use std::cell::Cell;
    use std::marker::PhantomData;
    use std::ptr::NonNull;

    #[link(name = "mediandk")]
    extern "C" {
        fn AMediaDataSource_new() -> *mut c_void;
        fn AMediaDataSource_delete(source: *mut c_void);
        fn AMediaDataSource_setUserdata(source: *mut c_void, userdata: *mut c_void);
        fn AMediaDataSource_setReadAt(
            source: *mut c_void,
            callback: unsafe extern "C" fn(*mut c_void, i64, *mut c_void, usize) -> isize,
        );
        fn AMediaDataSource_setGetSize(
            source: *mut c_void,
            callback: unsafe extern "C" fn(*mut c_void) -> isize,
        );
        fn AMediaDataSource_setClose(
            source: *mut c_void,
            callback: unsafe extern "C" fn(*mut c_void),
        );
    }

    /// Owns an API-28 NDK handle and its callback context. The extractor must be
    /// deleted BEFORE this owner is dropped. Move the owner into NativeExtractor;
    /// never transfer ownership of as_ptr() or delete its handle separately.
    pub struct OwnedHttpDataSource {
        handle: NonNull<c_void>,
        context: Box<SourceContext>,
        _not_sync: PhantomData<Cell<()>>,
    }
    // NDK callbacks are synchronized in SourceContext, irrespective of their threads.
    unsafe impl Send for OwnedHttpDataSource {}
    impl OwnedHttpDataSource {
        pub fn open(
            uri: &str,
            headers: &[(String, String)],
            cache_directory: Option<&Path>,
            range_pool: BufferPool,
            cancellation: CancellationToken,
        ) -> Result<Self, HttpSourceError> {
            let mut context =
                SourceContext::open(uri, headers, cache_directory, range_pool, cancellation)?;
            let handle = NonNull::new(unsafe { AMediaDataSource_new() })
                .ok_or(HttpSourceError::NdkAllocation)?;
            unsafe {
                AMediaDataSource_setUserdata(
                    handle.as_ptr(),
                    (&mut *context as *mut SourceContext).cast(),
                );
                AMediaDataSource_setReadAt(handle.as_ptr(), read_at_callback);
                AMediaDataSource_setGetSize(handle.as_ptr(), get_size_callback);
                AMediaDataSource_setClose(handle.as_ptr(), close_callback);
            }
            Ok(Self {
                handle,
                context,
                _not_sync: PhantomData,
            })
        }
        pub fn as_ptr(&self) -> *mut c_void {
            self.handle.as_ptr()
        }
        pub fn length(&self) -> u64 {
            self.context.representation.length
        }
        pub fn disk_cache_enabled(&self) -> bool {
            self.context.disk_cache_enabled()
        }
        pub fn is_closed(&self) -> bool {
            self.context.closed.load(Ordering::Acquire)
        }
        /// Cooperative cancellation; an in-flight blocking HTTP operation is
        /// additionally bounded by its finite whole-request timeout.
        pub fn close(&self) {
            self.context.close();
        }
        pub fn cancel(&self) {
            self.close();
        }
    }
    impl Drop for OwnedHttpDataSource {
        fn drop(&mut self) {
            self.context.close();
            unsafe {
                AMediaDataSource_delete(self.handle.as_ptr());
            }
            // Box is freed only AFTER deletion, not from the repeatable close callback.
        }
    }
}
#[cfg(target_os = "android")]
pub use ndk::OwnedHttpDataSource;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::thread;
    use tvbox_network::{LocalRequest, LocalResponse, LocalServer, MAX_RANGE_BUFFER_BYTES};

    struct OneResponse(Option<TransportResponse>);
    impl Transport for OneResponse {
        fn send(&mut self, _: &Request) -> Result<TransportResponse, TransportError> {
            Ok(self.0.take().expect("exactly one request"))
        }
    }
    fn fixture_headers(start: u64, end: u64, total: u64) -> Headers {
        Headers::from_pairs([
            ("content-range", format!("bytes {start}-{end}/{total}")),
            ("content-length", (end - start + 1).to_string()),
            ("etag", "\"fixture-v1\"".into()),
        ])
        .unwrap()
    }
    fn fixture_fetch(
        pool: BufferPool,
        headers: Headers,
        body: Vec<u8>,
        expected: Option<&Representation>,
    ) -> Result<Response, HttpSourceError> {
        let session = RangeSession::with_pool("https://fixture.invalid/video", pool).unwrap();
        fetch(
            &session,
            &Headers::new(),
            OneResponse(Some(TransportResponse::from_bytes(206, headers, body))),
            ByteRange::new(0, Some(15)).unwrap(),
            expected,
            CancellationToken::new(),
        )
    }
    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::var_os("TVBOX_HTTP_SOURCE_TEST_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let path = root.join(format!(
                "http-source-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn server(data: Vec<u8>, requests: Arc<AtomicUsize>) -> LocalServer {
        LocalServer::bind("127.0.0.1:0", 2, 16, move |request: &LocalRequest| {
            requests.fetch_add(1, Ordering::Relaxed);
            assert_eq!(request.header("accept-encoding"), Some("identity"));
            if let Some(value) = request.header("if-match") {
                assert_eq!(value, "\"fixture-v1\"");
            }
            let mut response =
                LocalResponse::serve_bytes_with_range(&data, request.header("range"));
            response
                .headers
                .push(("ETag".into(), "\"fixture-v1\"".into()));
            response
        })
        .unwrap()
    }

    #[test]
    fn validates_inputs_before_any_network() {
        let pool = BufferPool::new(2, 16);
        for uri in [
            "file:///movie",
            "ftp://host/movie",
            "https://user:secret@host/movie",
            "https://host/movie#fragment",
        ] {
            assert!(
                SourceContext::open(uri, &[], None, pool.clone(), CancellationToken::new())
                    .is_err()
            );
        }
        assert!(SourceContext::open(
            "https://host/movie.m3u8?secret=x",
            &[],
            None,
            pool.clone(),
            CancellationToken::new()
        )
        .is_err());
        assert!(SourceContext::open(
            "https://host/movie",
            &[],
            None,
            BufferPool::new(3, 16),
            CancellationToken::new()
        )
        .is_err());
        assert!(SourceContext::open(
            "https://host/movie",
            &[],
            None,
            BufferPool::new(2, MAX_RANGE_BUFFER_BYTES + 1),
            CancellationToken::new()
        )
        .is_err());
        for headers in [
            vec![("Range".into(), "bytes=0-1".into())],
            vec![("x-test".into(), "bad\r\nvalue".into())],
            vec![
                ("Cookie".into(), "a=1".into()),
                ("cookie".into(), "b=2".into()),
            ],
        ] {
            assert!(SourceContext::open(
                "https://host/movie",
                &headers,
                None,
                pool.clone(),
                CancellationToken::new()
            )
            .is_err());
        }
    }

    #[test]
    fn response_keeps_permit_until_storage_is_consumed() {
        let pool = BufferPool::new(2, 16);
        let response =
            fixture_fetch(pool.clone(), fixture_headers(0, 15, 100), vec![9; 16], None).unwrap();
        assert_eq!(pool.active(), 1);
        assert_eq!(response.body(), &[9; 16]);
        drop(response);
        assert_eq!(pool.active(), 0);
        assert_eq!(pool.available(), 1);
        let response =
            fixture_fetch(pool.clone(), fixture_headers(0, 15, 100), vec![8; 16], None).unwrap();
        drop(response);
        assert_eq!(pool.available(), 1);
    }

    #[test]
    fn rejects_bad_ranges_and_truncation_without_leaking_permits() {
        let pool = BufferPool::new(2, 16);
        for headers in [
            fixture_headers(1, 16, 100),
            fixture_headers(0, 14, 100),
            Headers::from_pairs([("content-range", "bytes 0-15/*")]).unwrap(),
            Headers::from_pairs([("content-range", "bytes 0-15/18446744073709551615")]).unwrap(),
        ] {
            assert!(fixture_fetch(pool.clone(), headers, vec![1; 16], None).is_err());
            assert_eq!(pool.active(), 0);
        }
        assert!(
            fixture_fetch(pool.clone(), fixture_headers(0, 15, 100), vec![1; 8], None).is_err()
        );
        assert_eq!(pool.active(), 0);
        let expected = Representation {
            length: 100,
            strong_etag: Some("\"fixture-v2\"".into()),
        };
        assert!(matches!(
            fixture_fetch(
                pool.clone(),
                fixture_headers(0, 15, 100),
                vec![1; 16],
                Some(&expected)
            ),
            Err(HttpSourceError::ResourceChanged)
        ));
        assert_eq!(pool.active(), 0);
        let expected = Representation {
            length: 101,
            strong_etag: None,
        };
        assert!(matches!(
            fixture_fetch(
                pool,
                fixture_headers(0, 15, 100),
                vec![1; 16],
                Some(&expected)
            ),
            Err(HttpSourceError::ResourceChanged)
        ));
    }

    #[test]
    fn unsupported_status_is_rejected_before_reading_body() {
        struct MustNotRead;
        impl Read for MustNotRead {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("unsupported movie body must not be read")
            }
        }
        let pool = BufferPool::new(2, 16);
        let session =
            RangeSession::with_pool("https://fixture.invalid/video", pool.clone()).unwrap();
        for status in [200, 302, 412, 416] {
            let result = fetch(
                &session,
                &Headers::new(),
                OneResponse(Some(TransportResponse::new(
                    status,
                    Headers::new(),
                    Box::new(MustNotRead),
                ))),
                ByteRange::new(0, Some(15)).unwrap(),
                None,
                CancellationToken::new(),
            );
            assert!(result.is_err());
            assert_eq!(pool.active(), 0);
        }
    }

    #[test]
    fn rejects_encoded_duplicate_and_playlist_representations() {
        let pool = BufferPool::new(2, 16);
        let mut encoded = fixture_headers(0, 15, 100);
        encoded.set("content-encoding", "gzip").unwrap();
        assert!(matches!(
            fixture_fetch(pool.clone(), encoded, vec![1; 16], None),
            Err(HttpSourceError::Unsupported(_))
        ));
        let mut duplicate = fixture_headers(0, 15, 100);
        duplicate
            .push(tvbox_network::Header::new("content-range", "bytes 0-15/100").unwrap())
            .unwrap();
        assert!(fixture_fetch(pool.clone(), duplicate, vec![1; 16], None).is_err());
        assert!(matches!(
            fixture_fetch(
                pool.clone(),
                fixture_headers(0, 15, 100),
                b"#EXTM3U\n12345678".to_vec(),
                None
            ),
            Err(HttpSourceError::Unsupported(_))
        ));
        assert_eq!(pool.active(), 0);
    }

    #[test]
    fn observer_cancels_shared_pool_admission() {
        let pool = BufferPool::new(1, 16);
        let held = pool.take();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let token = CancellationToken::with_observer(move || flag.load(Ordering::Acquire));
        let (sent, received) = std::sync::mpsc::channel();
        let worker_pool = pool.clone();
        let worker = thread::spawn(move || {
            struct Notifies {
                sent: std::sync::mpsc::Sender<()>,
                response: Option<TransportResponse>,
            }
            impl Transport for Notifies {
                fn send(&mut self, _: &Request) -> Result<TransportResponse, TransportError> {
                    self.sent.send(()).unwrap();
                    Ok(self.response.take().unwrap())
                }
            }
            let session =
                RangeSession::with_pool("https://fixture.invalid/video", worker_pool).unwrap();
            fetch(
                &session,
                &Headers::new(),
                Notifies {
                    sent,
                    response: Some(TransportResponse::from_bytes(
                        206,
                        fixture_headers(0, 15, 100),
                        vec![1; 16],
                    )),
                },
                ByteRange::new(0, Some(15)).unwrap(),
                None,
                token,
            )
        });
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        cancelled.store(true, Ordering::Release);
        assert!(matches!(
            worker.join().unwrap(),
            Err(HttpSourceError::Cancelled)
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(pool.active(), 1);
        drop(held);
        assert_eq!(pool.active(), 0);
    }

    #[test]
    fn sparse_cache_reopens_only_complete_identity_matched_windows() {
        let directory = TestDirectory::new();
        let headers =
            validated_headers(&[("Authorization".into(), "secret-bearer".into())]).unwrap();
        let representation = Representation {
            length: 40,
            strong_etag: Some("\"secret-etag\"".into()),
        };
        let uri = "https://fixture.invalid/movie?token=secret-query";
        let mut cache = DiskCache::open(&directory.0, uri, &headers, &representation, 16).unwrap();
        let mut output = [0; 8];
        assert!(!cache.read(0, 0, &mut output).unwrap());
        assert!(cache.write(0, 0, &[1; 8]).is_err());
        cache.write(0, 0, &[7; 16]).unwrap();
        assert!(cache.read(0, 8, &mut output).unwrap());
        assert_eq!(output, [7; 8]);
        assert!(cache.read(0, 12, &mut output).is_err());
        drop(cache);
        let mut reopened =
            DiskCache::open(&directory.0, uri, &headers, &representation, 16).unwrap();
        assert!(reopened.read(0, 0, &mut output).unwrap());
        assert!(!reopened.read(1, 16, &mut output).unwrap());
        assert_eq!(reopened.data.metadata().unwrap().len(), 40);
        drop(reopened);
        for entry in std::fs::read_dir(&directory.0).unwrap() {
            let path = entry.unwrap().path();
            assert!(!path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("secret"));
            if path.extension().unwrap() == "ranges" {
                assert!(!std::fs::read(&path)
                    .unwrap()
                    .windows(6)
                    .any(|bytes| bytes == b"secret"));
            }
        }
        let other = Representation {
            length: 40,
            strong_etag: Some("\"different\"".into()),
        };
        let mut fresh = DiskCache::open(&directory.0, uri, &headers, &other, 16).unwrap();
        assert!(!fresh.read(0, 0, &mut output).unwrap());
        let alternate =
            validated_headers(&[("Authorization".into(), "different-bearer".into())]).unwrap();
        assert_ne!(
            cache_identity(uri, &headers, &representation, 16),
            cache_identity(uri, &alternate, &representation, 16)
        );
    }

    #[test]
    fn real_http_reads_are_bounded_cacheable_and_close_is_repeatable() {
        let directory = TestDirectory::new();
        let requests = Arc::new(AtomicUsize::new(0));
        let data: Vec<_> = (0..100).collect();
        let server = server(data.clone(), requests.clone());
        let uri = format!("http://{}/movie", server.local_addr());
        let pool = BufferPool::new(2, 16);
        let mut context = SourceContext::open(
            &uri,
            &[],
            Some(&directory.0),
            pool.clone(),
            CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(context.representation.length, 100);
        assert!(context.disk_cache_enabled());
        let mut output = [0; 40];
        assert_eq!(context.read_at(14, &mut output).unwrap(), 2);
        assert_eq!(&output[..2], &data[14..16]);
        assert_eq!(pool.active(), 0);
        let after_fill = requests.load(Ordering::Relaxed);
        assert_eq!(context.read_at(8, &mut output[..8]).unwrap(), 8);
        assert_eq!(&output[..8], &data[8..16]);
        assert_eq!(requests.load(Ordering::Relaxed), after_fill);
        assert_eq!(context.read_at(96, &mut output).unwrap(), 4);
        assert_eq!(&output[..4], &data[96..100]);
        assert_eq!(context.read_at(100, &mut output).unwrap(), 0);
        assert_eq!(
            context
                .read_at(u64::MAX, &mut output)
                .unwrap_err()
                .to_string(),
            "invalid HTTP media offset"
        );
        let userdata = (&mut *context as *mut SourceContext).cast::<c_void>();
        unsafe {
            assert_eq!(
                read_at_callback(std::ptr::null_mut(), -1, std::ptr::null_mut(), 0),
                0
            );
            assert_eq!(
                read_at_callback(userdata, -1, output.as_mut_ptr().cast(), 1),
                EINVAL
            );
            assert_eq!(
                read_at_callback(userdata, 100, output.as_mut_ptr().cast(), 1),
                -1
            );
            assert_eq!(get_size_callback(userdata), 100);
            close_callback(userdata);
            close_callback(userdata);
            assert_eq!(
                read_at_callback(userdata, 0, output.as_mut_ptr().cast(), 1),
                ECANCELED
            );
            assert_eq!(get_size_callback(userdata), -1);
        }
        assert_eq!(pool.active(), 0);
        assert!(!context.disk_cache_enabled());
    }

    #[test]
    fn concurrent_reads_share_two_permits_without_retaining_idle_windows() {
        let requests = Arc::new(AtomicUsize::new(0));
        let server = server(vec![42; 100], requests);
        let pool = BufferPool::new(2, 16);
        let context: Arc<SourceContext> = Arc::from(
            SourceContext::open(
                &format!("http://{}/movie", server.local_addr()),
                &[],
                None,
                pool.clone(),
                CancellationToken::new(),
            )
            .unwrap(),
        );
        thread::scope(|scope| {
            for index in 0..12 {
                let context = context.clone();
                scope.spawn(move || {
                    let mut output = [0; 8];
                    let count = context.read_at(index * 7, &mut output).unwrap();
                    assert!(count > 0 && count <= 8);
                    assert!(output[..count].iter().all(|byte| *byte == 42));
                });
            }
        });
        assert_eq!(pool.active(), 0);
        assert!(pool.available() <= 2);
        context.close();
    }

    #[test]
    fn large_offsets_fetch_only_consumed_bytes_without_movie_allocation() {
        let server = LocalServer::bind("127.0.0.1:0", 2, 8, |request: &LocalRequest| {
            let (start, end) = request
                .header("range")
                .unwrap()
                .strip_prefix("bytes=")
                .unwrap()
                .split_once('-')
                .unwrap();
            let (start, end) = (start.parse::<u64>().unwrap(), end.parse::<u64>().unwrap());
            assert!(end - start < 16);
            LocalResponse {
                status: 206,
                reason: "Partial Content",
                headers: vec![
                    (
                        "Content-Range".into(),
                        format!("bytes {start}-{end}/{}", i64::MAX),
                    ),
                    ("ETag".into(), "\"large-v1\"".into()),
                ],
                body: (start..=end).map(|offset| offset as u8).collect(),
            }
        })
        .unwrap();
        let pool = BufferPool::new(2, 16);
        let mut context = SourceContext::open(
            &format!("http://{}/movie", server.local_addr()),
            &[],
            None,
            pool.clone(),
            CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(context.representation.length, i64::MAX as u64);
        let offset = (1u64 << 32) + 9;
        let mut output = [0; 32];
        assert_eq!(context.read_at(offset, &mut output[..3]).unwrap(), 3);
        assert_eq!(&output[..3], &[9, 10, 11]);
        let userdata = (&mut *context as *mut SourceContext).cast();
        assert_eq!(
            unsafe {
                read_at_callback(
                    userdata,
                    offset as i64,
                    output.as_mut_ptr().cast(),
                    usize::MAX,
                )
            },
            7
        );
        assert_eq!(&output[..7], &[9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(pool.active(), 0);
        assert_eq!(context.read_at(i64::MAX as u64, &mut output).unwrap(), 0);
        context.close();
    }

    #[test]
    fn identity_change_closes_source_instead_of_serving_old_cached_ranges() {
        let directory = TestDirectory::new();
        let changed = Arc::new(AtomicBool::new(false));
        let flag = changed.clone();
        let server = LocalServer::bind("127.0.0.1:0", 2, 8, move |request: &LocalRequest| {
            if flag.load(Ordering::Acquire) {
                return LocalResponse {
                    status: 412,
                    reason: "Precondition Failed",
                    headers: vec![],
                    body: vec![],
                };
            }
            let mut response =
                LocalResponse::serve_bytes_with_range(&[7; 64], request.header("range"));
            response
                .headers
                .push(("ETag".into(), "\"fixture-v1\"".into()));
            response
        })
        .unwrap();
        let context = SourceContext::open(
            &format!("http://{}/movie", server.local_addr()),
            &[],
            Some(&directory.0),
            BufferPool::new(2, 16),
            CancellationToken::new(),
        )
        .unwrap();
        let mut output = [0; 8];
        context.read_at(0, &mut output).unwrap();
        changed.store(true, Ordering::Release);
        assert!(matches!(
            context.read_at(16, &mut output),
            Err(HttpSourceError::ResourceChanged)
        ));
        assert!(context.closed.load(Ordering::Acquire));
        assert!(matches!(
            context.read_at(0, &mut output),
            Err(HttpSourceError::Cancelled)
        ));
        assert!(!context.disk_cache_enabled());
    }

    #[test]
    fn close_cancels_inflight_admission_without_waiting_for_cache_lock() {
        let (sent, received) = std::sync::mpsc::channel();
        let server = LocalServer::bind("127.0.0.1:0", 2, 8, move |request: &LocalRequest| {
            sent.send(()).unwrap();
            let mut response =
                LocalResponse::serve_bytes_with_range(&[7; 64], request.header("range"));
            response
                .headers
                .push(("ETag".into(), "\"fixture-v1\"".into()));
            response
        })
        .unwrap();
        let pool = BufferPool::new(2, 16);
        let context: Arc<SourceContext> = Arc::from(
            SourceContext::open(
                &format!("http://{}/movie", server.local_addr()),
                &[],
                None,
                pool.clone(),
                CancellationToken::new(),
            )
            .unwrap(),
        );
        received.recv_timeout(Duration::from_secs(2)).unwrap(); // probe
        let held_a = pool.take();
        let held_b = pool.take();
        let worker_context = context.clone();
        let worker = thread::spawn(move || worker_context.read_at(16, &mut [0; 8]));
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        let cache_guard = context.cache.lock().unwrap();
        let start = Instant::now();
        context.close();
        assert!(start.elapsed() < Duration::from_secs(1));
        drop(cache_guard);
        assert!(matches!(
            worker.join().unwrap(),
            Err(HttpSourceError::Cancelled)
        ));
        drop(held_a);
        drop(held_b);
        assert_eq!(pool.active(), 0);
    }

    #[test]
    fn weak_etag_is_not_persistent_identity_and_size_uses_ssize_t() {
        let weak = Headers::from_pairs([("etag", "W/\"weak\"")]).unwrap();
        assert_eq!(strong_etag(&weak).unwrap(), None);
        let missing = Headers::new();
        assert_eq!(strong_etag(&missing).unwrap(), None);
        let requests = Arc::new(AtomicUsize::new(0));
        let server = server(vec![1; 8], requests);
        let mut context = SourceContext::open(
            &format!("http://{}/movie", server.local_addr()),
            &[],
            None,
            BufferPool::new(2, 16),
            CancellationToken::new(),
        )
        .unwrap();
        context.representation.length = i64::MAX as u64;
        let userdata = (&mut *context as *mut SourceContext).cast();
        assert_eq!(
            unsafe { get_size_callback(userdata) },
            if cfg!(target_pointer_width = "32") {
                -1
            } else {
                isize::MAX
            }
        );
        context.close();
    }
}

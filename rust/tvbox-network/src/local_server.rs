//! Multi-threaded local HTTP management & Range/WebDAV service (TVBox port 9978 core).
//!
//! Uses a bounded worker pool on top of `TcpListener` so LAN management requests,
//! push-URL actions, and local Range playback proxy streams never stall on a single
//! thread and never leak unbounded threads or memory.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const MAX_REQUEST_HEADER_BYTES: usize = 32 * 1024;
const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct LocalRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl LocalRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct LocalResponse {
    pub status: u16,
    pub reason: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl LocalResponse {
    pub fn ok_text(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())],
            body: body.into(),
        }
    }

    pub fn ok_json(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: vec![(
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            )],
            body: body.into(),
        }
    }

    pub fn not_found() -> Self {
        Self {
            status: 404,
            reason: "Not Found",
            headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())],
            body: b"not found".to_vec(),
        }
    }

    pub fn serve_bytes_with_range(data: &[u8], range_header: Option<&str>) -> Self {
        if let Some(range) = range_header {
            if let Some(spec) = range.trim().strip_prefix("bytes=") {
                if let Some((start_s, end_s)) = spec.split_once('-') {
                    if let Ok(start) = start_s.trim().parse::<usize>() {
                        if start < data.len() {
                            let end = if end_s.trim().is_empty() {
                                data.len() - 1
                            } else {
                                end_s
                                    .trim()
                                    .parse::<usize>()
                                    .unwrap_or(data.len() - 1)
                                    .min(data.len() - 1)
                            };
                            if start <= end {
                                let slice = data[start..=end].to_vec();
                                return Self {
                                    status: 206,
                                    reason: "Partial Content",
                                    headers: vec![
                                        ("Accept-Ranges".into(), "bytes".into()),
                                        (
                                            "Content-Range".into(),
                                            format!("bytes {start}-{end}/{}", data.len()),
                                        ),
                                        ("Content-Type".into(), "application/octet-stream".into()),
                                    ],
                                    body: slice,
                                };
                            }
                        }
                    }
                }
            }
            return Self {
                status: 416,
                reason: "Range Not Satisfiable",
                headers: vec![("Content-Range".into(), format!("bytes */{}", data.len()))],
                body: Vec::new(),
            };
        }
        Self {
            status: 200,
            reason: "OK",
            headers: vec![
                ("Accept-Ranges".into(), "bytes".into()),
                ("Content-Type".into(), "application/octet-stream".into()),
            ],
            body: data.to_vec(),
        }
    }
}

pub trait LocalHandler: Send + Sync + 'static {
    fn handle(&self, request: &LocalRequest) -> LocalResponse;
}

impl<F> LocalHandler for F
where
    F: Fn(&LocalRequest) -> LocalResponse + Send + Sync + 'static,
{
    fn handle(&self, request: &LocalRequest) -> LocalResponse {
        (self)(request)
    }
}

struct QueueState {
    connections: VecDeque<TcpStream>,
    closed: bool,
}

/// Bounded multi-threaded local HTTP server.
pub struct LocalServer {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    accept_thread: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
}

impl LocalServer {
    pub fn bind<H: LocalHandler>(
        addr: &str,
        worker_count: usize,
        queue_capacity: usize,
        handler: H,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(false)?;

        let worker_count = worker_count.clamp(1, 128);
        let stack_size = if cfg!(target_pointer_width = "64") {
            512 * 1024
        } else {
            256 * 1024
        };
        let queue_capacity = queue_capacity.max(1);
        let shutdown = Arc::new(AtomicBool::new(false));
        let queue = Arc::new((
            Mutex::new(QueueState {
                connections: VecDeque::with_capacity(queue_capacity),
                closed: false,
            }),
            Condvar::new(),
        ));
        let handler: Arc<dyn LocalHandler> = Arc::new(handler);

        // Own partial initialization immediately: a spawn failure closes the
        // inbox and joins workers already created, rather than leaking waiters.
        let mut server = Self {
            addr: local_addr,
            shutdown: Arc::clone(&shutdown),
            queue: Arc::clone(&queue),
            accept_thread: None,
            workers: Vec::with_capacity(worker_count),
        };
        for idx in 0..worker_count {
            let worker_queue = Arc::clone(&queue);
            let worker_handler = Arc::clone(&handler);
            let handle = thread::Builder::new()
                .name(format!("tvbox-local-http-{idx}"))
                .stack_size(stack_size)
                .spawn(move || worker_loop(worker_queue, worker_handler))?;
            server.workers.push(handle);
        }

        let accept_shutdown = Arc::clone(&shutdown);
        let accept_queue = Arc::clone(&queue);
        let accept_thread = thread::Builder::new()
            .name("tvbox-local-http-accept".into())
            .stack_size(stack_size)
            .spawn(move || {
                for incoming in listener.incoming() {
                    if accept_shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    let (lock, ready) = &*accept_queue;
                    let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.closed {
                        break;
                    }
                    if guard.connections.len() < queue_capacity {
                        guard.connections.push_back(stream);
                        ready.notify_one();
                    }
                }
            })?;

        server.accept_thread = Some(accept_thread);
        Ok(server)
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        {
            let (lock, ready) = &*self.queue;
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            guard.closed = true;
            guard.connections.clear();
            ready.notify_all();
        }
        // Wake blocking accept() cleanly.
        if self.accept_thread.is_some() {
            let wake_address = if self.addr.ip().is_unspecified() {
                SocketAddr::new(
                    if self.addr.is_ipv4() {
                        std::net::Ipv4Addr::LOCALHOST.into()
                    } else {
                        std::net::Ipv6Addr::LOCALHOST.into()
                    },
                    self.addr.port(),
                )
            } else {
                self.addr
            };
            let _ = TcpStream::connect_timeout(&wake_address, Duration::from_millis(50));
        }
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn worker_loop(queue: Arc<(Mutex<QueueState>, Condvar)>, handler: Arc<dyn LocalHandler>) {
    loop {
        let stream = {
            let (lock, ready) = &*queue;
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if let Some(stream) = guard.connections.pop_front() {
                    break stream;
                }
                if guard.closed {
                    return;
                }
                guard = ready.wait(guard).unwrap_or_else(|p| p.into_inner());
            }
        };
        let _ = handle_connection(stream, &*handler);
    }
}

fn read_line_bounded(reader: &mut impl BufRead, remaining: usize) -> io::Result<String> {
    let mut bytes = Vec::new();
    let read = reader
        .take(remaining as u64 + 1)
        .read_until(b'\n', &mut bytes)?;
    if read == 0 || read > remaining || !bytes.ends_with(b"\r\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or oversized HTTP line",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "HTTP header is not UTF-8"))
}

fn handle_connection(mut stream: TcpStream, handler: &dyn LocalHandler) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let request_line = read_line_bounded(&mut reader, MAX_REQUEST_HEADER_BYTES)?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP method"))?;
    let path = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP target"))?;
    let version = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP version"))?;
    if parts.next().is_some()
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
        || !path.starts_with('/')
        || crate::HttpMethod::custom(method).is_err()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid HTTP request line",
        ));
    }
    let mut headers = crate::Headers::new();
    let mut header_bytes = request_line.len();
    loop {
        let line = read_line_bounded(
            &mut reader,
            MAX_REQUEST_HEADER_BYTES.saturating_sub(header_bytes),
        )?;
        header_bytes += line.len();
        if line == "\r\n" {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        let (key, value) = line
            .split_once(':')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid request header"))?;
        headers
            .push(crate::Header::new(key, value.trim()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid request header")
            })?)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "too many request headers"))?;
    }
    if headers.contains("transfer-encoding") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request transfer encoding unsupported",
        ));
    }
    let mut content_length = None;
    for header in headers
        .iter()
        .filter(|header| header.name() == "content-length")
    {
        if header.value().is_empty() || !header.value().bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid content length",
            ));
        }
        let length = header
            .value()
            .parse::<usize>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid content length"))?;
        if content_length.is_some_and(|previous| previous != length) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "conflicting content lengths",
            ));
        }
        content_length = Some(length);
    }
    let content_length = content_length.unwrap_or(0);
    if content_length > MAX_REQUEST_BODY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request body too large",
        ));
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;
    let request = LocalRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers: headers
            .iter()
            .map(|header| (header.name().to_string(), header.value().to_string()))
            .collect(),
        body,
    };
    let response = handler.handle(&request);
    if !(100..=599).contains(&response.status)
        || response.reason.chars().any(char::is_control)
        || response.body.len() > crate::MAX_RANGE_BUFFER_BYTES
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or oversized HTTP response",
        ));
    }
    let response_headers =
        crate::Headers::from_pairs(response.headers.iter().map(|(key, value)| (key, value)))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid response headers"))?;
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        response.reason,
        response.body.len()
    )?;
    for header in response_headers.iter() {
        if !matches!(
            header.name(),
            "content-length" | "connection" | "transfer-encoding"
        ) {
            write!(stream, "{}: {}\r\n", header.name(), header.value())?;
        }
    }
    stream.write_all(b"\r\n")?;
    if method != "HEAD" {
        stream.write_all(&response.body)?;
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_transport::StdHttpTransport;
    use crate::{ByteRange, HttpMethod, ParallelNetworkClient, RangeSession, Request};

    #[test]
    fn parallel_client_fetches_and_ranges_from_multithreaded_local_server() {
        let payload: Arc<Vec<u8>> = Arc::new((0..65536).map(|i| (i % 251) as u8).collect());
        let server_payload = Arc::clone(&payload);
        let server = LocalServer::bind("127.0.0.1:0", 4, 16, move |req: &LocalRequest| {
            if req.path == "/status" {
                LocalResponse::ok_json(b"{\"status\":\"ok\"}".to_vec())
            } else if req.path == "/video.mp4" {
                LocalResponse::serve_bytes_with_range(&server_payload, req.header("Range"))
            } else {
                LocalResponse::not_found()
            }
        })
        .expect("local server should bind");

        let base = format!("http://{}", server.local_addr());

        // 1. Multi-threaded parallel HTTP GETs
        let parallel = ParallelNetworkClient::with_defaults(StdHttpTransport::new, 3, 8).unwrap();
        let handles: Vec<_> = (0..6)
            .map(|_| {
                parallel
                    .submit(Request::new(HttpMethod::Get, format!("{base}/status")).unwrap())
                    .unwrap()
            })
            .collect();
        for handle in handles {
            let resp = handle.wait().expect("HTTP GET should succeed");
            assert_eq!(resp.status(), 200);
            assert_eq!(resp.body(), b"{\"status\":\"ok\"}");
        }

        // 2. Bounded 24 MiB RangeSession over real HTTP 206 Partial Content
        let session = RangeSession::new(format!("{base}/video.mp4")).unwrap();
        let mut client = session.network_client(StdHttpTransport::new());
        let req = session
            .request(ByteRange::new(1024, Some(5119)).unwrap())
            .unwrap();
        let resp = client.execute(req).expect("Range 206 should succeed");
        assert_eq!(resp.status(), 206);
        assert_eq!(resp.body(), &payload[1024..=5119]);
        drop(resp);
        assert_eq!(session.buffer_pool().active(), 0);
    }
}

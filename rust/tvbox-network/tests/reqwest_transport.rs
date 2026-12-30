use rcgen::{BasicConstraints, CertificateParams, IsCa};
use rustls::{Certificate, PrivateKey, ServerConfig, ServerConnection, StreamOwned};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tvbox_network::{
    ByteRange, CancellationToken, HttpMethod, NetworkClient, NetworkError, ParallelNetworkClient,
    RedirectPolicy, Request, ReqwestTransport, ReqwestTransportConfig, RetryPolicy, Transport,
    TransportError,
};

const IO_TIMEOUT: Duration = Duration::from_secs(3);

// All fixtures bind only loopback and keep keys/certificates in memory. Socket
// timeouts and the stop flag also make assertion failures clean up boundedly.
struct Fixture {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Fixture {
    fn new(handler: impl Fn(TcpStream) + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_accepted = accepted.clone();
        let worker_stop = stop.clone();
        let handler = Arc::new(handler);
        let worker = thread::spawn(move || {
            let mut connections = Vec::new();
            while !worker_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // Windows accepted sockets inherit the listener's mode.
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
                        stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
                        worker_accepted.fetch_add(1, Ordering::SeqCst);
                        let handler = handler.clone();
                        connections.push(thread::spawn(move || handler(stream)));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("loopback accept failed: {error}"),
                }
            }
            for connection in connections {
                connection.join().unwrap();
            }
        });
        Self {
            addr,
            accepted,
            stop,
            worker: Some(worker),
        }
    }

    fn http(handler: impl Fn(WireRequest, &mut TcpStream) -> bool + Send + Sync + 'static) -> Self {
        Self::new(move |mut stream| {
            while let Ok(request) = read_request(&mut stream) {
                if !handler(request, &mut stream) {
                    break;
                }
            }
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap();
    }
}

#[derive(Debug)]
struct WireRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl WireRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn read_request(reader: &mut impl Read) -> io::Result<WireRequest> {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        bytes.push(byte[0]);
        if bytes.len() > 64 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized request",
            ));
        }
    }
    let text = String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut lines = text.split("\r\n");
    let mut start = lines.next().unwrap().split_whitespace();
    let method = start.next().unwrap().to_string();
    let path = start.next().unwrap().to_string();
    let headers: Vec<_> = lines
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_ascii_lowercase(), value.trim().to_string())
        })
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .map(|(_, value)| value.parse::<usize>().unwrap())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(WireRequest {
        method,
        path,
        headers,
        body,
    })
}

fn reply(
    writer: &mut impl Write,
    status: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    keep_alive: bool,
) {
    write!(
        writer,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n",
        body.len()
    )
    .unwrap();
    for (name, value) in headers {
        write!(writer, "{name}: {value}\r\n").unwrap();
    }
    write!(
        writer,
        "Connection: {}\r\n\r\n",
        if keep_alive { "keep-alive" } else { "close" }
    )
    .unwrap();
    writer.write_all(body).unwrap();
    writer.flush().unwrap();
}

fn transport() -> ReqwestTransport {
    ReqwestTransport::with_config(ReqwestTransportConfig {
        connect_timeout: Duration::from_secs(1),
        request_timeout: IO_TIMEOUT,
        ..ReqwestTransportConfig::default()
    })
    .unwrap()
}

#[test]
fn http_range_preserves_bytes_headers_and_identity() {
    let fixture = Fixture::http(|request, stream| {
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/media?part=1");
        assert_eq!(request.header("range"), Some("bytes=2-5"));
        assert_eq!(request.header("accept-encoding"), Some("identity"));
        reply(
            stream,
            "206 Partial Content",
            &[("Content-Range", "bytes 2-5/10"), ("X-Media", "loopback")],
            b"2345",
            false,
        );
        false
    });
    let request = Request::builder(fixture.url("/media?part=1"))
        .unwrap()
        .header("Accept-Encoding", "gzip, br")
        .unwrap()
        .range(ByteRange::new(2, Some(5)).unwrap())
        .build()
        .unwrap();
    let response = NetworkClient::new(transport()).execute(request).unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.body(), b"2345");
    assert_eq!(response.headers().get("content-length"), Some("4"));
    assert_eq!(
        response.headers().get("content-range"),
        Some("bytes 2-5/10")
    );
    assert_eq!(response.headers().get("x-media"), Some("loopback"));
}

#[test]
fn encoded_response_is_not_automatically_decompressed() {
    // A valid gzip member containing "hello".
    const GZIP: &[u8] = &[
        0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 3, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 7, 0, 0x86, 0xa6,
        0x10, 0x36, 5, 0, 0, 0,
    ];
    let fixture = Fixture::http(|request, stream| {
        assert_eq!(request.header("accept-encoding"), Some("identity"));
        reply(
            stream,
            "206 Partial Content",
            &[
                ("Content-Encoding", "gzip"),
                ("Content-Range", "bytes 0-24/25"),
            ],
            GZIP,
            false,
        );
        false
    });
    let request = Request::builder(fixture.url("/encoded"))
        .unwrap()
        .range(ByteRange::new(0, Some(24)).unwrap())
        .build()
        .unwrap();
    let response = NetworkClient::new(transport()).execute(request).unwrap();
    assert_eq!(response.body(), GZIP);
    assert_eq!(response.headers().get("content-encoding"), Some("gzip"));
    assert_eq!(response.headers().get("content-length"), Some("25"));
}

#[test]
fn redirects_are_exposed_and_followed_only_by_core_policy() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server_hits = hits.clone();
    let fixture = Fixture::http(move |request, stream| {
        server_hits.fetch_add(1, Ordering::SeqCst);
        match request.path.as_str() {
            "/redirect" => reply(
                stream,
                "307 Temporary Redirect",
                &[("Location", "/media")],
                b"",
                false,
            ),
            "/media" => {
                assert_eq!(request.header("range"), Some("bytes=1-3"));
                reply(
                    stream,
                    "206 Partial Content",
                    &[("Content-Range", "bytes 1-3/10")],
                    b"123",
                    false,
                );
            }
            other => panic!("unexpected request path {other}"),
        }
        false
    });
    let mut client = NetworkClient::new(transport());
    let no_follow = Request::new(HttpMethod::Get, fixture.url("/redirect")).unwrap();
    let response = client.execute(no_follow).unwrap();
    assert_eq!(response.status(), 307);
    assert_eq!(response.headers().get("location"), Some("/media"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let follow = Request::builder(fixture.url("/redirect"))
        .unwrap()
        .range(ByteRange::new(1, Some(3)).unwrap())
        .redirect_policy(RedirectPolicy::limited(1))
        .build()
        .unwrap();
    let response = client.execute(follow).unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.body(), b"123");
    assert_eq!(response.url().as_str(), fixture.url("/media"));
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[test]
fn core_rejects_cross_origin_redirect_without_contacting_target() {
    let target = Fixture::http(|_, _| panic!("cross-origin target must not be contacted"));
    let location = target.url("/private");
    let fixture = Fixture::http(move |_, stream| {
        reply(stream, "302 Found", &[("Location", &location)], b"", false);
        false
    });
    let request = Request::builder(fixture.url("/redirect"))
        .unwrap()
        .redirect_policy(RedirectPolicy::limited(1))
        .build()
        .unwrap();
    assert!(matches!(
        NetworkClient::new(transport()).execute(request),
        Err(NetworkError::CrossOriginRedirect)
    ));
    assert_eq!(target.accepted.load(Ordering::SeqCst), 0);
}

#[test]
fn status_retries_are_controlled_only_by_core_policy() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server_hits = hits.clone();
    let fixture = Fixture::http(move |_, stream| {
        let attempt = server_hits.fetch_add(1, Ordering::SeqCst);
        if attempt < 2 {
            reply(stream, "503 Service Unavailable", &[], b"busy", false);
        } else {
            reply(stream, "200 OK", &[], b"ready", false);
        }
        false
    });
    let mut client = NetworkClient::new(transport());
    let request = Request::new(HttpMethod::Get, fixture.url("/retry")).unwrap();
    assert_eq!(client.execute(request).unwrap().status(), 503);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let request = Request::builder(fixture.url("/retry"))
        .unwrap()
        .retry_policy(RetryPolicy::new(1))
        .build()
        .unwrap();
    assert_eq!(client.execute(request).unwrap().body(), b"ready");
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[test]
fn clones_reuse_the_same_connection_pool() {
    let fixture = Fixture::http(|_, stream| {
        reply(stream, "200 OK", &[], b"pooled", true);
        true
    });
    let shared = transport();
    let mut first = NetworkClient::new(shared.clone());
    let mut second = NetworkClient::new(shared.clone());
    for use_first in [true, false, true] {
        let client = if use_first { &mut first } else { &mut second };
        let request = Request::new(HttpMethod::Get, fixture.url("/pool")).unwrap();
        assert_eq!(client.execute(request).unwrap().body(), b"pooled");
    }
    assert_eq!(fixture.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn shared_client_serves_parallel_workers_concurrently() {
    let gate = Arc::new((Mutex::new(0usize), Condvar::new()));
    let overlap = Arc::new(AtomicBool::new(false));
    let server_gate = gate.clone();
    let server_overlap = overlap.clone();
    let fixture = Fixture::http(move |_, stream| {
        let (lock, changed) = &*server_gate;
        let mut arrivals = lock.lock().unwrap();
        *arrivals += 1;
        changed.notify_all();
        let (arrivals, _) = changed
            .wait_timeout_while(arrivals, Duration::from_secs(1), |count| *count < 2)
            .unwrap();
        if *arrivals >= 2 {
            server_overlap.store(true, Ordering::SeqCst);
        }
        drop(arrivals);
        reply(stream, "200 OK", &[], b"parallel", false);
        false
    });
    let shared = transport();
    let client = ParallelNetworkClient::with_defaults(move || shared.clone(), 2, 4).unwrap();
    let first = client
        .submit(Request::new(HttpMethod::Get, fixture.url("/one")).unwrap())
        .unwrap();
    let second = client
        .submit(Request::new(HttpMethod::Get, fixture.url("/two")).unwrap())
        .unwrap();
    assert_eq!(first.wait().unwrap().body(), b"parallel");
    assert_eq!(second.wait().unwrap().body(), b"parallel");
    assert!(overlap.load(Ordering::SeqCst));
}

#[test]
fn post_method_headers_and_body_reach_server() {
    let fixture = Fixture::http(|request, stream| {
        assert_eq!(request.method, "POST");
        assert_eq!(request.body, b"payload");
        assert_eq!(request.header("x-test"), Some("adapter"));
        reply(stream, "201 Created", &[], b"created", false);
        false
    });
    let request = Request::builder(fixture.url("/post"))
        .unwrap()
        .method(HttpMethod::Post)
        .header("X-Test", "adapter")
        .unwrap()
        .body(b"payload".to_vec())
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(
        NetworkClient::new(transport())
            .execute(request)
            .unwrap()
            .status(),
        201
    );
}

#[test]
fn cancellation_before_send_does_not_open_connection() {
    let fixture = Fixture::http(|_, _| panic!("cancelled request must not be sent"));
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let request = Request::builder(fixture.url("/cancel"))
        .unwrap()
        .cancellation_token(cancellation)
        .build()
        .unwrap();
    assert!(matches!(
        transport().send(&request),
        Err(TransportError::Cancelled)
    ));
    assert_eq!(fixture.accepted.load(Ordering::SeqCst), 0);
}

#[test]
fn cancellation_after_blocking_send_returns_cancelled_not_io_error() {
    let (received_tx, received_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let fixture = Fixture::http(move |_, stream| {
        received_tx.send(()).unwrap();
        if release_rx.lock().unwrap().recv_timeout(IO_TIMEOUT).is_ok() {
            reply(stream, "200 OK", &[], b"done", false);
        }
        false
    });
    let cancellation = CancellationToken::new();
    let request = Request::builder(fixture.url("/cancel-send"))
        .unwrap()
        .cancellation_token(cancellation.clone())
        .build()
        .unwrap();
    let shared = transport();
    let (result_tx, result_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        result_tx
            .send(NetworkClient::new(shared).execute(request))
            .unwrap();
    });
    received_rx.recv_timeout(IO_TIMEOUT).unwrap();
    cancellation.cancel();
    // Cancellation does not claim to abort a currently blocked send immediately.
    assert!(matches!(
        result_rx.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    release_tx.send(()).unwrap();
    assert!(matches!(
        result_rx.recv_timeout(IO_TIMEOUT).unwrap(),
        Err(NetworkError::Cancelled)
    ));
    worker.join().unwrap();
}

#[test]
fn cancellation_between_body_reads_is_reported_by_core() {
    let (body_tx, body_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let fixture = Fixture::http(move |_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\na")
            .unwrap();
        stream.flush().unwrap();
        body_tx.send(()).unwrap();
        if release_rx.lock().unwrap().recv_timeout(IO_TIMEOUT).is_ok() {
            let _ = stream.write_all(b"b");
        }
        false
    });
    let cancellation = CancellationToken::new();
    let request = Request::builder(fixture.url("/cancel-body"))
        .unwrap()
        .cancellation_token(cancellation.clone())
        .build()
        .unwrap();
    let shared = transport();
    let worker = thread::spawn(move || NetworkClient::new(shared).execute(request));
    body_rx.recv_timeout(IO_TIMEOUT).unwrap();
    cancellation.cancel();
    release_tx.send(()).unwrap();
    assert!(matches!(
        worker.join().unwrap(),
        Err(NetworkError::Cancelled)
    ));
}

#[test]
fn response_is_streaming_and_body_wait_is_bounded() {
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let fixture = Fixture::http(move |_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n")
            .unwrap();
        stream.flush().unwrap();
        if release_rx.lock().unwrap().recv_timeout(IO_TIMEOUT).is_ok() {
            let _ = stream.write_all(b"x");
        }
        false
    });
    let mut transport = ReqwestTransport::with_config(ReqwestTransportConfig {
        connect_timeout: Duration::from_millis(200),
        request_timeout: Duration::from_millis(300),
        ..ReqwestTransportConfig::default()
    })
    .unwrap();
    let request = Request::new(HttpMethod::Get, fixture.url("/stream")).unwrap();
    let started = Instant::now();
    let raw = transport.send(&request).unwrap();
    assert_eq!(raw.status(), 200); // The fixture has not released any body bytes.
    drop(raw);
    let result = NetworkClient::new(transport).execute(request);
    assert!(matches!(
        result,
        Err(NetworkError::Transport(TransportError::Io(_)))
    ));
    assert!(started.elapsed() < Duration::from_secs(2));
    release_tx.send(()).unwrap();
    release_tx.send(()).unwrap();
}

#[test]
fn whole_request_deadline_bounds_a_trickling_body() {
    let fixture = Fixture::http(|_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n")
            .unwrap();
        stream.flush().unwrap();
        for _ in 0..8 {
            // Each individual read can succeed within the request timeout, but
            // the whole body would take much longer than that deadline.
            thread::sleep(Duration::from_millis(80));
            if stream.write_all(b"x").and_then(|_| stream.flush()).is_err() {
                break;
            }
        }
        false
    });
    let transport = ReqwestTransport::with_config(ReqwestTransportConfig {
        connect_timeout: Duration::from_millis(200),
        request_timeout: Duration::from_millis(300),
        ..ReqwestTransportConfig::default()
    })
    .unwrap();
    let request = Request::new(HttpMethod::Get, fixture.url("/trickle")).unwrap();
    assert!(matches!(
        NetworkClient::new(transport).execute(request),
        Err(NetworkError::Transport(TransportError::Io(_)))
    ));
}

#[test]
fn response_header_wait_is_bounded() {
    let (received_tx, received_rx) = mpsc::channel();
    let fixture = Fixture::http(move |_, _| {
        received_tx.send(()).unwrap();
        thread::sleep(Duration::from_millis(600));
        false
    });
    let transport = ReqwestTransport::with_config(ReqwestTransportConfig {
        connect_timeout: Duration::from_millis(200),
        request_timeout: Duration::from_millis(200),
        ..ReqwestTransportConfig::default()
    })
    .unwrap();
    let started = Instant::now();
    let request = Request::new(HttpMethod::Get, fixture.url("/timeout")).unwrap();
    assert!(matches!(
        NetworkClient::new(transport).execute(request),
        Err(NetworkError::Transport(TransportError::Io(_)))
    ));
    received_rx.recv_timeout(IO_TIMEOUT).unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn zero_or_unbounded_timeouts_and_invalid_ca_are_rejected() {
    for duration in [Duration::ZERO, Duration::MAX] {
        assert!(ReqwestTransport::with_config(ReqwestTransportConfig {
            connect_timeout: duration,
            ..ReqwestTransportConfig::default()
        })
        .is_err());
        assert!(ReqwestTransport::with_config(ReqwestTransportConfig {
            request_timeout: duration,
            ..ReqwestTransportConfig::default()
        })
        .is_err());
    }
    assert!(ReqwestTransport::with_config(ReqwestTransportConfig {
        additional_root_certificates_der: vec![b"not a certificate".to_vec()],
        ..ReqwestTransportConfig::default()
    })
    .is_err());
}

struct TlsFixture {
    server: Fixture,
    ca_der: Vec<u8>,
}

impl TlsFixture {
    fn new() -> Self {
        Self::with_expired_leaf(false)
    }

    fn with_expired_leaf(expired: bool) -> Self {
        let mut ca_params = CertificateParams::new(Vec::new());
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = rcgen::Certificate::from_params(ca_params).unwrap();
        let mut leaf_params = CertificateParams::new(vec!["localhost".into()]);
        if expired {
            leaf_params.not_before = rcgen::date_time_ymd(2000, 1, 1);
            leaf_params.not_after = rcgen::date_time_ymd(2001, 1, 1);
        }
        let leaf = rcgen::Certificate::from_params(leaf_params).unwrap();
        let ca_der = ca.serialize_der().unwrap();
        let leaf_der = leaf.serialize_der_with_signer(&ca).unwrap();
        let config = Arc::new(
            ServerConfig::builder()
                .with_safe_defaults()
                .with_no_client_auth()
                .with_single_cert(
                    vec![Certificate(leaf_der)],
                    PrivateKey(leaf.serialize_private_key_der()),
                )
                .unwrap(),
        );
        let server = Fixture::new(move |stream| {
            let connection = ServerConnection::new(config.clone()).unwrap();
            let mut tls = StreamOwned::new(connection, stream);
            // Invalid trust/hostname requests are expected to fail the handshake.
            if let Ok(request) = read_request(&mut tls) {
                assert_eq!(request.header("accept-encoding"), Some("identity"));
                reply(
                    &mut tls,
                    "200 OK",
                    &[("X-Tls", "validated")],
                    b"secure",
                    false,
                );
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });
        Self { server, ca_der }
    }

    fn url(&self, host: &str) -> String {
        format!("https://{host}:{}/secure", self.server.addr.port())
    }

    fn trusted_transport(&self) -> ReqwestTransport {
        ReqwestTransport::with_config(ReqwestTransportConfig {
            connect_timeout: Duration::from_secs(1),
            request_timeout: IO_TIMEOUT,
            additional_root_certificates_der: vec![self.ca_der.clone()],
        })
        .unwrap()
    }
}

#[test]
fn https_with_explicit_test_ca_succeeds() {
    let fixture = TlsFixture::new();
    let request = Request::new(HttpMethod::Get, fixture.url("localhost")).unwrap();
    let response = NetworkClient::new(fixture.trusted_transport())
        .execute(request)
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.body(), b"secure");
    assert_eq!(response.headers().get("x-tls"), Some("validated"));
}

#[test]
fn https_default_trust_rejects_untrusted_test_ca() {
    let fixture = TlsFixture::new();
    let request = Request::new(HttpMethod::Get, fixture.url("localhost")).unwrap();
    let error = NetworkClient::new(transport())
        .execute(request)
        .unwrap_err();
    assert!(error.to_string().contains("UnknownIssuer"), "{error}");
    assert_eq!(fixture.server.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn https_trusted_ca_still_rejects_expired_certificate() {
    let fixture = TlsFixture::with_expired_leaf(true);
    let request = Request::new(HttpMethod::Get, fixture.url("localhost")).unwrap();
    let error = NetworkClient::new(fixture.trusted_transport())
        .execute(request)
        .unwrap_err();
    assert!(error.to_string().contains("Expired"), "{error}");
    assert_eq!(fixture.server.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn https_trusted_ca_still_rejects_hostname_mismatch() {
    let fixture = TlsFixture::new();
    // Only localhost is in the leaf certificate SAN, not 127.0.0.1.
    let request = Request::new(HttpMethod::Get, fixture.url("127.0.0.1")).unwrap();
    let error = NetworkClient::new(fixture.trusted_transport())
        .execute(request)
        .unwrap_err();
    assert!(error.to_string().contains("NotValidForName"), "{error}");
    assert_eq!(fixture.server.accepted.load(Ordering::SeqCst), 1);
}

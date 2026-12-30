use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tvbox_network::{
    BufferPool, ByteRange, CancellationToken, Headers, HttpMethod, NetworkClient, NetworkError,
    ParallelNetworkClient, ParallelPolicy, RangeSession, RedirectPolicy, Request, RetryPolicy,
    SameRangePolicy, Transport, TransportError, TransportResponse, MAX_RANGE_BUFFER_BYTES,
    MAX_RANGE_POOL_BUFFERS,
};

struct ScriptedTransport {
    responses: VecDeque<Result<TransportResponse, TransportError>>,
    requests: Vec<Request>,
}

impl ScriptedTransport {
    fn new(responses: Vec<Result<TransportResponse, TransportError>>) -> Self {
        Self {
            responses: responses.into(),
            requests: Vec::new(),
        }
    }
}

impl Transport for ScriptedTransport {
    fn send(&mut self, request: &Request) -> Result<TransportResponse, TransportError> {
        self.requests.push(request.clone());
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err(TransportError::Unavailable("script exhausted".into())))
    }
}

struct CancelOnEofReader {
    cancellation: CancellationToken,
    body: Vec<u8>,
    offset: usize,
}

impl Read for CancelOnEofReader {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        if self.offset == self.body.len() {
            self.cancellation.cancel();
            return Ok(0);
        }
        let count = (self.body.len() - self.offset).min(destination.len());
        destination[..count].copy_from_slice(&self.body[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

fn response(status: u16, headers: &[(&str, &str)], body: &[u8]) -> TransportResponse {
    TransportResponse::from_bytes(
        status,
        Headers::from_pairs(
            headers
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
        )
        .unwrap(),
        body.to_vec(),
    )
}

#[test]
fn request_dto_rejects_unsafe_urls_and_header_injection() {
    assert!(Request::new(HttpMethod::Get, "file:///tmp/video").is_err());
    assert!(Request::new(HttpMethod::Get, "https://user@example.com/video").is_err());
    let result = Request::builder("https://example.com/video")
        .unwrap()
        .header("X-Test", "ok\r\nX-Evil: yes");
    assert!(matches!(result, Err(NetworkError::InvalidHeader(_))));
}

#[test]
fn request_and_response_bodies_are_bounded() {
    let request = Request::builder("https://example.com/video")
        .unwrap()
        .max_response_body_bytes(4)
        .build()
        .unwrap();
    let mut client = NetworkClient::new(ScriptedTransport::new(vec![Ok(response(
        200,
        &[("Content-Length", "5")],
        b"12345",
    ))]));
    assert!(matches!(
        client.execute(request),
        Err(NetworkError::ResponseBodyTooLarge { limit: 4 })
    ));
}

#[test]
fn valid_range_response_is_required_for_range_request() {
    let request = Request::builder("https://example.com/video")
        .unwrap()
        .range(ByteRange::new(2, Some(4)).unwrap())
        .build()
        .unwrap();
    assert_eq!(request.headers().get("range"), Some("bytes=2-4"));

    let mut client = NetworkClient::new(ScriptedTransport::new(vec![Ok(response(
        206,
        &[("Content-Length", "3"), ("Content-Range", "bytes 2-4/10")],
        b"abc",
    ))]));
    let result = client.execute(request).unwrap();
    assert_eq!(result.body(), b"abc");

    let request = Request::builder("https://example.com/video")
        .unwrap()
        .range(ByteRange::new(2, Some(4)).unwrap())
        .build()
        .unwrap();
    let mut client =
        NetworkClient::new(ScriptedTransport::new(vec![Ok(response(200, &[], b"abc"))]));
    assert!(matches!(
        client.execute(request),
        Err(NetworkError::RangeMismatch(_))
    ));
}

#[test]
fn range_redirects_and_retries_are_processed_before_range_validation() {
    let redirect_request = Request::builder("https://example.com/video")
        .unwrap()
        .range(ByteRange::new(2, Some(4)).unwrap())
        .redirect_policy(RedirectPolicy::limited(1))
        .build()
        .unwrap();
    let mut client = NetworkClient::new(ScriptedTransport::new(vec![
        Ok(response(302, &[("Location", "/next")], b"")),
        Ok(response(200, &[], b"final")),
    ]));
    let result = client.execute(redirect_request).unwrap();
    assert_eq!(result.body(), b"final");
    let transport = client.into_transport();
    assert!(transport.requests[0].range().is_some());
    assert!(transport.requests[1].range().is_none());

    let retry_request = Request::builder("https://example.com/video")
        .unwrap()
        .range(ByteRange::new(2, Some(4)).unwrap())
        .retry_policy(RetryPolicy::new(1))
        .build()
        .unwrap();
    let mut client = NetworkClient::new(ScriptedTransport::new(vec![
        Ok(response(503, &[], b"busy")),
        Ok(response(206, &[("Content-Range", "bytes 2-4/10")], b"abc")),
    ]));
    assert_eq!(client.execute(retry_request).unwrap().body(), b"abc");
}

#[test]
fn into_body_releases_range_pool_permit_without_reusing_owned_storage() {
    let pool = BufferPool::new(1, 64);
    let request = Request::builder("https://example.com/video")
        .unwrap()
        .range(ByteRange::new(0, Some(2)).unwrap())
        .build()
        .unwrap();
    let mut client = NetworkClient::with_config(
        ScriptedTransport::new(vec![Ok(response(
            206,
            &[("Content-Range", "bytes 0-2/10")],
            b"abc",
        ))]),
        tvbox_network::ClientConfig {
            max_response_body_bytes: 8 * 1024 * 1024,
            buffer_pool: BufferPool::default(),
            range_buffer_pool: pool.clone(),
        },
    );
    let response = client.execute(request).unwrap();
    assert_eq!(pool.active(), 1);
    assert_eq!(response.into_body(), b"abc");
    assert_eq!(pool.active(), 0);
    assert_eq!(pool.available(), 0);
}

#[test]
fn cancellation_after_eof_is_observed_before_returning_response() {
    let cancellation = CancellationToken::new();
    let request = Request::builder("https://example.com/video")
        .unwrap()
        .cancellation_token(cancellation.clone())
        .build()
        .unwrap();
    let transport = ScriptedTransport::new(vec![Ok(TransportResponse::new(
        200,
        Headers::new(),
        Box::new(CancelOnEofReader {
            cancellation,
            body: b"ok".to_vec(),
            offset: 0,
        }),
    ))]);
    let mut client = NetworkClient::new(transport);
    assert!(matches!(
        client.execute(request),
        Err(NetworkError::Cancelled)
    ));
}

#[test]
fn range_session_uses_independent_two_slot_24_mib_pool() {
    let session = RangeSession::new("https://example.com/video").unwrap();
    assert_eq!(session.max_buffer_bytes(), MAX_RANGE_BUFFER_BYTES);
    let pool = session.buffer_pool();
    assert_eq!(pool.max_buffers(), MAX_RANGE_POOL_BUFFERS);
    assert_eq!(pool.buffer_size(), MAX_RANGE_BUFFER_BYTES);
    let request = session
        .request(ByteRange::new(0, Some(2)).unwrap())
        .unwrap();
    assert_eq!(request.max_response_body_bytes(), MAX_RANGE_BUFFER_BYTES);
}

#[test]
fn range_response_holds_one_24_mib_permit_until_drop() {
    let pool = BufferPool::new(MAX_RANGE_POOL_BUFFERS, MAX_RANGE_BUFFER_BYTES);
    let request = Request::builder("https://example.com/video")
        .unwrap()
        .range(ByteRange::new(0, Some(2)).unwrap())
        .build()
        .unwrap();
    let mut client = NetworkClient::with_config(
        ScriptedTransport::new(vec![Ok(response(
            206,
            &[("Content-Range", "bytes 0-2/10"), ("Content-Length", "3")],
            b"abc",
        ))]),
        tvbox_network::ClientConfig {
            max_response_body_bytes: 8 * 1024 * 1024,
            buffer_pool: BufferPool::default(),
            range_buffer_pool: pool.clone(),
        },
    );
    let result = client.execute(request).unwrap();
    assert_eq!(result.body(), b"abc");
    assert_eq!(pool.active(), 1);
    drop(result);
    assert_eq!(pool.active(), 0);
    assert_eq!(pool.available(), 1);
}

#[test]
fn range_pool_admits_only_two_blocks_and_cancellation_releases_waiter() {
    let pool = BufferPool::new(MAX_RANGE_POOL_BUFFERS, 8);
    let first = pool.take();
    let second = pool.take();
    assert_eq!(pool.active(), MAX_RANGE_POOL_BUFFERS);
    let token = CancellationToken::new();
    let waiting_pool = pool.clone();
    let waiting_token = token.clone();
    let waiter = thread::spawn(move || waiting_pool.take_cancellable(&waiting_token));
    thread::sleep(Duration::from_millis(20));
    assert!(!token.is_cancelled());
    token.cancel();
    assert!(matches!(
        waiter.join().unwrap(),
        Err(NetworkError::Cancelled)
    ));
    drop(first);
    drop(second);
    assert_eq!(pool.active(), 0);
}

#[test]
fn retry_and_redirect_policies_are_executed_by_the_core() {
    let retry_request = Request::builder("https://example.com/video")
        .unwrap()
        .retry_policy(RetryPolicy::new(1).with_backoff(Duration::ZERO))
        .build()
        .unwrap();
    let mut client = NetworkClient::new(ScriptedTransport::new(vec![
        Ok(response(503, &[], b"busy")),
        Ok(response(200, &[], b"ok")),
    ]));
    assert_eq!(client.execute(retry_request).unwrap().body(), b"ok");
    let transport = client.into_transport();
    assert_eq!(transport.requests.len(), 2);

    let redirect_request = Request::builder("https://example.com/video")
        .unwrap()
        .redirect_policy(RedirectPolicy::limited(1))
        .build()
        .unwrap();
    let mut client = NetworkClient::new(ScriptedTransport::new(vec![
        Ok(response(302, &[("Location", "/next")], b"")),
        Ok(response(200, &[], b"final")),
    ]));
    let result = client.execute(redirect_request).unwrap();
    assert_eq!(result.url().as_str(), "https://example.com/next");
    assert_eq!(result.body(), b"final");
}

#[test]
fn cancellation_is_checked_before_transport_and_pool_is_reused() {
    let token = CancellationToken::new();
    token.cancel();
    let request = Request::builder("https://example.com/video")
        .unwrap()
        .cancellation_token(token)
        .build()
        .unwrap();
    let pool = BufferPool::new(1, 64);
    let mut client = NetworkClient::with_config(
        ScriptedTransport::new(vec![Ok(response(200, &[], b"never"))]),
        tvbox_network::ClientConfig {
            max_response_body_bytes: 128,
            buffer_pool: pool.clone(),
            range_buffer_pool: BufferPool::new(2, 128),
        },
    );
    assert!(matches!(
        client.execute(request),
        Err(NetworkError::Cancelled)
    ));
    assert_eq!(pool.available(), 0);

    let request = Request::new(HttpMethod::Get, "https://example.com/video").unwrap();
    let mut client = NetworkClient::with_config(
        ScriptedTransport::new(vec![Ok(response(200, &[], b"ok"))]),
        tvbox_network::ClientConfig {
            max_response_body_bytes: 128,
            buffer_pool: pool.clone(),
            range_buffer_pool: BufferPool::new(2, 128),
        },
    );
    assert_eq!(client.execute(request).unwrap().body(), b"ok");
    assert_eq!(pool.available(), 1);
}

struct SlowTransport {
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
    delay: Duration,
}

impl Transport for SlowTransport {
    fn send(&mut self, request: &Request) -> Result<TransportResponse, TransportError> {
        let active = self.active.fetch_add(1, Ordering::AcqRel) + 1;
        self.max_active.fetch_max(active, Ordering::AcqRel);
        thread::sleep(self.delay);
        self.active.fetch_sub(1, Ordering::AcqRel);
        if let Some(range) = request.range() {
            let end = range.end().expect("test range is bounded");
            let length = (end - range.start() + 1) as usize;
            let body = vec![b'x'; length];
            let content_range = format!("bytes {}-{}/100", range.start(), end);
            return Ok(TransportResponse::from_bytes(
                206,
                Headers::from_pairs([("Content-Range", content_range)]).unwrap(),
                body,
            ));
        }
        Ok(response(200, &[], b"ok"))
    }
}

fn parallel_factory(
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
    delay: Duration,
) -> impl Fn() -> SlowTransport + Send + Sync + 'static {
    move || SlowTransport {
        active: Arc::clone(&active),
        max_active: Arc::clone(&max_active),
        delay,
    }
}

#[test]
fn bounded_executor_runs_cross_origin_requests_in_parallel() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let executor = ParallelNetworkClient::with_defaults(
        parallel_factory(
            Arc::clone(&active),
            Arc::clone(&max_active),
            Duration::from_millis(50),
        ),
        2,
        2,
    )
    .unwrap();
    let first = executor
        .submit(Request::new(HttpMethod::Get, "https://one.example/video").unwrap())
        .unwrap();
    let second = executor
        .submit(Request::new(HttpMethod::Get, "https://two.example/video").unwrap())
        .unwrap();
    assert_eq!(first.wait().unwrap().body(), b"ok");
    assert_eq!(second.wait().unwrap().body(), b"ok");
    assert_eq!(max_active.load(Ordering::Acquire), 2);
}

#[test]
fn parallel_drop_cancels_jobs_blocked_on_range_pool() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let range_pool = BufferPool::new(1, 64);
    let executor = ParallelNetworkClient::new(
        parallel_factory(Arc::clone(&active), Arc::clone(&max_active), Duration::ZERO),
        2,
        2,
        tvbox_network::ClientConfig {
            max_response_body_bytes: 8 * 1024 * 1024,
            buffer_pool: BufferPool::default(),
            range_buffer_pool: range_pool.clone(),
        },
        ParallelPolicy::default(),
    )
    .unwrap();
    let first = executor
        .submit(
            Request::builder("https://pool.example/video")
                .unwrap()
                .range(ByteRange::new(0, Some(9)).unwrap())
                .build()
                .unwrap(),
        )
        .unwrap();
    let first_response = first.wait().unwrap();
    assert_eq!(range_pool.active(), 1);

    let second = executor
        .submit(
            Request::builder("https://pool.example/video")
                .unwrap()
                .range(ByteRange::new(10, Some(19)).unwrap())
                .build()
                .unwrap(),
        )
        .unwrap();
    let (done_sender, done_receiver) = std::sync::mpsc::channel();
    let dropper = thread::spawn(move || {
        drop(executor);
        done_sender.send(()).unwrap();
    });
    let finished_while_response_is_held =
        done_receiver.recv_timeout(Duration::from_secs(1)).is_ok();
    drop(first_response);
    drop(second);
    dropper.join().unwrap();
    assert!(finished_while_response_is_held);
    assert_eq!(range_pool.active(), 0);
}

#[test]
fn bounded_executor_serializes_identical_ranges_and_bounds_queue() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let executor = ParallelNetworkClient::new(
        parallel_factory(
            Arc::clone(&active),
            Arc::clone(&max_active),
            Duration::from_millis(30),
        ),
        2,
        2,
        tvbox_network::ClientConfig::default(),
        ParallelPolicy {
            max_in_flight_per_origin: 0,
            same_range: SameRangePolicy::Serialize,
        },
    )
    .unwrap();
    let request = || {
        Request::builder("https://same.example/video")
            .unwrap()
            .range(ByteRange::new(0, Some(9)).unwrap())
            .build()
            .unwrap()
    };
    let first = executor.submit(request()).unwrap();
    let second = executor.submit(request()).unwrap();
    assert_eq!(first.wait().unwrap().body(), &[b'x'; 10]);
    assert_eq!(second.wait().unwrap().body(), &[b'x'; 10]);
    assert_eq!(max_active.load(Ordering::Acquire), 1);

    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let executor = ParallelNetworkClient::with_defaults(
        parallel_factory(
            Arc::clone(&active),
            Arc::clone(&max_active),
            Duration::from_millis(80),
        ),
        1,
        1,
    )
    .unwrap();
    let first = executor
        .submit(Request::new(HttpMethod::Get, "https://queue.example/one").unwrap())
        .unwrap();
    for _ in 0..100 {
        if active.load(Ordering::Acquire) == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(active.load(Ordering::Acquire), 1);
    let queued = executor
        .submit(Request::new(HttpMethod::Get, "https://queue.example/two").unwrap())
        .unwrap();
    assert!(matches!(
        executor.submit(Request::new(HttpMethod::Get, "https://queue.example/three").unwrap()),
        Err(tvbox_network::ParallelError::QueueFull)
    ));
    queued.cancel();
    assert!(matches!(queued.wait(), Err(NetworkError::Cancelled)));
    assert_eq!(first.wait().unwrap().body(), b"ok");
}

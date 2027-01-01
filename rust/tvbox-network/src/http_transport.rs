//! Standard-library HTTP/1.1 synchronous [`Transport`] implementation.
//!
//! Connects directly into [`crate::NetworkClient`] and [`crate::ParallelNetworkClient`]
//! for real multi-threaded HTTP fetching and byte-range playback without extra
//! runtime dependencies. Supports `Content-Length`, `Transfer-Encoding: chunked`,
//! `Range`, and connection/IO timeouts.

use crate::{Header, Headers, HttpMethod, Request, Transport, TransportError, TransportResponse};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

const MAX_HEADER_BLOCK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct HttpTransportConfig {
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
}

impl Default for HttpTransportConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(15),
            write_timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct StdHttpTransport {
    config: HttpTransportConfig,
}

impl StdHttpTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_config(config: HttpTransportConfig) -> Self {
        Self { config }
    }
}

struct ParsedHttpUrl<'a> {
    host: &'a str,
    port: u16,
    path_and_query: &'a str,
    host_header: String,
}

fn parse_http_url(url: &str) -> Result<ParsedHttpUrl<'_>, TransportError> {
    let rest = if let Some(r) = url.strip_prefix("http://") {
        r
    } else if url.starts_with("https://") {
        return Err(TransportError::Unavailable(
            "StdHttpTransport supports plain http://; attach a TLS transport for https://".into(),
        ));
    } else {
        return Err(TransportError::Other("unsupported URL scheme".into()));
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };

    // Strip fragment if any.
    let path_and_query = path_and_query
        .split_once('#')
        .map(|(p, _)| p)
        .unwrap_or(path_and_query);
    let path_and_query = if path_and_query.is_empty() {
        "/"
    } else {
        path_and_query
    };

    let (host, port, explicit_port) = if authority.starts_with('[') {
        let end = authority
            .find(']')
            .ok_or_else(|| TransportError::Other("invalid IPv6 host".into()))?;
        let host = &authority[1..end];
        let after = &authority[end + 1..];
        if let Some(port_str) = after.strip_prefix(':') {
            let port = port_str
                .parse::<u16>()
                .map_err(|_| TransportError::Other("invalid port".into()))?;
            (host, port, true)
        } else {
            (host, 80, false)
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| TransportError::Other("invalid port".into()))?;
        (h, port, true)
    } else {
        (authority, 80, false)
    };

    let host_header = if explicit_port && port != 80 {
        if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        }
    } else if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };

    Ok(ParsedHttpUrl {
        host,
        port,
        path_and_query,
        host_header,
    })
}

impl Transport for StdHttpTransport {
    fn send(&mut self, request: &Request) -> Result<TransportResponse, TransportError> {
        if request.cancellation_token().is_cancelled() {
            return Err(TransportError::Cancelled);
        }
        let parsed = parse_http_url(request.url().as_str())?;
        let addrs: Vec<_> = (parsed.host, parsed.port)
            .to_socket_addrs()
            .map_err(|e| TransportError::Io(e.to_string()))?
            .collect();
        let addr = addrs
            .into_iter()
            .next()
            .ok_or_else(|| TransportError::Io("DNS resolution returned no addresses".into()))?;

        let mut stream = TcpStream::connect_timeout(&addr, self.config.connect_timeout)
            .map_err(|e| TransportError::Io(e.to_string()))?;
        stream
            .set_read_timeout(Some(self.config.read_timeout))
            .map_err(|e| TransportError::Io(e.to_string()))?;
        stream
            .set_write_timeout(Some(self.config.write_timeout))
            .map_err(|e| TransportError::Io(e.to_string()))?;

        let mut wire = Vec::with_capacity(512 + request.body().len());
        write!(
            wire,
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            request.method().as_str(),
            parsed.path_and_query,
            parsed.host_header
        )
        .map_err(|e| TransportError::Io(e.to_string()))?;

        let mut has_content_length = false;
        let mut has_user_agent = false;
        for header in request.headers() {
            if header.name() == "host" || header.name() == "connection" {
                continue;
            }
            if header.name() == "content-length" {
                has_content_length = true;
            }
            if header.name() == "user-agent" {
                has_user_agent = true;
            }
            write!(wire, "{}: {}\r\n", header.name(), header.value())
                .map_err(|e| TransportError::Io(e.to_string()))?;
        }
        if !has_user_agent {
            wire.extend_from_slice(b"User-Agent: TVBox-Rust/0.3.24\r\n");
        }
        if !request.body().is_empty() && !has_content_length {
            write!(wire, "Content-Length: {}\r\n", request.body().len())
                .map_err(|e| TransportError::Io(e.to_string()))?;
        }
        wire.extend_from_slice(b"\r\n");
        wire.extend_from_slice(request.body());

        stream
            .write_all(&wire)
            .and_then(|_| stream.flush())
            .map_err(|e| TransportError::Io(e.to_string()))?;

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        let bytes_read = reader
            .read_line(&mut status_line)
            .map_err(|e| TransportError::Io(e.to_string()))?;
        if bytes_read == 0 {
            return Err(TransportError::Other("empty HTTP response".into()));
        }
        let status = parse_status_line(&status_line)?;

        let mut headers = Headers::new();
        let mut total_header_bytes = bytes_read;
        let mut is_chunked = false;
        let mut content_length: Option<u64> = None;

        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| TransportError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            total_header_bytes = total_header_bytes.saturating_add(n);
            if total_header_bytes > MAX_HEADER_BLOCK_BYTES {
                return Err(TransportError::Other(
                    "response header block too large".into(),
                ));
            }
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                break;
            }
            let Some((name, value)) = trimmed.split_once(':') else {
                return Err(TransportError::Other("malformed response header".into()));
            };
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if name.eq_ignore_ascii_case("content-length") {
                if let Ok(len) = value.parse::<u64>() {
                    content_length = Some(len);
                }
            }
            if let Ok(header) = Header::new(name, value) {
                let _ = headers.push(header);
            }
        }

        let body: Box<dyn Read> =
            if request.method() == &HttpMethod::Head || matches!(status, 100..=199 | 204 | 304) {
                Box::new(io::empty())
            } else if is_chunked {
                Box::new(ChunkedReader::new(reader))
            } else if let Some(len) = content_length {
                Box::new(reader.take(len))
            } else {
                Box::new(reader)
            };

        Ok(TransportResponse::new(status, headers, body))
    }
}

fn parse_status_line(line: &str) -> Result<u16, TransportError> {
    let mut parts = line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| TransportError::Other("missing HTTP version".into()))?;
    if !version.starts_with("HTTP/1.") {
        return Err(TransportError::Other(format!(
            "unsupported HTTP version: {version}"
        )));
    }
    let code = parts
        .next()
        .ok_or_else(|| TransportError::Other("missing HTTP status code".into()))?;
    code.parse::<u16>()
        .map_err(|_| TransportError::Other("invalid HTTP status code".into()))
}

struct ChunkedReader<R> {
    reader: BufReader<R>,
    remaining: usize,
    finished: bool,
}

impl<R: Read> ChunkedReader<R> {
    fn new(reader: BufReader<R>) -> Self {
        Self {
            reader,
            remaining: 0,
            finished: false,
        }
    }

    fn next_chunk_size(&mut self) -> io::Result<usize> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF reading chunk size",
            ));
        }
        let size_str = line.trim().split(';').next().unwrap_or("").trim();
        usize::from_str_radix(size_str, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))
    }
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        while self.remaining == 0 {
            let size = self.next_chunk_size()?;
            if size == 0 {
                // Consume trailing CRLF/trailers.
                let mut trailer = String::new();
                loop {
                    trailer.clear();
                    if self.reader.read_line(&mut trailer)? == 0 {
                        break;
                    }
                    if trailer.trim_end_matches(&['\r', '\n'][..]).is_empty() {
                        break;
                    }
                }
                self.finished = true;
                return Ok(0);
            }
            self.remaining = size;
        }

        let to_read = buf.len().min(self.remaining);
        let n = self.reader.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF inside chunk body",
            ));
        }
        self.remaining -= n;
        if self.remaining == 0 {
            let mut crlf = [0u8; 2];
            self.reader.read_exact(&mut crlf)?;
            if crlf != *b"\r\n" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "missing CRLF after chunk",
                ));
            }
        }
        Ok(n)
    }
}

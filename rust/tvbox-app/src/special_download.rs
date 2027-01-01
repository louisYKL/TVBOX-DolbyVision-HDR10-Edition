//! Bounded Rust parsers for legacy download URLs.
//!
//! The old application delegated these URLs to a proprietary Thunder SDK.
//! This module implements the bounded URL, metadata, tracker and peer paths
//! in Rust without loading Java or a vendor JNI library.

use base64::{engine::general_purpose::STANDARD, Engine as _};
use flate2::read::ZlibDecoder;
use md4::{Digest as Md4Digest, Md4};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use tvbox_network::{CancellationToken, NetworkClient, RedirectPolicy, Request, ReqwestTransport};
use url::Url;

pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_NAME_BYTES: usize = 4096;
pub const MAX_PIECES: usize = 1_000_000;
const PEER_ID_PREFIX: &[u8; 9] = b"-TV03020-";

fn is_media_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".rmvb", ".avi", ".mkv", ".flv", ".mp4", ".rm", ".vob", ".wmv", ".mov", ".3gp", ".asf",
        ".mpg", ".mpeg", ".mpe", ".webm", ".ts", ".m4v", ".m2ts",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BValue {
    Integer(i64),
    Bytes(Vec<u8>),
    List(Vec<BValue>),
    Dict(BTreeMap<Vec<u8>, BValue>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentMeta {
    pub announce: Vec<String>,
    pub name: String,
    pub piece_length: u64,
    pub pieces: Vec<[u8; 20]>,
    pub total_length: u64,
    pub info_hash: [u8; 20],
    pub single_file: bool,
    pub files: Vec<TorrentFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentFile {
    pub path: String,
    pub length: u64,
    pub offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MagnetMeta {
    pub info_hash: [u8; 20],
    pub display_name: Option<String>,
    pub trackers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ed2kMeta {
    pub name: String,
    pub size: u64,
    pub hash: [u8; 16],
    pub sources: Vec<SocketAddr>,
    pub source_names: Vec<String>,
    /// eD2k server endpoints carried by `s=` fields. These are queried for
    /// additional peers when the link does not contain direct sources.
    pub server_names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecialResolution {
    pub local_path: PathBuf,
    pub label: String,
}

/// Decode the compact IPv4 peer list returned by an HTTP tracker. The caller
/// still owns piece scheduling and peer protocol state, so malformed entries
/// are ignored and the bounded result can be used to drive a future downloader.
pub fn parse_compact_tracker_peers(body: &[u8]) -> Result<Vec<SocketAddr>, DownloadParseError> {
    let (value, end, _) = parse_root(body)?;
    if end != body.len() {
        return Err(DownloadParseError::TrailingBytes);
    }
    let dict = as_dict(&value)?;
    // BEP 23 compact peers are preferred, but older HTTP trackers may return
    // the original list of dictionaries. Accept both forms so a valid tracker
    // response does not get rejected solely because it omitted `compact=1`.
    let peers4 = dict.get(b"peers".as_slice());
    let peers6 = dict.get(b"peers6".as_slice());
    if peers4.is_none() && peers6.is_none() {
        if let Some(BValue::Bytes(reason)) = dict.get(b"failure reason".as_slice()) {
            return Err(DownloadParseError::Invalid(if reason.is_empty() {
                "tracker returned an error"
            } else {
                "tracker returned a failure reason"
            }));
        }
        return Err(DownloadParseError::Invalid("tracker has no peers"));
    }
    let mut output = Vec::with_capacity(4096);
    if let Some(BValue::List(entries)) = peers4 {
        for entry in entries.iter().take(4096) {
            let entry = as_dict(entry)?;
            let host = bytes_string(
                entry
                    .get(b"ip".as_slice())
                    .ok_or(DownloadParseError::Invalid("tracker peer has no address"))?,
            )?;
            let port = integer(
                entry
                    .get(b"port".as_slice())
                    .ok_or(DownloadParseError::Invalid("tracker peer has no port"))?,
            )?;
            if !(1..=u16::MAX as i64).contains(&port) || host.is_empty() || host.len() > 255 {
                continue;
            }
            let address = host
                .parse::<IpAddr>()
                .ok()
                .map(|ip| SocketAddr::new(ip, port as u16))
                .or_else(|| (host.as_str(), port as u16).to_socket_addrs().ok()?.next());
            if let Some(address) = address {
                if !output.contains(&address) {
                    output.push(address);
                }
            }
        }
    } else if let Some(value) = peers4 {
        let peers4 = bytes(value)?;
        if peers4.len() % 6 != 0 {
            return Err(DownloadParseError::Invalid("invalid compact peer list"));
        }
        for chunk in peers4.chunks_exact(6) {
            let ip = Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]);
            let port = u16::from_be_bytes([chunk[4], chunk[5]]);
            if port != 0 {
                output.push(SocketAddr::new(IpAddr::V4(ip), port));
            }
        }
    }
    if let Some(value) = peers6 {
        let peers6 = bytes(value)?;
        if peers6.len() % 18 != 0 {
            return Err(DownloadParseError::Invalid("invalid compact peer list"));
        }
        for chunk in peers6.chunks_exact(18) {
            let ip = Ipv6Addr::from(
                <[u8; 16]>::try_from(&chunk[..16])
                    .map_err(|_| DownloadParseError::Invalid("invalid IPv6 peer"))?,
            );
            let port = u16::from_be_bytes([chunk[16], chunk[17]]);
            if port != 0 {
                output.push(SocketAddr::new(IpAddr::V6(ip), port));
            }
        }
    }
    if output.len() > 4096 {
        output.truncate(4096);
    }
    output.sort_unstable();
    output.dedup();
    if output.is_empty() {
        return Err(DownloadParseError::Invalid(
            "tracker returned no usable peers",
        ));
    }
    Ok(output)
}

/// Query one HTTP tracker for compact peers. This is a bounded metadata step
/// used by the Rust piece scheduler. UDP trackers use the sibling query path.
pub fn query_http_tracker(
    tracker: &str,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<Vec<SocketAddr>, DownloadParseError> {
    let tracker =
        Url::parse(tracker).map_err(|_| DownloadParseError::Invalid("invalid tracker URL"))?;
    if tracker.scheme() != "http" && tracker.scheme() != "https" {
        return Err(DownloadParseError::Invalid("tracker is not HTTP"));
    }
    let mut target = tracker;
    let query = [
        ("info_hash", info_hash.to_vec()),
        ("peer_id", peer_id.to_vec()),
        ("port", b"6881".to_vec()),
        ("uploaded", b"0".to_vec()),
        ("downloaded", b"0".to_vec()),
        ("left", b"0".to_vec()),
        ("compact", b"1".to_vec()),
        ("numwant", b"50".to_vec()),
    ];
    let encoded = query
        .iter()
        .map(|(key, value)| {
            let value = url::form_urlencoded::byte_serialize(value).collect::<String>();
            format!("{key}={value}")
        })
        .collect::<Vec<_>>()
        .join("&");
    target.set_query(Some(&encoded));
    let request = Request::builder(target.as_str())
        .map_err(|_| DownloadParseError::Invalid("invalid tracker request"))?
        .max_response_body_bytes(256 * 1024)
        .redirect_policy(RedirectPolicy::limited(2))
        .cancellation_token(token)
        .build()
        .map_err(|_| DownloadParseError::Invalid("invalid tracker request"))?;
    let mut client = NetworkClient::new(http.clone());
    let response = client
        .execute(request)
        .map_err(|_| DownloadParseError::Invalid("tracker request failed"))?;
    if !(200..=299).contains(&response.status()) {
        return Err(DownloadParseError::Invalid("tracker returned an error"));
    }
    parse_compact_tracker_peers(response.body())
}

fn query_udp_tracker(
    tracker: &str,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    token: CancellationToken,
) -> Result<Vec<SocketAddr>, DownloadParseError> {
    let url =
        Url::parse(tracker).map_err(|_| DownloadParseError::Invalid("invalid UDP tracker URL"))?;
    if url.scheme() != "udp" {
        return Err(DownloadParseError::Invalid("tracker is not UDP"));
    }
    let host = url
        .host_str()
        .ok_or(DownloadParseError::Invalid("UDP tracker has no host"))?;
    let port = url.port().unwrap_or(80);
    let mut addresses = (host, port)
        .to_socket_addrs()
        .map_err(|_| DownloadParseError::Invalid("UDP tracker DNS failed"))?;
    let address = addresses
        .next()
        .ok_or(DownloadParseError::Invalid("UDP tracker has no address"))?;
    let bind = if address.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let socket = UdpSocket::bind(bind)
        .map_err(|_| DownloadParseError::Invalid("UDP tracker bind failed"))?;
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(8)))
        .ok();
    socket
        .set_write_timeout(Some(std::time::Duration::from_secs(8)))
        .ok();
    let transaction = (std::process::id() as u32)
        ^ (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.subsec_nanos())
            .unwrap_or(0));
    let mut connect = Vec::with_capacity(16);
    connect.extend_from_slice(&0x41727101980u64.to_be_bytes());
    connect.extend_from_slice(&0u32.to_be_bytes());
    connect.extend_from_slice(&transaction.to_be_bytes());
    socket
        .send_to(&connect, address)
        .map_err(|_| DownloadParseError::Invalid("UDP tracker connect failed"))?;
    let mut response = [0u8; 2048];
    let (received, _) = socket
        .recv_from(&mut response)
        .map_err(|_| DownloadParseError::Invalid("UDP tracker connect timeout"))?;
    if received < 16
        || u32::from_be_bytes(
            response[..4]
                .try_into()
                .map_err(|_| DownloadParseError::Invalid("invalid UDP tracker response"))?,
        ) != 0
        || u32::from_be_bytes(
            response[4..8]
                .try_into()
                .map_err(|_| DownloadParseError::Invalid("invalid UDP tracker response"))?,
        ) != transaction
    {
        return Err(DownloadParseError::Invalid(
            "invalid UDP tracker connect response",
        ));
    }
    let connection_id = &response[8..16];
    token
        .check()
        .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
    let mut announce = Vec::with_capacity(98);
    announce.extend_from_slice(connection_id);
    announce.extend_from_slice(&1u32.to_be_bytes());
    announce.extend_from_slice(&transaction.to_be_bytes());
    announce.extend_from_slice(&info_hash);
    announce.extend_from_slice(&peer_id);
    announce.extend_from_slice(&0u64.to_be_bytes());
    announce.extend_from_slice(&0xffff_ffff_ffff_ffffu64.to_be_bytes());
    announce.extend_from_slice(&0u64.to_be_bytes());
    announce.extend_from_slice(&0u32.to_be_bytes());
    announce.extend_from_slice(&transaction.to_be_bytes());
    announce.extend_from_slice(&50i32.to_be_bytes());
    announce.extend_from_slice(&6881u16.to_be_bytes());
    socket
        .send_to(&announce, address)
        .map_err(|_| DownloadParseError::Invalid("UDP tracker announce failed"))?;
    let (received, _) = socket
        .recv_from(&mut response)
        .map_err(|_| DownloadParseError::Invalid("UDP tracker announce timeout"))?;
    if received < 20
        || u32::from_be_bytes(
            response[..4]
                .try_into()
                .map_err(|_| DownloadParseError::Invalid("invalid UDP tracker response"))?,
        ) != 1
        || u32::from_be_bytes(
            response[4..8]
                .try_into()
                .map_err(|_| DownloadParseError::Invalid("invalid UDP tracker response"))?,
        ) != transaction
    {
        return Err(DownloadParseError::Invalid(
            "invalid UDP tracker announce response",
        ));
    }
    let peers = &response[20..received];
    if peers.len() % if address.is_ipv6() { 18 } else { 6 } != 0 {
        return Err(DownloadParseError::Invalid("invalid UDP tracker peers"));
    }
    let mut output = Vec::new();
    if address.is_ipv6() {
        for chunk in peers.chunks_exact(18) {
            let ip = Ipv6Addr::from(
                <[u8; 16]>::try_from(&chunk[..16])
                    .map_err(|_| DownloadParseError::Invalid("invalid IPv6 peer"))?,
            );
            let port = u16::from_be_bytes(
                <[u8; 2]>::try_from(&chunk[16..])
                    .map_err(|_| DownloadParseError::Invalid("invalid peer port"))?,
            );
            if port != 0 {
                output.push(SocketAddr::new(IpAddr::V6(ip), port));
            }
        }
    } else {
        for chunk in peers.chunks_exact(6) {
            let ip = Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]);
            let port = u16::from_be_bytes([chunk[4], chunk[5]]);
            if port != 0 {
                output.push(SocketAddr::new(IpAddr::V4(ip), port));
            }
        }
    }
    Ok(output)
}

fn query_tracker(
    tracker: &str,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<Vec<SocketAddr>, DownloadParseError> {
    match Url::parse(tracker)
        .map_err(|_| DownloadParseError::Invalid("invalid tracker URL"))?
        .scheme()
    {
        "http" | "https" => query_http_tracker(tracker, info_hash, peer_id, http, token),
        "udp" => query_udp_tracker(tracker, info_hash, peer_id, token),
        _ => Err(DownloadParseError::Invalid("unsupported tracker scheme")),
    }
}

fn ftp_response(reader: &mut BufReader<TcpStream>) -> Result<String, DownloadParseError> {
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|_| DownloadParseError::Invalid("FTP response failed"))?;
    if line.len() < 3 {
        return Err(DownloadParseError::Invalid("invalid FTP response"));
    }
    let code = line[..3].to_owned();
    if line.as_bytes().get(3) == Some(&b'-') {
        loop {
            line.clear();
            let read = reader
                .read_line(&mut line)
                .map_err(|_| DownloadParseError::Invalid("FTP multiline response failed"))?;
            if read == 0 {
                return Err(DownloadParseError::Invalid(
                    "FTP multiline response truncated",
                ));
            }
            if line.starts_with(&code) && line.as_bytes().get(3) == Some(&b' ') {
                break;
            }
        }
    }
    if !code.starts_with('1') && !code.starts_with('2') && !code.starts_with('3') {
        return Err(DownloadParseError::Invalid("FTP command rejected"));
    }
    Ok(line)
}

fn ftp_pasv_address(response: &str) -> Option<SocketAddr> {
    let body = response.split_once('(')?.1.split_once(')')?.0;
    let values = body
        .split(',')
        .filter_map(|value| value.trim().parse::<u16>().ok())
        .collect::<Vec<_>>();
    if values.len() != 6 || values[..4].iter().any(|value| *value > 255) {
        return None;
    }
    Some(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(
            values[0] as u8,
            values[1] as u8,
            values[2] as u8,
            values[3] as u8,
        )),
        values[4].checked_mul(256)?.checked_add(values[5])?,
    ))
}

fn ftp_epsv_port(response: &str) -> Option<u16> {
    let body = response.split_once('(')?.1.split_once(')')?.0;
    let delimiter = body.chars().next()?;
    let port = body.split(delimiter).nth(3)?;
    port.parse().ok()
}

fn ftp_download(url: &Url, token: CancellationToken) -> Result<Vec<u8>, DownloadParseError> {
    let host = url
        .host_str()
        .ok_or(DownloadParseError::Invalid("FTP URL has no host"))?;
    let port = url.port().unwrap_or(21);
    let address = (host, port)
        .to_socket_addrs()
        .map_err(|_| DownloadParseError::Invalid("FTP DNS failed"))?
        .next()
        .ok_or(DownloadParseError::Invalid("FTP host has no address"))?;
    let mut stream = TcpStream::connect_timeout(&address, std::time::Duration::from_secs(8))
        .map_err(|_| DownloadParseError::Invalid("FTP connection failed"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(8)))
        .ok();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(8)))
        .ok();
    let control = stream
        .try_clone()
        .map_err(|_| DownloadParseError::Invalid("FTP control setup failed"))?;
    let mut reader = BufReader::new(control);
    let _ = ftp_response(&mut reader)?;
    let user = if url.username().is_empty() {
        "anonymous"
    } else {
        url.username()
    };
    let password = url.password().unwrap_or("tvbox@example.invalid");
    if [user, password].iter().any(|value| {
        value
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b'\r' || byte == b'\n')
    }) {
        return Err(DownloadParseError::Invalid(
            "FTP credentials contain controls",
        ));
    }
    stream
        .write_all(format!("USER {user}\r\n").as_bytes())
        .map_err(|_| DownloadParseError::Invalid("FTP USER failed"))?;
    let response = ftp_response(&mut reader)?;
    if response.starts_with("331") {
        stream
            .write_all(format!("PASS {password}\r\n").as_bytes())
            .map_err(|_| DownloadParseError::Invalid("FTP PASS failed"))?;
        let _ = ftp_response(&mut reader)?;
    }
    stream
        .write_all(b"TYPE I\r\n")
        .map_err(|_| DownloadParseError::Invalid("FTP TYPE failed"))?;
    let _ = ftp_response(&mut reader)?;
    let data_address = {
        stream
            .write_all(b"PASV\r\n")
            .map_err(|_| DownloadParseError::Invalid("FTP PASV failed"))?;
        match ftp_response(&mut reader)
            .ok()
            .and_then(|response| ftp_pasv_address(&response))
        {
            Some(address) => address,
            None => {
                // IPv6 servers commonly reject PASV and require EPSV. Keep
                // the control connection's address so the data socket stays
                // on the same host while accepting the server supplied port.
                stream
                    .write_all(b"EPSV\r\n")
                    .map_err(|_| DownloadParseError::Invalid("FTP EPSV failed"))?;
                let response = ftp_response(&mut reader)?;
                let port = ftp_epsv_port(&response)
                    .ok_or(DownloadParseError::Invalid("FTP EPSV response invalid"))?;
                SocketAddr::new(address.ip(), port)
            }
        }
    };
    let mut data = TcpStream::connect_timeout(&data_address, std::time::Duration::from_secs(8))
        .map_err(|_| DownloadParseError::Invalid("FTP data connection failed"))?;
    data.set_read_timeout(Some(std::time::Duration::from_secs(8)))
        .ok();
    let path = percent_decode(url.path())?;
    if path
        .bytes()
        .any(|byte| byte == b'\r' || byte == b'\n' || byte == 0)
    {
        return Err(DownloadParseError::Invalid("FTP path contains controls"));
    }
    stream
        .write_all(format!("RETR {path}\r\n").as_bytes())
        .map_err(|_| DownloadParseError::Invalid("FTP RETR failed"))?;
    let response = ftp_response(&mut reader)?;
    if !response.starts_with('1') {
        return Err(DownloadParseError::Invalid("FTP RETR rejected"));
    }
    let mut body = Vec::new();
    let mut buffer = [0u8; 32 * 1024];
    loop {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let count = data
            .read(&mut buffer)
            .map_err(|_| DownloadParseError::Invalid("FTP data read failed"))?;
        if count == 0 {
            break;
        }
        if body.len().saturating_add(count) > MAX_INPUT_BYTES {
            return Err(DownloadParseError::Oversized);
        }
        body.extend_from_slice(&buffer[..count]);
    }
    let _ = ftp_response(&mut reader);
    Ok(body)
}

/// Resolve a special URL through bounded Rust download paths. Thunder URLs are
/// decoded, torrent and magnet metadata are verified, and ordinary HTTP/FTP
/// targets are fetched with the shared transport. eD2k uses direct peers,
/// classic server source queries, source exchange, and packed-frame decoding.
pub fn resolve_special(
    value: &str,
    cache_dir: &Path,
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<SpecialResolution, DownloadParseError> {
    if value.len() > MAX_INPUT_BYTES {
        return Err(DownloadParseError::Oversized);
    }
    let target = if value.to_ascii_lowercase().starts_with("thunder://")
        || value.to_ascii_lowercase().starts_with("thunderx://")
    {
        decode_thunder_url(value)?
    } else {
        value.to_owned()
    };
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        let meta = parse_magnet(&target)?;
        // Some magnet producers include an `xs` direct torrent source. It is
        // safe to use that source because it is ordinary bounded metainfo and
        // still goes through the same hash checked peer downloader.
        if let Ok(magnet_url) = Url::parse(&target) {
            for (key, value) in magnet_url.query_pairs() {
                if key != "xs" {
                    continue;
                }
                let source = value.into_owned();
                let Ok(source_url) = Url::parse(&source) else {
                    continue;
                };
                if !matches!(source_url.scheme(), "http" | "https") {
                    continue;
                }
                let request = Request::builder(source_url.as_str())
                    .map_err(|_| DownloadParseError::Invalid("invalid magnet source"))?
                    .max_response_body_bytes(MAX_INPUT_BYTES)
                    .redirect_policy(RedirectPolicy::limited(4))
                    .cancellation_token(token.clone())
                    .build()
                    .map_err(|_| DownloadParseError::Invalid("invalid magnet source"))?;
                let mut client = NetworkClient::new(http.clone());
                let response = client
                    .execute(request)
                    .map_err(|_| DownloadParseError::Invalid("magnet source request failed"))?;
                if !(200..=299).contains(&response.status()) {
                    continue;
                }
                let torrent = parse_torrent(response.body())?;
                if torrent.info_hash != meta.info_hash {
                    return Err(DownloadParseError::Invalid("magnet source hash mismatch"));
                }
                return download_torrent(torrent, cache_dir, http, token);
            }
        }
        if !meta.trackers.is_empty() {
            return download_magnet(meta, cache_dir, http, token);
        }
        return Err(DownloadParseError::Invalid(
            "magnet has no usable HTTP/UDP tracker",
        ));
    }
    if lower.starts_with("ed2k:") {
        let meta = parse_ed2k(&target)?;
        return download_ed2k(meta, cache_dir, token);
    }
    if lower.ends_with(".torrent") || lower.contains(".torrent?") {
        let request = Request::builder(&target)
            .map_err(|_| DownloadParseError::Invalid("invalid torrent URL"))?
            .max_response_body_bytes(MAX_INPUT_BYTES)
            .redirect_policy(RedirectPolicy::limited(4))
            .cancellation_token(token.clone())
            .build()
            .map_err(|_| DownloadParseError::Invalid("invalid torrent request"))?;
        let mut client = NetworkClient::new(http.clone());
        let response = client
            .execute(request)
            .map_err(|_| DownloadParseError::Invalid("torrent request failed"))?;
        if !(200..=299).contains(&response.status()) {
            return Err(DownloadParseError::Invalid(
                "torrent request returned an error",
            ));
        }
        let torrent_bytes = response.into_body();
        let meta = parse_torrent(&torrent_bytes)?;
        return download_torrent(meta, cache_dir, http, token);
    }
    let parsed = Url::parse(&target)
        .map_err(|_| DownloadParseError::Invalid("special target is not a URL"))?;
    if !matches!(parsed.scheme(), "http" | "https" | "ftp") {
        return Err(DownloadParseError::Invalid(
            "unsupported special target scheme",
        ));
    }
    let name = parsed
        .path_segments()
        .and_then(|segments| segments.last())
        .filter(|name| !name.is_empty() && name.len() <= MAX_NAME_BYTES)
        .unwrap_or("download.bin");
    let safe_name = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || ".-_".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    std::fs::create_dir_all(cache_dir)
        .map_err(|_| DownloadParseError::Invalid("cache unavailable"))?;
    let path = cache_dir.join(safe_name);
    if path.exists() {
        return Ok(SpecialResolution {
            local_path: path,
            label: target,
        });
    }
    token
        .check()
        .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
    if parsed.scheme() == "ftp" {
        let body = ftp_download(&parsed, token)?;
        if body.is_empty() {
            return Err(DownloadParseError::Invalid("FTP body is empty"));
        }
        let temporary = path.with_extension("part");
        std::fs::write(&temporary, body)
            .map_err(|_| DownloadParseError::Invalid("cache write failed"))?;
        std::fs::rename(&temporary, &path)
            .map_err(|_| DownloadParseError::Invalid("cache commit failed"))?;
        return Ok(SpecialResolution {
            local_path: path,
            label: target,
        });
    }
    let request = Request::builder(&target)
        .map_err(|_| DownloadParseError::Invalid("invalid download URL"))?
        .max_response_body_bytes(MAX_INPUT_BYTES)
        .redirect_policy(RedirectPolicy::limited(4))
        .cancellation_token(token)
        .build()
        .map_err(|_| DownloadParseError::Invalid("invalid download request"))?;
    let mut client = NetworkClient::new(http.clone());
    let response = client
        .execute(request)
        .map_err(|_| DownloadParseError::Invalid("download request failed"))?;
    if !(200..=299).contains(&response.status()) {
        return Err(DownloadParseError::Invalid(
            "download request returned an error",
        ));
    }
    let body = response.into_body();
    if body.is_empty() || body.len() > MAX_INPUT_BYTES {
        return Err(DownloadParseError::Invalid(
            "download body is empty or oversized",
        ));
    }
    let temporary = path.with_extension("part");
    std::fs::write(&temporary, body)
        .map_err(|_| DownloadParseError::Invalid("cache write failed"))?;
    std::fs::rename(&temporary, &path)
        .map_err(|_| DownloadParseError::Invalid("cache commit failed"))?;
    Ok(SpecialResolution {
        local_path: path,
        label: target,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadParseError {
    Empty,
    Oversized,
    Invalid(&'static str),
    Utf8,
    Number,
    Depth,
    TrailingBytes,
}

/// Download a single file torrent with the standard BitTorrent peer wire
/// protocol. The implementation is intentionally bounded and sequential so a
/// malformed peer cannot allocate unbounded state. HTTP trackers are queried
/// first and each piece is verified against the SHA-1 hash in the metainfo.
fn download_magnet(
    meta: MagnetMeta,
    cache_dir: &Path,
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<SpecialResolution, DownloadParseError> {
    let mut peer_id = [0u8; 20];
    peer_id[..PEER_ID_PREFIX.len()].copy_from_slice(PEER_ID_PREFIX);
    peer_id[9..20].copy_from_slice(&std::process::id().to_be_bytes().repeat(3)[..11]);
    let mut peers = Vec::new();
    for tracker in meta.trackers.iter().take(32) {
        if let Ok(found) = query_tracker(tracker, meta.info_hash, peer_id, http, token.clone()) {
            for peer in found {
                if peers.len() >= 64 {
                    break;
                }
                if !peers.contains(&peer) {
                    peers.push(peer);
                }
            }
        }
        if peers.len() >= 64 {
            break;
        }
    }
    if peers.is_empty() {
        return Err(DownloadParseError::Invalid(
            "magnet tracker returned no peers",
        ));
    }
    for peer in peers {
        if let Ok(info) = fetch_magnet_metadata(peer, meta.info_hash, peer_id, token.clone()) {
            let mut metainfo = Vec::with_capacity(info.len() + 16);
            metainfo.extend_from_slice(b"d4:info");
            metainfo.extend_from_slice(&info);
            metainfo.push(b'e');
            let mut torrent = parse_torrent(&metainfo)?;
            torrent.announce = meta.trackers;
            return download_torrent(torrent, cache_dir, http, token);
        }
    }
    Err(DownloadParseError::Invalid("magnet metadata unavailable"))
}

fn fetch_magnet_metadata(
    peer: SocketAddr,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    token: CancellationToken,
) -> Result<Vec<u8>, DownloadParseError> {
    let mut stream = TcpStream::connect_timeout(&peer, std::time::Duration::from_secs(8))
        .map_err(|_| DownloadParseError::Invalid("magnet peer connection failed"))?;
    let timeout = std::time::Duration::from_secs(8);
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let mut handshake = Vec::with_capacity(68);
    handshake.push(19);
    handshake.extend_from_slice(b"BitTorrent protocol");
    let mut reserved = [0u8; 8];
    reserved[5] |= 0x10;
    handshake.extend_from_slice(&reserved);
    handshake.extend_from_slice(&info_hash);
    handshake.extend_from_slice(&peer_id);
    stream
        .write_all(&handshake)
        .map_err(|_| DownloadParseError::Invalid("magnet handshake failed"))?;
    let mut response = [0u8; 68];
    stream
        .read_exact(&mut response)
        .map_err(|_| DownloadParseError::Invalid("magnet handshake failed"))?;
    if response[0] != 19
        || &response[1..20] != b"BitTorrent protocol"
        || response[28..48] != info_hash
        || response[25] & 0x10 == 0
    {
        return Err(DownloadParseError::Invalid(
            "peer has no metadata extension",
        ));
    }
    let mut ext_id = None;
    let mut metadata_size = None;
    for _ in 0..32 {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let mut header = [0u8; 4];
        stream
            .read_exact(&mut header)
            .map_err(|_| DownloadParseError::Invalid("magnet peer timed out"))?;
        let length = u32::from_be_bytes(header) as usize;
        if length == 0 {
            continue;
        }
        if length > 2 * 1024 * 1024 {
            return Err(DownloadParseError::Invalid("magnet peer message too large"));
        }
        let mut message = vec![0u8; length];
        stream
            .read_exact(&mut message)
            .map_err(|_| DownloadParseError::Invalid("magnet peer message truncated"))?;
        if message[0] != 20 {
            continue;
        }
        if message.len() < 2 {
            continue;
        }
        if message[1] == 0 {
            let (value, end, _) = parse_value(&message[2..], 0, 0, false)?;
            let dict = as_dict(&value)?;
            if let Some(BValue::Dict(mapping)) = dict.get(b"m".as_slice()) {
                if let Some(BValue::Integer(id)) = mapping.get(b"ut_metadata".as_slice()) {
                    if *id > 0 && *id < 256 {
                        ext_id = Some(*id as u8);
                    }
                }
            }
            if let Some(BValue::Integer(size)) = dict.get(b"metadata_size".as_slice()) {
                if *size > 0 && (*size as usize) <= MAX_INPUT_BYTES {
                    metadata_size = Some(*size as usize);
                }
            }
            let _ = end;
            if let (Some(extension), Some(size)) = (ext_id, metadata_size) {
                let pieces = (size + 16_384 - 1) / 16_384;
                let mut output = vec![0u8; size];
                for piece in 0..pieces {
                    let payload = format!("d8:msg_typei0e5:piecei{piece}ee");
                    let length = 2 + payload.len();
                    stream.write_all(&(length as u32).to_be_bytes()).ok();
                    stream.write_all(&[20, extension]).ok();
                    stream.write_all(payload.as_bytes()).ok();
                    loop {
                        let mut block = [0u8; 4];
                        stream.read_exact(&mut block).map_err(|_| {
                            DownloadParseError::Invalid("magnet metadata timed out")
                        })?;
                        let n = u32::from_be_bytes(block) as usize;
                        if n == 0 || n > 2 * 1024 * 1024 {
                            continue;
                        }
                        let mut data = vec![0u8; n];
                        stream.read_exact(&mut data).map_err(|_| {
                            DownloadParseError::Invalid("magnet metadata truncated")
                        })?;
                        if data.len() < 2 || data[0] != 20 || data[1] != extension {
                            continue;
                        }
                        let (header, end, _) = parse_value(&data[2..], 0, 0, false)?;
                        let header = as_dict(&header)?;
                        if !matches!(header.get(b"msg_type".as_slice()), Some(BValue::Integer(1))) {
                            continue;
                        }
                        let start = end + 2;
                        if start > data.len() {
                            continue;
                        }
                        let chunk = &data[start..];
                        let offset = piece * 16_384;
                        if offset + chunk.len() <= output.len() {
                            output[offset..offset + chunk.len()].copy_from_slice(chunk);
                        }
                        break;
                    }
                }
                let mut hash = Sha1::new();
                hash.update(&output);
                if hash.finalize().as_slice() == info_hash {
                    return Ok(output);
                }
                return Err(DownloadParseError::Invalid("magnet metadata hash mismatch"));
            }
        }
    }
    Err(DownloadParseError::Invalid(
        "magnet metadata handshake unavailable",
    ))
}

fn download_torrent(
    meta: TorrentMeta,
    cache_dir: &Path,
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<SpecialResolution, DownloadParseError> {
    let selected = meta
        .files
        .iter()
        .find(|file| is_media_name(&file.path))
        .or_else(|| meta.files.first())
        .ok_or(DownloadParseError::Invalid("torrent has no files"))?;
    if !meta.single_file && meta.files.len() > 4096 {
        return Err(DownloadParseError::Invalid("torrent has too many files"));
    }
    std::fs::create_dir_all(cache_dir)
        .map_err(|_| DownloadParseError::Invalid("cache unavailable"))?;
    let safe_name = selected
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&meta.name)
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || ".-_".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let path = cache_dir.join(if safe_name.is_empty() {
        "torrent-download.bin"
    } else {
        &safe_name
    });
    if path.exists()
        && std::fs::metadata(&path)
            .map(|m| m.len() == selected.length)
            .unwrap_or(false)
    {
        return Ok(SpecialResolution {
            local_path: path,
            label: selected.path.clone(),
        });
    }
    let mut peers = Vec::new();
    let mut peer_id = [0u8; 20];
    peer_id[..PEER_ID_PREFIX.len()].copy_from_slice(PEER_ID_PREFIX);
    let pid = std::process::id().to_be_bytes();
    peer_id[PEER_ID_PREFIX.len()..PEER_ID_PREFIX.len() + pid.len()].copy_from_slice(&pid);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos().to_be_bytes())
        .unwrap_or_default();
    peer_id[13..20].copy_from_slice(&now[9..16]);
    for tracker in meta.announce.iter().take(32) {
        if let Ok(found) = query_tracker(tracker, meta.info_hash, peer_id, http, token.clone()) {
            for peer in found {
                if !peers.contains(&peer) {
                    peers.push(peer);
                }
            }
        }
        if peers.len() >= 64 {
            break;
        }
    }
    if peers.is_empty() {
        return Err(DownloadParseError::Invalid(
            "torrent tracker returned no peers",
        ));
    }
    let temporary = path.with_extension("part");
    let mut output = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&temporary)
        .map_err(|_| DownloadParseError::Invalid("cache write failed"))?;
    output
        .set_len(selected.length)
        .map_err(|_| DownloadParseError::Invalid("cache resize failed"))?;
    for (index, expected_hash) in meta.pieces.iter().enumerate() {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let offset = index as u64 * meta.piece_length;
        let expected_len = std::cmp::min(meta.piece_length, meta.total_length - offset) as usize;
        let mut downloaded = None;
        for peer in peers.iter().copied().take(64) {
            if let Ok(piece) = download_piece_from_peer(
                peer,
                meta.info_hash,
                peer_id,
                index as u32,
                expected_len,
                token.clone(),
            ) {
                let mut hasher = Sha1::new();
                hasher.update(&piece);
                if hasher.finalize().as_slice() == expected_hash {
                    downloaded = Some(piece);
                    break;
                }
            }
        }
        let piece = downloaded.ok_or(DownloadParseError::Invalid("torrent piece unavailable"))?;
        let piece_end = offset + piece.len() as u64;
        let selected_end = selected.offset.saturating_add(selected.length);
        let write_start = offset.max(selected.offset);
        let write_end = piece_end.min(selected_end);
        if write_end > write_start {
            let start = (write_start - offset) as usize;
            let end = (write_end - offset) as usize;
            let output_offset = write_start - selected.offset;
            use std::io::{Seek, SeekFrom};
            output
                .seek(SeekFrom::Start(output_offset))
                .and_then(|_| output.write_all(&piece[start..end]))
                .map_err(|_| DownloadParseError::Invalid("cache write failed"))?;
        }
    }
    output
        .sync_all()
        .map_err(|_| DownloadParseError::Invalid("cache flush failed"))?;
    drop(output);
    std::fs::rename(&temporary, &path)
        .map_err(|_| DownloadParseError::Invalid("cache commit failed"))?;
    Ok(SpecialResolution {
        local_path: path,
        label: selected.path.clone(),
    })
}

const ED2K_PART_SIZE: u64 = 9_728_000;
const ED2K_BLOCK_SIZE: u64 = 184_320;
const ED2K_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

fn ed2k_packet(protocol: u8, opcode: u8, payload: &[u8]) -> Result<Vec<u8>, DownloadParseError> {
    let length = payload
        .len()
        .checked_add(1)
        .ok_or(DownloadParseError::Oversized)?;
    let length = u32::try_from(length).map_err(|_| DownloadParseError::Oversized)?;
    let mut packet = Vec::with_capacity(payload.len() + 6);
    packet.push(protocol);
    packet.extend_from_slice(&length.to_le_bytes());
    packet.push(opcode);
    packet.extend_from_slice(payload);
    Ok(packet)
}

fn read_ed2k_frame(stream: &mut TcpStream) -> Result<(u8, u8, Vec<u8>), DownloadParseError> {
    let mut header = [0u8; 5];
    stream
        .read_exact(&mut header)
        .map_err(|_| DownloadParseError::Invalid("ed2k peer frame header failed"))?;
    let length = u32::from_le_bytes(
        header[1..5]
            .try_into()
            .map_err(|_| DownloadParseError::Invalid("invalid ed2k frame header"))?,
    ) as usize;
    if !(1..=ED2K_MAX_FRAME_BYTES).contains(&length) {
        return Err(DownloadParseError::Invalid("ed2k peer frame is oversized"));
    }
    let mut body = vec![0u8; length];
    stream
        .read_exact(&mut body)
        .map_err(|_| DownloadParseError::Invalid("ed2k peer frame body failed"))?;
    let protocol = header[0];
    let opcode = body[0];
    if protocol != 0xd4 {
        return Ok((protocol, opcode, body[1..].to_vec()));
    }
    let mut decoder = ZlibDecoder::new(&body[1..]);
    let mut unpacked = Vec::with_capacity(body.len().min(ED2K_MAX_FRAME_BYTES));
    let mut chunk = [0u8; 8192];
    loop {
        let read = decoder
            .read(&mut chunk)
            .map_err(|_| DownloadParseError::Invalid("ed2k packed frame inflate failed"))?;
        if read == 0 {
            break;
        }
        if unpacked.len().saturating_add(read) > ED2K_MAX_FRAME_BYTES {
            return Err(DownloadParseError::Invalid(
                "ed2k packed frame is oversized after inflate",
            ));
        }
        unpacked.extend_from_slice(&chunk[..read]);
    }
    Ok((0xc5, opcode, unpacked))
}

fn ed2k_hello(stream: &mut TcpStream, file_hash: [u8; 16]) -> Result<(), DownloadParseError> {
    let mut user_hash = [0u8; 16];
    getrandom::getrandom(&mut user_hash)
        .map_err(|_| DownloadParseError::Invalid("ed2k identity unavailable"))?;
    let mut payload = Vec::with_capacity(40);
    payload.push(16); // eD2K protocol version
    payload.extend_from_slice(&user_hash);
    payload.extend_from_slice(&0x0100_007fu32.to_le_bytes()); // loopback client id
    payload.extend_from_slice(&4662u16.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes()); // no optional hello tags
    payload.extend_from_slice(&0u32.to_le_bytes()); // server address
    payload.extend_from_slice(&0u16.to_le_bytes());
    stream
        .write_all(&ed2k_packet(0xe3, 0x01, &payload)?)
        .map_err(|_| DownloadParseError::Invalid("ed2k hello failed"))?;
    for _ in 0..8 {
        let (protocol, opcode, body) = read_ed2k_frame(stream)?;
        if protocol != 0xe3 && protocol != 0xc5 && protocol != 0xd4 {
            continue;
        }
        match opcode {
            0x4c => return Ok(()),               // OP_HELLOANSWER
            0x4d if body.len() >= 4 => continue, // OP_CHANGECLIENTID
            0x01 => continue,                    // some peers send their hello first
            _ => {}
        }
    }
    let _ = file_hash;
    Err(DownloadParseError::Invalid("ed2k hello answer unavailable"))
}

fn merge_ed2k_interval(intervals: &mut Vec<(u64, u64)>, start: u64, end: u64) -> u64 {
    if end <= start {
        return intervals.iter().map(|(left, right)| right - left).sum();
    }
    intervals.push((start, end));
    intervals.sort_unstable_by_key(|(left, _)| *left);
    let mut merged = Vec::with_capacity(intervals.len());
    for (left, right) in intervals.drain(..) {
        if let Some((_, previous_right)) = merged.last_mut() {
            if left <= *previous_right {
                *previous_right = (*previous_right).max(right);
                continue;
            }
        }
        merged.push((left, right));
    }
    let covered = merged.iter().map(|(left, right)| right - left).sum();
    *intervals = merged;
    covered
}

fn request_ed2k_range(
    stream: &mut TcpStream,
    hash: [u8; 16],
    start: u64,
    end: u64,
    output: &mut std::fs::File,
    token: &CancellationToken,
) -> Result<(), DownloadParseError> {
    if end <= start || end - start > ED2K_BLOCK_SIZE || end > u64::from(u32::MAX) {
        return Err(DownloadParseError::Invalid("ed2k range is out of bounds"));
    }
    let mut payload = Vec::with_capacity(40);
    payload.extend_from_slice(&hash);
    payload.extend_from_slice(&(start as u32).to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&(end as u32).to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    stream
        .write_all(&ed2k_packet(0xe3, 0x47, &payload)?)
        .map_err(|_| DownloadParseError::Invalid("ed2k part request failed"))?;

    let expected = (end - start) as usize;
    let mut data = vec![0u8; expected];
    let mut intervals = Vec::new();
    while merge_ed2k_interval(&mut intervals, 0, 0) < end - start {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let (protocol, opcode, body) = read_ed2k_frame(stream)?;
        if protocol != 0xe3 && protocol != 0xc5 && protocol != 0xd4 {
            continue;
        }
        if opcode == 0x48 {
            return Err(DownloadParseError::Invalid("ed2k peer has no file"));
        }
        if opcode != 0x46 && opcode != 0xa2 {
            continue;
        }
        let header = if opcode == 0xa2 { 32 } else { 24 };
        if body.len() < header || body[..16] != hash {
            continue;
        }
        let (part_start, part_end) = if opcode == 0xa2 {
            (
                u64::from_le_bytes(
                    body[16..24]
                        .try_into()
                        .map_err(|_| DownloadParseError::Invalid("invalid ed2k range"))?,
                ),
                u64::from_le_bytes(
                    body[24..32]
                        .try_into()
                        .map_err(|_| DownloadParseError::Invalid("invalid ed2k range"))?,
                ),
            )
        } else {
            (
                u64::from(u32::from_le_bytes(
                    body[16..20]
                        .try_into()
                        .map_err(|_| DownloadParseError::Invalid("invalid ed2k range"))?,
                )),
                u64::from(u32::from_le_bytes(
                    body[20..24]
                        .try_into()
                        .map_err(|_| DownloadParseError::Invalid("invalid ed2k range"))?,
                )),
            )
        };
        if part_end <= part_start || part_start >= end || part_end <= start {
            continue;
        }
        let bytes = &body[header..];
        if bytes.len() as u64 != part_end - part_start {
            continue;
        }
        let copy_start = part_start.max(start);
        let copy_end = part_end.min(end);
        let source_offset = (copy_start - part_start) as usize;
        let destination_offset = (copy_start - start) as usize;
        let copy_len = (copy_end - copy_start) as usize;
        data[destination_offset..destination_offset + copy_len]
            .copy_from_slice(&bytes[source_offset..source_offset + copy_len]);
        let covered = merge_ed2k_interval(&mut intervals, copy_start - start, copy_end - start);
        if covered >= end - start {
            use std::io::{Seek, SeekFrom};
            output
                .seek(SeekFrom::Start(start))
                .and_then(|_| output.write_all(&data))
                .map_err(|_| DownloadParseError::Invalid("ed2k cache write failed"))?;
            return Ok(());
        }
    }
    Err(DownloadParseError::Invalid("ed2k part incomplete"))
}

fn start_ed2k_file(stream: &mut TcpStream, hash: [u8; 16]) -> Result<(), DownloadParseError> {
    stream
        .write_all(&ed2k_packet(0xe3, 0x58, &hash)?)
        .map_err(|_| DownloadParseError::Invalid("ed2k filename request failed"))?;
    let mut filename_accepted = false;
    for _ in 0..8 {
        let (protocol, opcode, body) = read_ed2k_frame(stream)?;
        if protocol != 0xe3 && protocol != 0xc5 && protocol != 0xd4 {
            continue;
        }
        match opcode {
            0x59 if body.len() >= 16 && body[..16] == hash => {
                filename_accepted = true;
                break;
            }
            0x48 => return Err(DownloadParseError::Invalid("ed2k peer has no file")),
            0x4c => continue,
            _ => continue,
        }
    }
    if !filename_accepted {
        return Err(DownloadParseError::Invalid(
            "ed2k filename request rejected",
        ));
    }
    stream
        .write_all(&ed2k_packet(0xe3, 0x54, &hash)?)
        .map_err(|_| DownloadParseError::Invalid("ed2k upload request failed"))?;
    for _ in 0..8 {
        let (protocol, opcode, body) = read_ed2k_frame(stream)?;
        if protocol != 0xe3 && protocol != 0xc5 && protocol != 0xd4 {
            continue;
        }
        match opcode {
            0x55 => return Ok(()), // OP_ACCEPTUPLOADREQ
            0x46 | 0xa2 if body.len() >= 16 && body[..16] == hash => return Ok(()),
            0x48 => return Err(DownloadParseError::Invalid("ed2k peer has no file")),
            _ => continue,
        }
    }
    Err(DownloadParseError::Invalid("ed2k upload request rejected"))
}

fn download_ed2k_from_peer(
    source: SocketAddr,
    meta: &Ed2kMeta,
    temporary: &Path,
    token: &CancellationToken,
) -> Result<(), DownloadParseError> {
    let mut stream = TcpStream::connect_timeout(&source, std::time::Duration::from_secs(8))
        .map_err(|_| DownloadParseError::Invalid("ed2k peer connection failed"))?;
    let timeout = std::time::Duration::from_secs(8);
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    ed2k_hello(&mut stream, meta.hash)?;
    start_ed2k_file(&mut stream, meta.hash)?;
    let mut output = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(temporary)
        .map_err(|_| DownloadParseError::Invalid("ed2k cache write failed"))?;
    output
        .set_len(meta.size)
        .map_err(|_| DownloadParseError::Invalid("ed2k cache resize failed"))?;
    let mut offset = 0u64;
    while offset < meta.size {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let end = (offset + ED2K_BLOCK_SIZE).min(meta.size);
        request_ed2k_range(&mut stream, meta.hash, offset, end, &mut output, token)?;
        offset = end;
    }
    output
        .sync_all()
        .map_err(|_| DownloadParseError::Invalid("ed2k cache flush failed"))?;
    Ok(())
}

/// Ask one reachable eD2k peer for additional sources for this file. The
/// exchange is best effort and uses the bounded OP_REQUESTSOURCES2 wire form.
fn query_ed2k_peer_sources(
    source: SocketAddr,
    meta: &Ed2kMeta,
    token: &CancellationToken,
) -> Result<Vec<SocketAddr>, DownloadParseError> {
    let mut stream = TcpStream::connect_timeout(&source, std::time::Duration::from_secs(8))
        .map_err(|_| DownloadParseError::Invalid("ed2k source exchange connection failed"))?;
    let timeout = std::time::Duration::from_secs(8);
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    ed2k_hello(&mut stream, meta.hash)?;
    let mut payload = Vec::with_capacity(19);
    payload.push(4); // OP_REQUESTSOURCES2 version
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.extend_from_slice(&meta.hash);
    stream
        .write_all(&ed2k_packet(0xc5, 0x83, &payload)?)
        .map_err(|_| DownloadParseError::Invalid("ed2k source exchange request failed"))?;
    for _ in 0..8 {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let (protocol, opcode, body) = read_ed2k_frame(&mut stream)?;
        if protocol != 0xe3 && protocol != 0xc5 && protocol != 0xd4 {
            continue;
        }
        if opcode != 0x84 || body.len() < 19 || body[1..17] != meta.hash {
            continue;
        }
        let version = body[0];
        if !(1..=4).contains(&version) {
            continue;
        }
        let count =
            usize::from(u16::from_le_bytes(body[17..19].try_into().map_err(
                |_| DownloadParseError::Invalid("invalid ed2k source list"),
            )?))
            .min(64);
        let entry_size = match version {
            1 => 12,
            2 | 3 => 28,
            _ => 29,
        };
        let available = body.len().saturating_sub(19) / entry_size;
        let count = count.min(available);
        let mut cursor = &body[19..];
        let mut output = Vec::with_capacity(count);
        for _ in 0..count {
            let client_id = u32::from_le_bytes(
                cursor[..4]
                    .try_into()
                    .map_err(|_| DownloadParseError::Invalid("invalid ed2k source"))?,
            );
            let ip = if client_id < 0x0100_0000 {
                // Low-ID peers require callback through their server. The
                // advertised server address is the next four bytes in the
                // source record, while the direct TCP port remains bytes 4..6.
                cursor[6..10]
                    .try_into()
                    .map_err(|_| DownloadParseError::Invalid("invalid ed2k source"))?
            } else if version < 3 {
                client_id.to_le_bytes()
            } else {
                client_id.to_be_bytes()
            };
            let address = SocketAddr::new(
                IpAddr::V4(Ipv4Addr::from(ip)),
                u16::from_le_bytes(
                    cursor[4..6]
                        .try_into()
                        .map_err(|_| DownloadParseError::Invalid("invalid ed2k source"))?,
                ),
            );
            cursor = &cursor[entry_size..];
            if address.port() != 0 && !output.contains(&address) && address != source {
                output.push(address);
            }
        }
        return Ok(output);
    }
    Err(DownloadParseError::Invalid(
        "ed2k source exchange unavailable",
    ))
}

fn ed2k_file_hash(
    path: &Path,
    size: u64,
    token: &CancellationToken,
) -> Result<[u8; 16], DownloadParseError> {
    let mut file = std::fs::File::open(path)
        .map_err(|_| DownloadParseError::Invalid("ed2k cache read failed"))?;
    let mut remaining = size;
    let mut part_hashes = Vec::new();
    while remaining > 0 || part_hashes.is_empty() {
        let part_len = remaining.min(ED2K_PART_SIZE);
        let mut hasher = Md4::new();
        let mut left = part_len;
        let mut buffer = vec![0u8; 64 * 1024];
        while left > 0 {
            token
                .check()
                .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
            let read_len = (left as usize).min(buffer.len());
            let read = file
                .read(&mut buffer[..read_len])
                .map_err(|_| DownloadParseError::Invalid("ed2k cache read failed"))?;
            if read == 0 {
                return Err(DownloadParseError::Invalid("ed2k cache is truncated"));
            }
            hasher.update(&buffer[..read]);
            left -= read as u64;
        }
        part_hashes.push(hasher.finalize().into());
        remaining -= part_len;
    }
    if part_hashes.len() == 1 {
        return Ok(part_hashes[0]);
    }
    let mut hasher = Md4::new();
    for hash in part_hashes {
        hasher.update(hash);
    }
    Ok(hasher.finalize().into())
}

/// Query one classic eD2k server for peers advertising a file. The request is
/// intentionally bounded and plaintext. Servers that require obfuscation are
/// skipped and direct peers remain available as a fallback.
fn query_ed2k_server_sources(
    server: SocketAddr,
    meta: &Ed2kMeta,
    token: &CancellationToken,
) -> Result<Vec<SocketAddr>, DownloadParseError> {
    let mut stream = TcpStream::connect_timeout(&server, std::time::Duration::from_secs(8))
        .map_err(|_| DownloadParseError::Invalid("ed2k server connection failed"))?;
    let timeout = std::time::Duration::from_secs(8);
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();

    let mut identity = [0u8; 16];
    getrandom::getrandom(&mut identity)
        .map_err(|_| DownloadParseError::Invalid("ed2k identity unavailable"))?;
    let mut login = Vec::with_capacity(32);
    login.extend_from_slice(&identity);
    login.extend_from_slice(&0x0100_007fu32.to_le_bytes());
    login.extend_from_slice(&4662u16.to_le_bytes());
    login.extend_from_slice(&0u32.to_le_bytes()); // no optional tags
    stream
        .write_all(&ed2k_packet(0xe3, 0x01, &login)?)
        .map_err(|_| DownloadParseError::Invalid("ed2k server login failed"))?;

    // Servers normally send OP_IDCHANGE before accepting requests. Consume a
    // small bounded number of frames to tolerate greeting/status packets.
    let mut logged_in = false;
    for _ in 0..8 {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let (protocol, opcode, body) = read_ed2k_frame(&mut stream)?;
        if protocol != 0xe3 && protocol != 0xc5 && protocol != 0xd4 {
            continue;
        }
        match opcode {
            0x40 if body.len() >= 4 => {
                logged_in = true;
                break;
            }
            0x05 => return Err(DownloadParseError::Invalid("ed2k server rejected login")),
            _ => {}
        }
    }
    if !logged_in {
        return Err(DownloadParseError::Invalid(
            "ed2k server login response unavailable",
        ));
    }

    let mut request = Vec::with_capacity(28);
    request.extend_from_slice(&meta.hash);
    if meta.size > u64::from(u32::MAX) {
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&meta.size.to_le_bytes());
    } else {
        request.extend_from_slice(&(meta.size as u32).to_le_bytes());
    }
    stream
        .write_all(&ed2k_packet(0xe3, 0x19, &request)?)
        .map_err(|_| DownloadParseError::Invalid("ed2k source request failed"))?;

    for _ in 0..8 {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let (protocol, opcode, body) = read_ed2k_frame(&mut stream)?;
        if protocol != 0xe3 && protocol != 0xc5 && protocol != 0xd4 {
            continue;
        }
        if opcode != 0x42 && opcode != 0x44 {
            continue;
        }
        if body.len() < 17 || body[..16] != meta.hash {
            continue;
        }
        let count = usize::from(body[16]).min(64);
        let mut cursor = &body[17..];
        let mut output = Vec::with_capacity(count);
        for _ in 0..count {
            if cursor.len() < 6 {
                break;
            }
            let client_id = u32::from_le_bytes(
                cursor[..4]
                    .try_into()
                    .map_err(|_| DownloadParseError::Invalid("invalid ed2k server source"))?,
            );
            let port = u16::from_le_bytes(
                cursor[4..6]
                    .try_into()
                    .map_err(|_| DownloadParseError::Invalid("invalid ed2k server source"))?,
            );
            cursor = &cursor[6..];
            if port == 0 {
                continue;
            }
            let ip = Ipv4Addr::from(client_id.to_le_bytes());
            let address = SocketAddr::new(IpAddr::V4(ip), port);
            if !output.contains(&address) {
                output.push(address);
            }
        }
        return Ok(output);
    }
    Err(DownloadParseError::Invalid(
        "ed2k server source response unavailable",
    ))
}

fn download_ed2k(
    meta: Ed2kMeta,
    cache_dir: &Path,
    token: CancellationToken,
) -> Result<SpecialResolution, DownloadParseError> {
    if meta.sources.is_empty() && meta.source_names.is_empty() && meta.server_names.is_empty() {
        return Err(DownloadParseError::Invalid(
            "ed2k link has no direct peer source",
        ));
    }
    std::fs::create_dir_all(cache_dir)
        .map_err(|_| DownloadParseError::Invalid("cache unavailable"))?;
    let safe_name = meta
        .name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || ".-_".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let path = cache_dir.join(if safe_name.is_empty() {
        "ed2k-download.bin"
    } else {
        &safe_name
    });
    if path.exists()
        && std::fs::metadata(&path)
            .map(|metadata| metadata.len() == meta.size)
            .unwrap_or(false)
        && ed2k_file_hash(&path, meta.size, &token)
            .map(|hash| hash == meta.hash)
            .unwrap_or(false)
    {
        return Ok(SpecialResolution {
            local_path: path,
            label: meta.name,
        });
    }
    let temporary = path.with_extension("ed2k.part");
    let mut last_error = None;
    let mut sources = meta.sources.clone();
    for source in meta.source_names.iter().take(64) {
        if let Ok(addresses) = source.to_socket_addrs() {
            for address in addresses {
                if !sources.contains(&address) {
                    sources.push(address);
                }
                if sources.len() >= 64 {
                    break;
                }
            }
        }
        if sources.len() >= 64 {
            break;
        }
    }
    // `s=` entries identify eD2k servers, rather than peers. Query each server
    // with a bounded one shot GETSOURCES request before trying direct peers.
    for server in meta.server_names.iter().take(8) {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        if let Ok(server_addr) = server.to_socket_addrs().and_then(|mut addrs| {
            addrs
                .next()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no address"))
        }) {
            if let Ok(found) = query_ed2k_server_sources(server_addr, &meta, &token) {
                for source in found {
                    if !sources.contains(&source) {
                        sources.push(source);
                    }
                    if sources.len() >= 64 {
                        break;
                    }
                }
            }
        }
        if sources.len() >= 64 {
            break;
        }
    }
    let initial_sources = sources.iter().copied().take(4).collect::<Vec<_>>();
    for source in initial_sources {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        if let Ok(found) = query_ed2k_peer_sources(source, &meta, &token) {
            for discovered in found {
                if !sources.contains(&discovered) {
                    sources.push(discovered);
                }
                if sources.len() >= 64 {
                    break;
                }
            }
        }
        if sources.len() >= 64 {
            break;
        }
    }
    for source in sources.into_iter().take(16) {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        let _ = std::fs::remove_file(&temporary);
        match download_ed2k_from_peer(source, &meta, &temporary, &token).and_then(|_| {
            let actual = ed2k_file_hash(&temporary, meta.size, &token)?;
            if actual != meta.hash {
                return Err(DownloadParseError::Invalid("ed2k file hash mismatch"));
            }
            Ok(())
        }) {
            Ok(()) => {
                std::fs::rename(&temporary, &path)
                    .map_err(|_| DownloadParseError::Invalid("ed2k cache commit failed"))?;
                return Ok(SpecialResolution {
                    local_path: path,
                    label: meta.name,
                });
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or(DownloadParseError::Invalid("ed2k peer unavailable")))
}

fn download_piece_from_peer(
    peer: SocketAddr,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    piece_index: u32,
    piece_length: usize,
    token: CancellationToken,
) -> Result<Vec<u8>, DownloadParseError> {
    let mut stream = TcpStream::connect_timeout(&peer, std::time::Duration::from_secs(8))
        .map_err(|_| DownloadParseError::Invalid("torrent peer connection failed"))?;
    let timeout = std::time::Duration::from_secs(8);
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    let mut handshake = Vec::with_capacity(68);
    handshake.push(19);
    handshake.extend_from_slice(b"BitTorrent protocol");
    handshake.extend_from_slice(&[0u8; 8]);
    handshake.extend_from_slice(&info_hash);
    handshake.extend_from_slice(&peer_id);
    stream
        .write_all(&handshake)
        .map_err(|_| DownloadParseError::Invalid("torrent handshake failed"))?;
    let mut response = [0u8; 68];
    stream
        .read_exact(&mut response)
        .map_err(|_| DownloadParseError::Invalid("torrent handshake failed"))?;
    if response[0] != 19
        || &response[1..20] != b"BitTorrent protocol"
        || response[28..48] != info_hash
    {
        return Err(DownloadParseError::Invalid("torrent peer hash mismatch"));
    }
    let mut interested = [0u8; 5];
    interested[3] = 2;
    interested[4] = 2;
    stream
        .write_all(&interested)
        .map_err(|_| DownloadParseError::Invalid("torrent interested failed"))?;
    let mut piece = vec![0u8; piece_length];
    let mut received = vec![false; (piece_length + 16 * 1024 - 1) / (16 * 1024)];
    let mut complete = 0usize;
    let mut unchoked = false;
    while complete < piece_length {
        token
            .check()
            .map_err(|_| DownloadParseError::Invalid("download cancelled"))?;
        if unchoked {
            for (block, done) in received.iter().enumerate() {
                if *done {
                    continue;
                }
                let begin = block * 16 * 1024;
                let length = std::cmp::min(16 * 1024, piece_length - begin);
                let mut request = [0u8; 17];
                request[..4].copy_from_slice(&13u32.to_be_bytes());
                request[4] = 6;
                request[5..9].copy_from_slice(&piece_index.to_be_bytes());
                request[9..13].copy_from_slice(&(begin as u32).to_be_bytes());
                request[13..17].copy_from_slice(&(length as u32).to_be_bytes());
                stream
                    .write_all(&request)
                    .map_err(|_| DownloadParseError::Invalid("torrent request failed"))?;
            }
        }
        let mut header = [0u8; 4];
        stream
            .read_exact(&mut header)
            .map_err(|_| DownloadParseError::Invalid("torrent peer timed out"))?;
        let length = u32::from_be_bytes(header) as usize;
        if length == 0 {
            continue;
        }
        if length > 2 * 1024 * 1024 {
            return Err(DownloadParseError::Invalid(
                "torrent peer message too large",
            ));
        }
        let mut message = vec![0u8; length];
        stream
            .read_exact(&mut message)
            .map_err(|_| DownloadParseError::Invalid("torrent peer message truncated"))?;
        match message[0] {
            0 => return Err(DownloadParseError::Invalid("torrent peer choked")),
            1 => unchoked = true,
            7 if message.len() >= 9 => {
                let index = u32::from_be_bytes(
                    message[1..5]
                        .try_into()
                        .map_err(|_| DownloadParseError::Invalid("invalid torrent piece"))?,
                );
                let begin = u32::from_be_bytes(
                    message[5..9]
                        .try_into()
                        .map_err(|_| DownloadParseError::Invalid("invalid torrent piece"))?,
                ) as usize;
                if index == piece_index && begin < piece_length {
                    let data = &message[9..];
                    let expected = std::cmp::min(16 * 1024, piece_length - begin);
                    if data.len() == expected && begin + data.len() <= piece_length {
                        let block = begin / (16 * 1024);
                        if !received[block] {
                            piece[begin..begin + data.len()].copy_from_slice(data);
                            received[block] = true;
                            complete += data.len();
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(piece)
}

impl std::fmt::Display for DownloadParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("download input is empty"),
            Self::Oversized => f.write_str("download input exceeds the size limit"),
            Self::Invalid(reason) => write!(f, "invalid download metadata: {reason}"),
            Self::Utf8 => f.write_str("download metadata is not UTF-8"),
            Self::Number => f.write_str("invalid download number"),
            Self::Depth => f.write_str("download metadata nesting is too deep"),
            Self::TrailingBytes => f.write_str("download metadata has trailing bytes"),
        }
    }
}
impl std::error::Error for DownloadParseError {}

pub fn decode_thunder_url(value: &str) -> Result<String, DownloadParseError> {
    let lower = value.to_ascii_lowercase();
    if !(lower.starts_with("thunder://") || lower.starts_with("thunderx://")) {
        return Err(DownloadParseError::Invalid("not a Thunder URL"));
    }
    let encoded = value
        .split_once("://")
        .map(|(_, payload)| payload)
        .ok_or(DownloadParseError::Invalid("missing Thunder payload"))?;
    if encoded.is_empty() || encoded.len() > 2 * MAX_INPUT_BYTES {
        return Err(DownloadParseError::Oversized);
    }
    let mut padded = encoded.as_bytes().to_vec();
    while padded.len() % 4 != 0 {
        padded.push(b'=');
    }
    let decoded = STANDARD
        .decode(padded)
        .map_err(|_| DownloadParseError::Invalid("invalid Thunder base64"))?;
    if decoded.len() < 4 || !decoded.starts_with(b"AA") || !decoded.ends_with(b"ZZ") {
        return Err(DownloadParseError::Invalid("invalid Thunder framing"));
    }
    let inner = &decoded[2..decoded.len() - 2];
    if inner.is_empty() || inner.len() > MAX_INPUT_BYTES || inner.contains(&0) {
        return Err(DownloadParseError::Invalid("invalid Thunder target"));
    }
    let target = String::from_utf8(inner.to_vec()).map_err(|_| DownloadParseError::Utf8)?;
    Url::parse(&target).map_err(|_| DownloadParseError::Invalid("Thunder target is not a URL"))?;
    Ok(target)
}

pub fn parse_magnet(value: &str) -> Result<MagnetMeta, DownloadParseError> {
    if value.len() > MAX_INPUT_BYTES {
        return Err(DownloadParseError::Oversized);
    }
    let url = Url::parse(value).map_err(|_| DownloadParseError::Invalid("invalid magnet URL"))?;
    if !url.scheme().eq_ignore_ascii_case("magnet") {
        return Err(DownloadParseError::Invalid("not a magnet URL"));
    }
    let mut hash = None;
    let mut display_name = None;
    let mut trackers = Vec::new();
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "xt" if hash.is_none() => {
                let Some(value) = value.strip_prefix("urn:btih:") else {
                    continue;
                };
                hash = Some(decode_btih(value)?);
            }
            "dn" if display_name.is_none() => {
                if !value.is_empty() && value.len() <= MAX_NAME_BYTES {
                    display_name = Some(value.into_owned());
                }
            }
            "tr" if trackers.len() < 32 => {
                if let Ok(tracker) = Url::parse(&value) {
                    if matches!(tracker.scheme(), "http" | "https" | "udp") {
                        trackers.push(tracker.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(MagnetMeta {
        info_hash: hash.ok_or(DownloadParseError::Invalid("magnet has no btih"))?,
        display_name,
        trackers,
    })
}

pub fn parse_ed2k(value: &str) -> Result<Ed2kMeta, DownloadParseError> {
    let lower = value.to_ascii_lowercase();
    if !lower.starts_with("ed2k://|file|") {
        return Err(DownloadParseError::Invalid("not an ed2k file URL"));
    }
    let fields: Vec<_> = value.split('|').collect();
    if fields.len() < 6 || fields[0] != "ed2k://" || fields[1] != "file" {
        return Err(DownloadParseError::Invalid("malformed ed2k file URL"));
    }
    let name = percent_decode(fields[2])?;
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(DownloadParseError::Invalid("invalid ed2k file name"));
    }
    let size = fields[3].parse().map_err(|_| DownloadParseError::Number)?;
    if size > 128 * 1024 * 1024 * 1024 {
        return Err(DownloadParseError::Invalid(
            "ed2k file size is out of range",
        ));
    }
    let hash = decode_hex::<16>(fields[4])?;
    let mut sources = Vec::new();
    let mut server_names = Vec::new();
    let mut terminated = false;
    for field in fields.iter().skip(5) {
        if *field == "/" {
            terminated = true;
            break;
        }
        if let Some(list) = field.strip_prefix("sources,") {
            for source in list.split(',').take(64) {
                if let Ok(address) = source.parse::<SocketAddr>() {
                    if address.port() != 0 && !sources.contains(&address) {
                        sources.push(address);
                    }
                }
            }
        } else if let Some(server) = field.strip_prefix("s=") {
            let server = server.trim();
            if !server.is_empty()
                && server.len() <= 255
                && !server
                    .bytes()
                    .any(|byte| byte.is_ascii_control() || byte == b'|' || byte == b'\0')
                && server_names.len() < 8
            {
                let endpoint = if server.parse::<SocketAddr>().is_ok() {
                    server.to_owned()
                } else if server.parse::<Ipv6Addr>().is_ok() {
                    format!("[{server}]:4661")
                } else if server.starts_with('[') && server.ends_with(']') {
                    format!("{server}:4661")
                } else if server.contains(':') {
                    server.to_owned()
                } else {
                    format!("{server}:4661")
                };
                if !server_names.contains(&endpoint) {
                    server_names.push(endpoint);
                }
            }
        }
    }
    if !terminated {
        return Err(DownloadParseError::Invalid("malformed ed2k file URL"));
    }
    Ok(Ed2kMeta {
        name,
        size,
        hash,
        sources,
        source_names: fields
            .iter()
            .skip(5)
            .take_while(|field| **field != "/")
            .filter_map(|field| field.strip_prefix("sources,"))
            .flat_map(|list| list.split(',').take(64))
            .filter(|source| source.parse::<SocketAddr>().is_err())
            .map(|source| {
                if source.contains(':') {
                    source.to_owned()
                } else {
                    format!("{source}:4662")
                }
            })
            .take(64)
            .collect(),
        server_names,
    })
}

pub fn parse_torrent(input: &[u8]) -> Result<TorrentMeta, DownloadParseError> {
    if input.is_empty() {
        return Err(DownloadParseError::Empty);
    }
    if input.len() > MAX_INPUT_BYTES {
        return Err(DownloadParseError::Oversized);
    }
    let (value, end, info_range) = parse_root(input)?;
    if end != input.len() {
        return Err(DownloadParseError::TrailingBytes);
    }
    let dict = as_dict(&value)?;
    let info = dict
        .get(b"info".as_slice())
        .ok_or(DownloadParseError::Invalid(
            "torrent has no info dictionary",
        ))?;
    let info_dict = as_dict(info)?;
    let name = bytes_string(
        info_dict
            .get(b"name".as_slice())
            .ok_or(DownloadParseError::Invalid("torrent has no name"))?,
    )?;
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains('/') || name.contains('\\') {
        return Err(DownloadParseError::Invalid("invalid torrent name"));
    }
    let piece_length = integer(
        info_dict
            .get(b"piece length".as_slice())
            .ok_or(DownloadParseError::Invalid("torrent has no piece length"))?,
    )? as u64;
    if !(16 * 1024..=16 * 1024 * 1024).contains(&piece_length) {
        return Err(DownloadParseError::Invalid(
            "torrent piece length is out of range",
        ));
    }
    let piece_bytes = bytes(
        info_dict
            .get(b"pieces".as_slice())
            .ok_or(DownloadParseError::Invalid("torrent has no pieces"))?,
    )?;
    if piece_bytes.is_empty() || piece_bytes.len() % 20 != 0 || piece_bytes.len() / 20 > MAX_PIECES
    {
        return Err(DownloadParseError::Invalid("invalid torrent piece hashes"));
    }
    let mut pieces = Vec::with_capacity(piece_bytes.len() / 20);
    for chunk in piece_bytes.chunks_exact(20) {
        pieces.push(
            chunk
                .try_into()
                .map_err(|_| DownloadParseError::Invalid("invalid torrent piece hashes"))?,
        );
    }
    let mut files = Vec::new();
    let total_length = if let Some(length) = info_dict.get(b"length".as_slice()) {
        let length = integer(length)? as u64;
        files.push(TorrentFile {
            path: name.clone(),
            length,
            offset: 0,
        });
        length
    } else {
        let file_values = info_dict
            .get(b"files".as_slice())
            .ok_or(DownloadParseError::Invalid("torrent has no file length"))?;
        let file_values = match file_values {
            BValue::List(files) => files,
            _ => return Err(DownloadParseError::Invalid("torrent files is not a list")),
        };
        if file_values.len() > 4096 {
            return Err(DownloadParseError::Invalid("too many torrent files"));
        }
        let mut total = 0u64;
        for file in file_values {
            let file = as_dict(file)?;
            let length = integer(
                file.get(b"length".as_slice())
                    .ok_or(DownloadParseError::Invalid("torrent file has no length"))?,
            )? as u64;
            let path = parse_torrent_file_path(
                file.get(b"path".as_slice())
                    .ok_or(DownloadParseError::Invalid("torrent file has no path"))?,
            )?;
            files.push(TorrentFile {
                path,
                length,
                offset: total,
            });
            total = total
                .checked_add(length)
                .ok_or(DownloadParseError::Invalid("torrent size overflow"))?;
        }
        total
    };
    let single_file = info_dict.contains_key(b"length".as_slice());
    if total_length == 0 || total_length > 128 * 1024 * 1024 * 1024 {
        return Err(DownloadParseError::Invalid("torrent size is out of range"));
    }
    let expected_piece_count = total_length
        .checked_add(piece_length - 1)
        .ok_or(DownloadParseError::Invalid("torrent size overflow"))?
        / piece_length;
    if pieces.len() as u64 != expected_piece_count {
        return Err(DownloadParseError::Invalid(
            "torrent piece hash count does not match size",
        ));
    }
    let announce = collect_announces(dict);
    let info_range = info_range.ok_or(DownloadParseError::Invalid("missing info range"))?;
    let mut hasher = Sha1::new();
    hasher.update(&input[info_range]);
    let info_hash = hasher.finalize().into();
    Ok(TorrentMeta {
        announce,
        name,
        piece_length,
        pieces,
        total_length,
        info_hash,
        single_file,
        files,
    })
}

fn parse_torrent_file_path(value: &BValue) -> Result<String, DownloadParseError> {
    let parts = match value {
        BValue::List(parts) => parts,
        _ => {
            return Err(DownloadParseError::Invalid(
                "torrent file path is not a list",
            ))
        }
    };
    if parts.is_empty() || parts.len() > 32 {
        return Err(DownloadParseError::Invalid("invalid torrent file path"));
    }
    let mut output = String::new();
    for part in parts {
        let part = bytes_string(part)?;
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.contains('/')
            || part.contains('\\')
        {
            return Err(DownloadParseError::Invalid("unsafe torrent file path"));
        }
        if output.len() + part.len() + 1 > MAX_NAME_BYTES {
            return Err(DownloadParseError::Invalid("torrent file path is too long"));
        }
        if !output.is_empty() {
            output.push('/');
        }
        output.push_str(&part);
    }
    Ok(output)
}

fn collect_announces(dict: &BTreeMap<Vec<u8>, BValue>) -> Vec<String> {
    let mut output = Vec::new();
    if let Some(value) = dict.get(b"announce".as_slice()) {
        if let Ok(value) = bytes_string(value) {
            output.push(value);
        }
    }
    if let Some(BValue::List(tiers)) = dict.get(b"announce-list".as_slice()) {
        for tier in tiers.iter().take(32) {
            if let BValue::List(trackers) = tier {
                for tracker in trackers.iter().take(32) {
                    if let Ok(value) = bytes_string(tracker) {
                        if !output.contains(&value) {
                            output.push(value);
                        }
                    }
                }
            }
        }
    }
    output
}

fn parse_root(
    input: &[u8],
) -> Result<(BValue, usize, Option<std::ops::Range<usize>>), DownloadParseError> {
    let (value, end, info_range) = parse_value(input, 0, 0, true)?;
    Ok((value, end, info_range))
}

fn parse_value(
    input: &[u8],
    offset: usize,
    depth: usize,
    root: bool,
) -> Result<(BValue, usize, Option<std::ops::Range<usize>>), DownloadParseError> {
    if depth > 64 || offset >= input.len() {
        return Err(DownloadParseError::Depth);
    }
    match input[offset] {
        b'i' => {
            let end = input[offset + 1..]
                .iter()
                .position(|byte| *byte == b'e')
                .map(|index| offset + 1 + index)
                .ok_or(DownloadParseError::Invalid("unterminated integer"))?;
            let number = std::str::from_utf8(&input[offset + 1..end])
                .map_err(|_| DownloadParseError::Number)?
                .parse()
                .map_err(|_| DownloadParseError::Number)?;
            Ok((BValue::Integer(number), end + 1, None))
        }
        b'l' => {
            let mut cursor = offset + 1;
            let mut values = Vec::new();
            while cursor < input.len() && input[cursor] != b'e' {
                let (value, end, _) = parse_value(input, cursor, depth + 1, false)?;
                values.push(value);
                if values.len() > 1_000_000 {
                    return Err(DownloadParseError::Invalid("list is too large"));
                }
                cursor = end;
            }
            if cursor >= input.len() {
                return Err(DownloadParseError::Invalid("unterminated list"));
            }
            Ok((BValue::List(values), cursor + 1, None))
        }
        b'd' => {
            let mut cursor = offset + 1;
            let mut values = BTreeMap::new();
            let mut info_range = None;
            while cursor < input.len() && input[cursor] != b'e' {
                let (key, key_end, _) = parse_value(input, cursor, depth + 1, false)?;
                let key = bytes(&key)?.to_vec();
                cursor = key_end;
                let value_start = cursor;
                let (value, end, nested_info) = parse_value(input, cursor, depth + 1, false)?;
                if root && key == b"info" {
                    info_range = Some(value_start..end);
                }
                if nested_info.is_some() {
                    return Err(DownloadParseError::Invalid("nested info dictionary"));
                }
                if values.insert(key, value).is_some() {
                    return Err(DownloadParseError::Invalid("duplicate dictionary key"));
                }
                cursor = end;
                if values.len() > 1_000_000 {
                    return Err(DownloadParseError::Invalid("dictionary is too large"));
                }
            }
            if cursor >= input.len() {
                return Err(DownloadParseError::Invalid("unterminated dictionary"));
            }
            Ok((BValue::Dict(values), cursor + 1, info_range))
        }
        byte if byte.is_ascii_digit() => {
            let colon = input[offset..]
                .iter()
                .position(|byte| *byte == b':')
                .map(|index| offset + index)
                .ok_or(DownloadParseError::Invalid("missing byte string length"))?;
            let length = std::str::from_utf8(&input[offset..colon])
                .map_err(|_| DownloadParseError::Number)?
                .parse::<usize>()
                .map_err(|_| DownloadParseError::Number)?;
            if length > MAX_INPUT_BYTES {
                return Err(DownloadParseError::Oversized);
            }
            let start = colon + 1;
            let end = start
                .checked_add(length)
                .ok_or(DownloadParseError::Oversized)?;
            if end > input.len() {
                return Err(DownloadParseError::Invalid("truncated byte string"));
            }
            Ok((BValue::Bytes(input[start..end].to_vec()), end, None))
        }
        _ => Err(DownloadParseError::Invalid("unknown bencode token")),
    }
}

fn as_dict(value: &BValue) -> Result<&BTreeMap<Vec<u8>, BValue>, DownloadParseError> {
    match value {
        BValue::Dict(value) => Ok(value),
        _ => Err(DownloadParseError::Invalid("expected dictionary")),
    }
}
fn bytes(value: &BValue) -> Result<&[u8], DownloadParseError> {
    match value {
        BValue::Bytes(value) => Ok(value),
        _ => Err(DownloadParseError::Invalid("expected byte string")),
    }
}
fn bytes_string(value: &BValue) -> Result<String, DownloadParseError> {
    String::from_utf8(bytes(value)?.to_vec()).map_err(|_| DownloadParseError::Utf8)
}
fn integer(value: &BValue) -> Result<i64, DownloadParseError> {
    match value {
        BValue::Integer(value) if *value >= 0 => Ok(*value),
        _ => Err(DownloadParseError::Number),
    }
}
fn decode_btih(value: &str) -> Result<[u8; 20], DownloadParseError> {
    if value.len() == 40 {
        return decode_hex(value);
    }
    let mut bits = 0u32;
    let mut bit_count = 0u8;
    let mut output = Vec::with_capacity(20);
    for byte in value.bytes() {
        let value = match byte.to_ascii_uppercase() {
            b'A'..=b'Z' => byte.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => byte - b'2' + 26,
            _ => return Err(DownloadParseError::Invalid("invalid magnet btih")),
        } as u32;
        bits = (bits << 5) | value;
        bit_count += 5;
        while bit_count >= 8 {
            bit_count -= 8;
            output.push((bits >> bit_count) as u8);
            bits &= (1 << bit_count) - 1;
        }
    }
    output
        .try_into()
        .map_err(|_| DownloadParseError::Invalid("magnet btih must be 20 bytes"))
}
fn decode_hex<const N: usize>(value: &str) -> Result<[u8; N], DownloadParseError> {
    if value.len() != N * 2 {
        return Err(DownloadParseError::Invalid("invalid hexadecimal length"));
    }
    let mut output = [0u8; N];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        output[index] = (hex(pair[0])? << 4) | hex(pair[1])?;
    }
    Ok(output)
}
fn hex(value: u8) -> Result<u8, DownloadParseError> {
    match value {
        b'0'..=b'9' => Ok(value - b'0'),
        b'a'..=b'f' => Ok(value - b'a' + 10),
        b'A'..=b'F' => Ok(value - b'A' + 10),
        _ => Err(DownloadParseError::Invalid("invalid hexadecimal digit")),
    }
}
fn percent_decode(value: &str) -> Result<String, DownloadParseError> {
    let mut output = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(DownloadParseError::Invalid("invalid percent escape"));
            }
            output.push((hex(bytes[index + 1])? << 4) | hex(bytes[index + 2])?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(output).map_err(|_| DownloadParseError::Utf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn torrent_bytes() -> Vec<u8> {
        b"d8:announce14:http://tracker4:infod4:name4:test6:lengthi4e12:piece lengthi16384e6:pieces20:01234567890123456789ee".to_vec()
    }

    #[test]
    fn parses_torrent_metadata_and_hashes_exact_info_bytes() {
        let torrent = parse_torrent(&torrent_bytes()).unwrap();
        assert_eq!(torrent.name, "test");
        assert_eq!(torrent.total_length, 4);
        assert_eq!(torrent.piece_length, 16384);
        assert_eq!(torrent.announce, vec!["http://tracker".to_string()]);
        let mut hasher = Sha1::new();
        hasher.update(
            b"d4:name4:test6:lengthi4e12:piece lengthi16384e6:pieces20:01234567890123456789e",
        );
        assert_eq!(torrent.info_hash, hasher.finalize().as_slice());
    }

    #[test]
    fn rejects_torrent_with_inconsistent_piece_hash_count() {
        let input = b"d4:infod4:name4:test6:lengthi40000e12:piece lengthi16384e6:pieces40:0123456789012345678901234567890123456789ee";
        assert!(matches!(
            parse_torrent(input),
            Err(DownloadParseError::Invalid(
                "torrent piece hash count does not match size"
            ))
        ));
    }

    #[test]
    fn parses_magnet_hex_and_base32_hashes() {
        let hex = "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213&dn=movie&tr=https%3A%2F%2Ftracker.example%2Fannounce";
        let parsed = parse_magnet(hex).unwrap();
        assert_eq!(parsed.info_hash[0], 0);
        assert_eq!(parsed.info_hash[19], 0x13);
        assert_eq!(parsed.display_name.as_deref(), Some("movie"));
        assert_eq!(parsed.trackers.len(), 1);
    }

    #[test]
    fn decodes_thunder_framing() {
        let encoded = STANDARD.encode(b"AAhttp://example.com/movie.mp4ZZ");
        let value = format!("thunder://{encoded}");
        assert_eq!(
            decode_thunder_url(&value).unwrap(),
            "http://example.com/movie.mp4"
        );
    }

    #[test]
    fn parses_ed2k_file_link() {
        let parsed =
            parse_ed2k("ed2k://|file|movie%20one.mkv|42|000102030405060708090a0b0c0d0e0f|sources,127.0.0.1:4662,peer.example|s=192.0.2.1:4662|/")
                .unwrap();
        assert_eq!(parsed.name, "movie one.mkv");
        assert_eq!(parsed.size, 42);
        assert_eq!(parsed.hash[15], 15);
        assert_eq!(parsed.sources, vec!["127.0.0.1:4662".parse().unwrap()]);
        assert_eq!(parsed.source_names, vec!["peer.example:4662"]);
        assert_eq!(parsed.server_names, vec!["192.0.2.1:4662"]);
    }

    #[test]
    fn parses_bounded_compact_tracker_peers() {
        let body = b"d5:peers6:\x7f\x00\x00\x01\x1a\xe1e";
        let peers = parse_compact_tracker_peers(body).unwrap();
        assert_eq!(peers, vec!["127.0.0.1:6881".parse().unwrap()]);
    }

    #[test]
    fn parses_ipv6_and_mixed_compact_tracker_peers() {
        let body = b"d5:peers6:\x7f\x00\x00\x01\x1a\xe16:peers618:\x20\x01\x0d\xb8\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x1a\xe2e";
        let peers = parse_compact_tracker_peers(body).unwrap();
        assert_eq!(
            peers,
            vec![
                "127.0.0.1:6881".parse().unwrap(),
                "[2001:db8::1]:6882".parse().unwrap()
            ]
        );
    }

    #[test]
    fn rejects_misaligned_ipv6_compact_tracker_peers() {
        let body = b"d6:peers610:0123456789e";
        assert!(matches!(
            parse_compact_tracker_peers(body),
            Err(DownloadParseError::Invalid("invalid compact peer list"))
        ));
    }

    #[test]
    fn accepts_legacy_noncompact_tracker_peers() {
        let body = b"d5:peersld2:ip9:127.0.0.14:porti6881eeee";
        assert_eq!(
            parse_compact_tracker_peers(body).unwrap(),
            vec!["127.0.0.1:6881".parse().unwrap()]
        );
    }
}

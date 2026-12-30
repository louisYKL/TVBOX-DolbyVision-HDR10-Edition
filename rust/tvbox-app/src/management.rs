//! Native local management endpoints and bounded UI inbox. HTTP workers enqueue
//! data-only actions; Android objects are never used outside the UI owner.
//! Mutations require a per-process random access code and reject foreign origins.

use crate::ui::{MediaAction, Page};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::Value;
use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tvbox_network::{LocalHandler, LocalRequest, LocalResponse, LocalServer};

const INBOX_CAPACITY: usize = 16;
const MAX_PUSH_PATH_BYTES: usize = 16 * 1024;
const MAX_PUSH_URL_BYTES: usize = 8192;
const MAX_FILE_PATH_BYTES: usize = 8192;
const MAX_FILE_ENTRIES: usize = 512;
const MAX_FILE_READ_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILE_NAME_BYTES: usize = 255;
const MAX_UPLOAD_BYTES: usize = 1024 * 1024;
const MAX_CHUNKED_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_UPLOAD_FILES: usize = 8;
const MAX_ZIP_BYTES: usize = 64 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 2048;
const MAX_ZIP_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const REMOTE_INPUT_MAX_UNITS: usize = 64 * 1024;
// Java String.length() counts UTF-16 code units. One unit needs at most three
// UTF-8 bytes; supplementary characters use two units and four bytes.
const REMOTE_INPUT_MAX_BYTES: usize = REMOTE_INPUT_MAX_UNITS * 3;
pub(crate) fn remote_input_units(value: &str) -> Option<usize> {
    if value.len() > REMOTE_INPUT_MAX_BYTES {
        return None;
    }
    let units = value
        .encode_utf16()
        .take(REMOTE_INPUT_MAX_UNITS + 1)
        .count();
    (units <= REMOTE_INPUT_MAX_UNITS).then_some(units)
}
const REMOTE_DRAFTS: usize = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteInputTarget {
    Config,
    Live,
    WebDavUrl,
    WebDavUsername,
    WebDavPassword,
}
impl RemoteInputTarget {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "config" => Some(Self::Config),
            "live" => Some(Self::Live),
            "webdav_url" => Some(Self::WebDavUrl),
            "webdav_username" => Some(Self::WebDavUsername),
            "webdav_password" => Some(Self::WebDavPassword),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Live => "live",
            Self::WebDavUrl => "webdav_url",
            Self::WebDavUsername => "webdav_username",
            Self::WebDavPassword => "webdav_password",
        }
    }
    fn bit(self) -> u8 {
        1 << self as u8
    }
    pub fn is_address(self) -> bool {
        matches!(self, Self::Config | Self::Live | Self::WebDavUrl)
    }
}
#[derive(Debug, Default)]
struct InputReceipt {
    result: Mutex<Option<bool>>,
    ready: Condvar,
}
impl InputReceipt {
    fn finish(&self, filled: bool) {
        *self.result.lock().unwrap_or_else(|p| p.into_inner()) = Some(filled);
        self.ready.notify_all();
    }
    fn wait(&self, timeout: Duration) -> bool {
        let result = self.result.lock().unwrap_or_else(|p| p.into_inner());
        let (result, _) = self
            .ready
            .wait_timeout_while(result, timeout, |result| result.is_none())
            .unwrap_or_else(|p| p.into_inner());
        *result == Some(true)
    }
}
/// Contains data only. A response may report filled only after the UI owner
/// actually applied this exact draft, not merely because an editor was open.
pub struct RemoteInputDraft {
    target: RemoteInputTarget,
    value: String,
    receipt: Arc<InputReceipt>,
}
impl RemoteInputDraft {
    pub fn apply(self, fill: impl FnOnce(String) -> bool) -> bool {
        let filled = fill(self.value);
        self.receipt.finish(filled);
        filled
    }
}
#[derive(Clone, Debug)]
pub enum RemoteAction {
    Subscription(String),
    LiveUrl(String),
    Configure {
        subscription_url: Option<String>,
        live_url: Option<String>,
    },
    Search(String),
    Push {
        url: String,
        headers: Value,
    },
    Key(i32),
    Media(MediaAction),
    Open(Page),
}
impl RemoteAction {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::Subscription(url) | Self::LiveUrl(url) | Self::Search(url) => url.capacity(),
            Self::Configure {
                subscription_url,
                live_url,
            } => subscription_url
                .as_ref()
                .map_or(0, String::capacity)
                .saturating_add(live_url.as_ref().map_or(0, String::capacity)),
            Self::Push { url, headers } => url
                .capacity()
                .saturating_add(crate::footprint::json(headers)),
            _ => 0,
        })
    }
}
#[derive(Default)]
struct State {
    inbox: VecDeque<RemoteAction>,
    drafts: VecDeque<RemoteInputDraft>,
    // Five fixed targets: a set, not an ordered/allocation-bearing list.
    active_inputs: u8,
    page: String,
    status: String,
    address: Option<SocketAddr>,
    file_root: Option<PathBuf>,
}
struct Shared {
    state: Mutex<State>,
    code: String,
    proxy: Mutex<Option<crate::proxy::ProxyBridge>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
#[derive(Clone)]
pub struct ManagementBridge(Arc<Shared>);
impl ManagementBridge {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        let mut random = [0u8; 8];
        getrandom::getrandom(&mut random).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::Other, "management entropy unavailable")
        })?;
        let code = random.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self(Arc::new(Shared {
            state: Mutex::new(State::default()),
            code,
            proxy: Mutex::new(None),
            wake,
        })))
    }
    pub fn set_proxy(&self, proxy: crate::proxy::ProxyBridge) {
        *self.0.proxy.lock().unwrap_or_else(|p| p.into_inner()) = Some(proxy);
    }
    pub fn start(&self) -> std::io::Result<LocalServer> {
        let server = LocalServer::bind("0.0.0.0:9978", 2, 16, self.clone())?;
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .address = Some(server.local_addr());
        Ok(server)
    }
    pub fn credentials(&self) -> (Option<SocketAddr>, String) {
        (
            self.0
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .address,
            self.0.code.clone(),
        )
    }
    pub fn set_file_root(&self, root: impl Into<PathBuf>) -> bool {
        let root = root.into();
        if !root.is_absolute() || fs::create_dir_all(&root).is_err() {
            return false;
        }
        let Ok(root) = fs::canonicalize(root) else {
            return false;
        };
        let Ok(metadata) = fs::metadata(&root) else {
            return false;
        };
        if !metadata.is_dir() {
            return false;
        }
        // External storage can exist while the app lacks write permission.
        // Probe and remove one private name so the management page reports
        // unavailable instead of failing halfway through an upload.
        let mut probe = None;
        for nonce in 0..3 {
            let candidate = root.join(format!(".tvbox-permission-{}-{nonce}", std::process::id()));
            if fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
                .is_ok()
            {
                probe = Some(candidate);
                break;
            }
        }
        if probe.is_none() {
            return false;
        }
        let _ = fs::remove_file(probe.expect("permission probe"));
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .file_root = Some(root);
        true
    }
    pub fn update_status(&self, page: String, status: String) {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        state.page = page.chars().take(128).collect();
        state.status = status.chars().take(512).collect();
    }
    pub fn set_active_input(&self, target: Option<RemoteInputTarget>) {
        match target {
            Some(target) => self.set_active_inputs(std::slice::from_ref(&target)),
            None => self.set_active_inputs(&[]),
        }
    }
    pub fn set_active_inputs(&self, targets: &[RemoteInputTarget]) {
        let next = targets.iter().fold(0, |bits, target| bits | target.bit());
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.active_inputs == next {
            return;
        }
        state.active_inputs = next;
        drop(state);
        (self.0.wake)();
    }
    pub fn take_input(&self, target: RemoteInputTarget) -> Option<RemoteInputDraft> {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.active_inputs & target.bit() == 0 {
            return None;
        }
        let index = state
            .drafts
            .iter()
            .position(|draft| draft.target == target)?;
        state.drafts.remove(index)
    }
    fn put_input(&self, target: RemoteInputTarget, value: String) -> Arc<InputReceipt> {
        let receipt = Arc::new(InputReceipt::default());
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(index) = state.drafts.iter().position(|draft| draft.target == target) {
            if let Some(previous) = state.drafts.remove(index) {
                previous.receipt.finish(false);
            }
        } else if state.drafts.len() >= REMOTE_DRAFTS {
            if let Some(previous) = state.drafts.pop_front() {
                previous.receipt.finish(false);
            }
        }
        state.drafts.push_back(RemoteInputDraft {
            target,
            value,
            receipt: Arc::clone(&receipt),
        });
        drop(state);
        (self.0.wake)();
        receipt
    }
    fn file_root(&self) -> Option<(PathBuf, String)> {
        let state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        let root = state.file_root.clone()?;
        let remote = state
            .address
            .map(|address| format!("clan://{address}/"))
            .unwrap_or_else(|| "clan://localhost/".into());
        Some((root, remote))
    }
    fn file_get(&self, path: &str) -> LocalResponse {
        let Some((root, remote)) = self.file_root() else {
            return response(503, "Service Unavailable", "file manager unavailable");
        };
        let Some(relative) = path.strip_prefix("/file/") else {
            return LocalResponse::not_found();
        };
        let Some(target) = resolve_existing(&root, relative) else {
            return response(404, "Not Found", "file not found");
        };
        if target.is_dir() {
            return file_listing_response(relative, &target, &remote);
        }
        let Ok(metadata) = fs::metadata(&target) else {
            return response(404, "Not Found", "file not found");
        };
        if metadata.len() > MAX_FILE_READ_BYTES as u64 {
            return response(413, "Content Too Large", "file is too large");
        }
        let Ok(body) = fs::read(target) else {
            return response(403, "Forbidden", "file cannot be read");
        };
        LocalResponse {
            status: 200,
            reason: "OK",
            headers: vec![
                ("Content-Type".into(), "application/octet-stream".into()),
                ("Cache-Control".into(), "no-store".into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
            ],
            body,
        }
    }
    fn file_mutation(&self, operation: &str, params: &Value) -> LocalResponse {
        let Some((root, _)) = self.file_root() else {
            return response(503, "Service Unavailable", "file manager unavailable");
        };
        let field = |name: &str| {
            params
                .get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let relative = field("path").unwrap_or("");
        if relative.len() > MAX_FILE_PATH_BYTES {
            return response(413, "Content Too Large", "file path too large");
        }
        match operation {
            "/newFolder" => {
                let Some(name) = field("name") else {
                    return response(400, "Bad Request", "folder name is required");
                };
                if !valid_file_name(name) {
                    return response(400, "Bad Request", "invalid folder name");
                }
                let Some(parent) = resolve_existing(&root, relative) else {
                    return response(404, "Not Found", "parent folder not found");
                };
                if !parent.is_dir() {
                    return response(400, "Bad Request", "parent is not a folder");
                }
                let target = parent.join(name);
                if target.exists() {
                    return plain_response("ok");
                }
                if fs::create_dir(&target).is_err()
                    || fs::write(target.join(".tvbox_folder"), []).is_err()
                {
                    return response(403, "Forbidden", "folder cannot be created");
                }
                plain_response("ok")
            }
            "/delFolder" | "/delFile" => {
                if relative.is_empty() {
                    return response(400, "Bad Request", "root cannot be deleted");
                }
                let Some(target) = resolve_existing(&root, relative) else {
                    return plain_response("ok");
                };
                let result = if operation == "/delFolder" {
                    target.is_dir().then(|| fs::remove_dir_all(target))
                } else {
                    target.is_file().then(|| fs::remove_file(target))
                };
                match result {
                    Some(Ok(())) | None => plain_response("ok"),
                    Some(Err(_)) => response(403, "Forbidden", "file cannot be deleted"),
                }
            }
            _ => response(404, "Not Found", "unknown file operation"),
        }
    }
    fn file_upload(&self, request: &LocalRequest) -> LocalResponse {
        let Some((root, _)) = self.file_root() else {
            return response(503, "Service Unavailable", "file manager unavailable");
        };
        let Some((relative, files)) = multipart_parts(request) else {
            return response(400, "Bad Request", "invalid multipart upload");
        };
        if relative.len() > MAX_FILE_PATH_BYTES || files.is_empty() {
            return response(400, "Bad Request", "invalid upload fields");
        }
        let Some(directory) = resolve_existing(&root, &relative) else {
            return response(404, "Not Found", "upload folder not found");
        };
        if !directory.is_dir() {
            return response(400, "Bad Request", "upload target is not a folder");
        }
        for (index, (name, bytes)) in files.into_iter().enumerate() {
            if bytes.len() > MAX_UPLOAD_BYTES {
                return response(413, "Content Too Large", "uploaded file is too large");
            }
            let target = directory.join(&name);
            let mut temporary = None;
            for nonce in 0..8 {
                let candidate = directory.join(format!(
                    ".tvbox-upload-{}-{index}-{nonce}",
                    std::process::id()
                ));
                match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(mut file) => {
                        if file.write_all(&bytes).is_err() || file.sync_all().is_err() {
                            let _ = fs::remove_file(&candidate);
                            return response(403, "Forbidden", "uploaded file cannot be written");
                        }
                        temporary = Some(candidate);
                        break;
                    }
                    Err(_) => continue,
                }
            }
            let Some(temporary) = temporary else {
                return response(503, "Service Unavailable", "upload staging is busy");
            };
            if target.exists() && fs::remove_file(&target).is_err() {
                let _ = fs::remove_file(&temporary);
                return response(403, "Forbidden", "existing file cannot be replaced");
            }
            if fs::rename(&temporary, &target).is_err() {
                let _ = fs::remove_file(&temporary);
                return response(403, "Forbidden", "uploaded file cannot be committed");
            }
        }
        plain_response("ok")
    }
    fn file_upload_chunk(&self, request: &LocalRequest) -> LocalResponse {
        let Some((root, _)) = self.file_root() else {
            return response(503, "Service Unavailable", "file manager unavailable");
        };
        let Some((_, query)) = request.path.split_once('?') else {
            return response(400, "Bad Request", "missing upload path");
        };
        let relative = url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "path")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let Some(directory) = resolve_existing(&root, &relative) else {
            return response(404, "Not Found", "upload folder not found");
        };
        let id = request.header("x-upload-id").unwrap_or("");
        let name = request.header("x-upload-name").unwrap_or("");
        if !directory.is_dir()
            || !valid_file_name(name)
            || id.is_empty()
            || id.len() > 96
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return response(400, "Bad Request", "invalid chunk upload identity");
        }
        let Ok(offset) = request
            .header("x-upload-offset")
            .unwrap_or("")
            .parse::<u64>()
        else {
            return response(400, "Bad Request", "invalid upload offset");
        };
        let Ok(total) = request
            .header("x-upload-total")
            .unwrap_or("")
            .parse::<u64>()
        else {
            return response(400, "Bad Request", "invalid upload size");
        };
        if total == 0
            || total > MAX_CHUNKED_UPLOAD_BYTES
            || offset > total
            || request.body.len() > MAX_UPLOAD_BYTES
            || offset.saturating_add(request.body.len() as u64) > total
        {
            return response(413, "Content Too Large", "invalid upload chunk");
        }
        let staging = directory.join(format!(".tvbox-chunk-{id}-{name}"));
        if fs::metadata(&staging).map(|m| m.len()).unwrap_or(0) != offset {
            return response(409, "Conflict", "upload offset does not match staged data");
        }
        let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&staging)
        else {
            return response(403, "Forbidden", "upload chunk cannot be written");
        };
        if file.write_all(&request.body).is_err() || file.sync_all().is_err() {
            return response(403, "Forbidden", "upload chunk cannot be committed");
        }
        let next = offset + request.body.len() as u64;
        let final_chunk = request
            .header("x-upload-final")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if next == total && final_chunk {
            let target = directory.join(name);
            if target.exists() && fs::remove_file(&target).is_err() {
                let _ = fs::remove_file(&staging);
                return response(403, "Forbidden", "existing file cannot be replaced");
            }
            if fs::rename(&staging, &target).is_err() {
                let _ = fs::remove_file(&staging);
                return response(403, "Forbidden", "uploaded file cannot be committed");
            }
            return plain_response("complete");
        }
        if final_chunk {
            let _ = fs::remove_file(&staging);
            return response(400, "Bad Request", "final chunk does not complete upload");
        }
        LocalResponse::ok_text(next.to_string())
    }
    fn file_extract_zip(&self, params: &Value) -> LocalResponse {
        let Some((root, _)) = self.file_root() else {
            return response(503, "Service Unavailable", "file manager unavailable");
        };
        let archive_name = params.get("archive").and_then(Value::as_str).unwrap_or("");
        let destination = params.get("path").and_then(Value::as_str).unwrap_or("");
        let Some(archive) = resolve_existing(&root, archive_name) else {
            return response(404, "Not Found", "archive not found");
        };
        if !archive.is_file() || archive_name.len() > MAX_FILE_PATH_BYTES {
            return response(400, "Bad Request", "invalid archive");
        }
        let Ok(data) = fs::read(&archive) else {
            return response(403, "Forbidden", "archive cannot be read");
        };
        if data.len() > MAX_ZIP_BYTES {
            return response(413, "Content Too Large", "archive is too large");
        }
        let Some(output) = resolve_existing(&root, destination) else {
            return response(404, "Not Found", "destination not found");
        };
        if !output.is_dir() || extract_zip_stored(&root, &output, &data).is_err() {
            return response(400, "Bad Request", "unsafe or unsupported zip archive");
        }
        plain_response("ok")
    }
    pub fn try_action(&self) -> Option<RemoteAction> {
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .inbox
            .pop_front()
    }
    fn enqueue(&self, action: RemoteAction) -> LocalResponse {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        let amount = action.retained_bytes();
        if state.inbox.len() == INBOX_CAPACITY
            || state
                .inbox
                .iter()
                .map(RemoteAction::retained_bytes)
                .fold(0usize, usize::saturating_add)
                .saturating_add(amount)
                > 512 * 1024
        {
            return response(503, "Service Unavailable", "management inbox is full");
        }
        state.inbox.push_back(action);
        drop(state);
        (self.0.wake)();
        LocalResponse::ok_json(br#"{"accepted":true}"#.to_vec())
    }
    fn allowed(&self, request: &LocalRequest) -> bool {
        let Some(code) = request.header("x-tvbox-code") else {
            return false;
        };
        if code.len() != self.0.code.len() {
            return false;
        }
        let mut mismatch = 0u8;
        for (a, b) in code.bytes().zip(self.0.code.bytes()) {
            mismatch |= a ^ b;
        }
        if mismatch != 0 {
            return false;
        }
        if let Some(origin) = request.header("origin") {
            let Ok(origin) = url::Url::parse(origin) else {
                return false;
            };
            let Some(host) = request.header("host") else {
                return false;
            };
            let Ok(expected) = url::Url::parse(&format!("http://{host}")) else {
                return false;
            };
            if !matches!(origin.scheme(), "http" | "https")
                || origin.host_str() != expected.host_str()
                || origin.port_or_known_default() != expected.port_or_known_default()
                || origin.port_or_known_default() != Some(9978)
            {
                return false;
            }
        }
        true
    }
}
fn valid_file_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_FILE_NAME_BYTES
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
}

fn decode_file_segments(encoded: &str) -> Option<Vec<String>> {
    if encoded.len() > MAX_FILE_PATH_BYTES {
        return None;
    }
    if encoded.is_empty() {
        return Some(Vec::new());
    }
    encoded
        .split('/')
        .map(|segment| {
            if segment.is_empty() {
                return None;
            }
            let query = format!("value={segment}");
            let value = url::form_urlencoded::parse(query.as_bytes())
                .next()
                .map(|(_, value)| value.into_owned())?;
            valid_file_name(&value).then_some(value)
        })
        .collect()
}

fn resolve_existing(root: &Path, encoded: &str) -> Option<PathBuf> {
    let segments = decode_file_segments(encoded)?;
    // Walk with symlink metadata before canonicalizing.  Canonicalizing first
    // would make an in-root symlink look like an ordinary path and allow a
    // delete/read operation to follow it to a different file between checks.
    let mut target = root.to_path_buf();
    for segment in segments {
        target.push(segment);
        if fs::symlink_metadata(&target)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
    }
    let target = fs::canonicalize(target).ok()?;
    target.starts_with(root).then_some(target)
}

fn zip_u16(data: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize)
}
fn zip_u32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Extract the deliberately bounded subset needed by the management page.
/// Deflate and encrypted/data-descriptor entries are rejected because accepting
/// them without a streaming budget would make this endpoint an allocation and
/// decompression bomb. Stored entries still cover exported local files and are
/// checked for traversal, symlink replacement, size and CRC integrity.
fn extract_zip_stored(root: &Path, output: &Path, data: &[u8]) -> Result<(), ()> {
    let start = data.len().saturating_sub(65_557);
    let eocd = data[start..]
        .windows(4)
        .rposition(|sig| sig == b"PK\x05\x06")
        .map(|offset| start + offset)
        .ok_or(())?;
    let entries = zip_u16(data, eocd + 10).ok_or(())?;
    let central_size = zip_u32(data, eocd + 12).ok_or(())?;
    let central_offset = zip_u32(data, eocd + 16).ok_or(())?;
    if entries > MAX_ZIP_ENTRIES || central_offset.checked_add(central_size).ok_or(())? > data.len()
    {
        return Err(());
    }
    let mut cursor = central_offset;
    let mut total_output = 0u64;
    for _ in 0..entries {
        if data.get(cursor..cursor + 4) != Some(b"PK\x01\x02") {
            return Err(());
        }
        let flags = zip_u16(data, cursor + 8).ok_or(())?;
        let method = zip_u16(data, cursor + 10).ok_or(())?;
        let expected_crc = zip_u32(data, cursor + 16).ok_or(())? as u32;
        let compressed = zip_u32(data, cursor + 20).ok_or(())?;
        let uncompressed = zip_u32(data, cursor + 24).ok_or(())?;
        let name_len = zip_u16(data, cursor + 28).ok_or(())?;
        let extra_len = zip_u16(data, cursor + 30).ok_or(())?;
        let comment_len = zip_u16(data, cursor + 32).ok_or(())?;
        let local_offset = zip_u32(data, cursor + 42).ok_or(())?;
        let end = cursor
            .checked_add(46 + name_len + extra_len + comment_len)
            .ok_or(())?;
        let name_bytes = data.get(cursor + 46..cursor + 46 + name_len).ok_or(())?;
        let name = std::str::from_utf8(name_bytes).map_err(|_| ())?;
        if flags & 1 != 0 || flags & 8 != 0 || method != 0 || uncompressed != compressed {
            return Err(());
        }
        let is_dir = name.ends_with('/');
        let clean = name.trim_end_matches('/');
        if clean.is_empty() {
            return Err(());
        }
        let segments: Vec<_> = clean.split('/').collect();
        if segments.iter().any(|segment| !valid_file_name(segment)) {
            return Err(());
        }
        total_output = total_output.checked_add(uncompressed as u64).ok_or(())?;
        if total_output > MAX_ZIP_OUTPUT_BYTES {
            return Err(());
        }
        let mut target = output.to_path_buf();
        for segment in segments {
            target.push(segment);
        }
        let parent = target.parent().ok_or(())?;
        fs::create_dir_all(parent).map_err(|_| ())?;
        let canonical_parent = fs::canonicalize(parent).map_err(|_| ())?;
        if !canonical_parent.starts_with(root) {
            return Err(());
        }
        if is_dir {
            if target.exists()
                && fs::symlink_metadata(&target)
                    .map_err(|_| ())?
                    .file_type()
                    .is_symlink()
            {
                return Err(());
            }
            fs::create_dir_all(&target).map_err(|_| ())?;
        } else {
            // Every central-directory record must point at a local-file header
            // inside the archive.  Checking the signature and keeping the
            // payload before the central directory rejects forged offsets that
            // could otherwise make us interpret metadata as file bytes.
            if local_offset >= central_offset
                || data.get(local_offset..local_offset.saturating_add(4))
                    != Some(b"PK\x03\x04")
            {
                return Err(());
            }
            let local_name_len = zip_u16(data, local_offset + 26).ok_or(())?;
            let local_extra_len = zip_u16(data, local_offset + 28).ok_or(())?;
            let payload = local_offset
                .checked_add(30 + local_name_len + local_extra_len)
                .and_then(|at| data.get(at..at.checked_add(compressed)?))
                .ok_or(())?;
            if crc32(payload) != expected_crc {
                return Err(());
            }
            if target.exists()
                && fs::symlink_metadata(&target)
                    .map_err(|_| ())?
                    .file_type()
                    .is_symlink()
            {
                return Err(());
            }
            let mut file = fs::File::create(&target).map_err(|_| ())?;
            file.write_all(payload).map_err(|_| ())?;
            file.sync_all().map_err(|_| ())?;
        }
        cursor = end;
    }
    Ok(())
}

fn file_listing_response(relative: &str, directory: &Path, remote: &str) -> LocalResponse {
    let Ok(dir_entries) = fs::read_dir(directory) else {
        return response(403, "Forbidden", "folder cannot be read");
    };
    let mut entries = Vec::new();
    for entry in dir_entries {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        entries.push((!metadata.is_dir(), name, metadata));
        if entries.len() > MAX_FILE_ENTRIES {
            return response(413, "Content Too Large", "folder has too many entries");
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let files = entries
        .into_iter()
        .map(|(is_file, name, metadata)| {
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            let time = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or_else(|| "0".into(), |time| time.as_secs().to_string());
            serde_json::json!({
                "name": name,
                "path": path,
                "time": time,
                "dir": u8::from(!is_file),
            })
        })
        .collect::<Vec<_>>();
    let parent = if relative.is_empty() {
        ".".to_owned()
    } else {
        relative
            .rsplit_once('/')
            .map_or_else(String::new, |(parent, _)| parent.to_owned())
    };
    let del = u8::from(directory.join(".tvbox_folder").is_file());
    let body = serde_json::json!({
        "remote": remote,
        "del": del,
        "parent": parent,
        "files": files,
    });
    LocalResponse {
        status: 200,
        reason: "OK",
        headers: vec![
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("Cache-Control".into(), "no-store".into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
        body: body.to_string().into_bytes(),
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start > haystack.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| start + offset)
}

fn multipart_parts(request: &LocalRequest) -> Option<(String, Vec<(String, Vec<u8>)>)> {
    let content_type = request.header("content-type")?;
    let boundary = content_type.split(';').find_map(|part| {
        let part = part.trim();
        part.strip_prefix("boundary=")
            .map(|value| value.trim_matches('"').to_owned())
    })?;
    if boundary.is_empty() || boundary.len() > 128 || request.body.len() > MAX_UPLOAD_BYTES {
        return None;
    }
    let delimiter = format!("--{boundary}").into_bytes();
    if !request.body.starts_with(&delimiter) {
        return None;
    }
    let mut cursor = delimiter.len();
    let mut path = None;
    let mut files = Vec::new();
    loop {
        if request.body.get(cursor..cursor + 2) == Some(b"--") {
            break;
        }
        if request.body.get(cursor..cursor + 2) != Some(b"\r\n") {
            return None;
        }
        cursor += 2;
        let headers_end = find_bytes(&request.body, b"\r\n\r\n", cursor)?;
        let headers = std::str::from_utf8(&request.body[cursor..headers_end]).ok()?;
        let disposition = headers.lines().find_map(|line| {
            line.strip_prefix("Content-Disposition:")
                .or_else(|| line.strip_prefix("content-disposition:"))
        })?;
        let mut name = None;
        let mut filename = None;
        for attribute in disposition.split(';').map(str::trim) {
            if let Some(value) = attribute.strip_prefix("name=") {
                name = Some(value.trim_matches('"').to_owned());
            } else if let Some(value) = attribute.strip_prefix("filename=") {
                filename = Some(value.trim_matches('"').to_owned());
            }
        }
        let name = name?;
        cursor = headers_end + 4;
        let marker = format!("\r\n--{boundary}").into_bytes();
        let next = find_bytes(&request.body, &marker, cursor)?;
        let data = request.body[cursor..next].to_vec();
        cursor = next + marker.len();
        if let Some(filename) = filename {
            if !valid_file_name(&filename) || files.len() == MAX_UPLOAD_FILES {
                return None;
            }
            files.push((filename, data));
        } else if name == "path" {
            path = String::from_utf8(data)
                .ok()
                .map(|value| value.trim().to_owned());
        }
    }
    Some((path.unwrap_or_default(), files))
}

fn decode_legacy_push_url(path: &str) -> Option<String> {
    let encoded = path.strip_prefix("/push/")?;
    if encoded.is_empty() || encoded.len() > MAX_PUSH_PATH_BYTES {
        return None;
    }
    let bytes = if let Some(encoded) = encoded.strip_prefix("b64:") {
        if encoded.is_empty() || encoded.len() > MAX_PUSH_PATH_BYTES {
            return None;
        }
        let mut normalized = encoded.replace('-', "+").replace('_', "/");
        match normalized.len() % 4 {
            0 => {}
            2 => normalized.push_str("=="),
            3 => normalized.push('='),
            _ => return None,
        }
        STANDARD.decode(normalized).ok()?
    } else {
        let query = format!("value={encoded}");
        url::form_urlencoded::parse(query.as_bytes())
            .next()
            .map(|(_, value)| value.into_owned().into_bytes())?
    };
    if bytes.len() > MAX_PUSH_URL_BYTES {
        return None;
    }
    let value = String::from_utf8(bytes).ok()?;
    let value = value.trim();
    if value.is_empty()
        || value.len() > MAX_PUSH_URL_BYTES
        || tvbox_network::ValidatedUrl::new(value).is_err()
    {
        return None;
    }
    Some(value.to_owned())
}

fn plain_response(body: &str) -> LocalResponse {
    LocalResponse {
        status: 200,
        reason: "OK",
        headers: vec![
            ("Content-Type".into(), "text/plain; charset=utf-8".into()),
            ("Cache-Control".into(), "no-store".into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
        body: body.as_bytes().to_vec(),
    }
}

fn response(status: u16, reason: &'static str, message: &str) -> LocalResponse {
    LocalResponse {
        status,
        reason,
        headers: vec![
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("Cache-Control".into(), "no-store".into()),
        ],
        body: serde_json::json!({"error":message})
            .to_string()
            .into_bytes(),
    }
}
fn field_response(target: RemoteInputTarget, filled: bool, message: &'static str) -> LocalResponse {
    LocalResponse {
        status: 200,
        reason: "OK",
        headers: vec![
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("Cache-Control".into(), "no-store".into()),
        ],
        body: serde_json::json!({
            "success": true,
            "target": target.as_str(),
            "state": if filled { "filled" } else { "queued" },
            "updated": filled,
            "saved": false,
            "message": message,
        })
        .to_string()
        .into_bytes(),
    }
}
impl LocalHandler for ManagementBridge {
    fn handle(&self, request: &LocalRequest) -> LocalResponse {
        let path = request.path.split('?').next().unwrap_or(&request.path);
        if request.method == "GET" {
            let asset = match path {
                "/" | "/index.html" | "/api" | "/api/" | "/api/index.html" | "/api.html"
                | "/push.html" | "/all.html" => Some(("text/html; charset=utf-8", PAGE)),
                "/style.css" => Some(("text/css; charset=utf-8", STYLE)),
                "/ui.css" => Some(("text/css; charset=utf-8", UI_STYLE)),
                "/jquery.js" => Some(("application/javascript; charset=utf-8", JQUERY)),
                "/script.js" => Some(("application/javascript; charset=utf-8", PAGE_SCRIPT)),
                "/access.js" => Some(("application/javascript; charset=utf-8", ACCESS_SCRIPT)),
                _ => None,
            };
            if let Some((content_type, content)) = asset {
                return page_response(content_type, content);
            }
        }
        if path == "/proxy" && matches!(request.method.as_str(), "GET" | "HEAD") {
            let Some((_, query)) = request.path.split_once('?') else {
                return response(400, "Bad Request", "proxy params missing");
            };
            let mut fields = serde_json::Map::new();
            for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
                fields.insert(key.into_owned(), Value::String(value.into_owned()));
            }
            let proxy = self
                .0
                .proxy
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let Some(proxy) = proxy else {
                return response(503, "Service Unavailable", "proxy runtime unavailable");
            };
            let Some(code) = fields.get("access").and_then(Value::as_str) else {
                return response(403, "Forbidden", "proxy capability missing");
            };
            if !proxy.authorize(code) {
                return response(403, "Forbidden", "proxy capability rejected");
            };
            let source = fields
                .get("siteKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            fields.remove("access");
            return match proxy.execute(&source, Value::Object(fields)) {
                Ok(response) => response,
                Err(error) => response(502, "Bad Gateway", &error),
            };
        }
        if !self.allowed(request) {
            return response(403, "Forbidden", "access code or origin rejected");
        }
        if request.method == "GET" && path.starts_with("/file/") {
            return self.file_get(path);
        }
        if request.method == "GET" && path.starts_with("/push/") {
            let Some(url) = decode_legacy_push_url(path) else {
                return response(400, "Bad Request", "invalid push URL");
            };
            let accepted = self.enqueue(RemoteAction::Push {
                url,
                headers: serde_json::json!({}),
            });
            return if accepted.status == 200 {
                plain_response("ok")
            } else {
                accepted
            };
        }
        if request.method == "GET" && path == "/status" {
            let state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
            return LocalResponse::ok_json(serde_json::json!({"page":state.page,"status":state.status,"pending":state.inbox.len()}).to_string().into_bytes());
        }
        if request.method != "POST" {
            return response(405, "Method Not Allowed", "POST is required");
        }
        let body_limit = if path == "/action" {
            // JSON escapes need up to six bytes per UTF-16 unit. URL-encoded
            // UTF-8 can need nine. Both envelopes fit the 1 MiB HTTP body limit;
            // decoded text below still uses the original 64K UTF-16-unit bound.
            REMOTE_INPUT_MAX_BYTES * 3 + 1024
        } else if path == "/upload" || path == "/upload/chunk" {
            MAX_UPLOAD_BYTES
        } else {
            64 * 1024
        };
        if request.body.len() > body_limit {
            return response(413, "Content Too Large", "request body too large");
        }
        if path == "/upload" {
            return self.file_upload(request);
        }
        if path == "/upload/chunk" {
            return self.file_upload_chunk(request);
        }
        let params = if request
            .header("content-type")
            .is_some_and(|value| value.starts_with("application/json"))
        {
            match serde_json::from_slice::<Value>(&request.body) {
                Ok(Value::Object(fields)) => Value::Object(fields),
                _ => return response(400, "Bad Request", "invalid JSON object"),
            }
        } else {
            let mut fields = serde_json::Map::new();
            for (name, value) in url::form_urlencoded::parse(&request.body) {
                fields.insert(name.into_owned(), Value::String(value.into_owned()));
            }
            Value::Object(fields)
        };
        if path == "/unzip" || path == "/extract" {
            return self.file_extract_zip(&params);
        }
        if matches!(path, "/newFolder" | "/delFolder" | "/delFile") {
            return self.file_mutation(path, &params);
        }
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or("").trim();
        let uri =
            |value: &str| value.len() <= 8192 && tvbox_network::ValidatedUrl::new(value).is_ok();
        let operation = if path == "/action" {
            match text("do") {
                "search" => "/search",
                "push" => "/push",
                "api" => "/api",
                _ => path,
            }
        } else {
            path
        };
        match operation {
            "/action" => {
                if text("do") != "inputField" {
                    return response(400, "Bad Request", "unsupported action");
                }
                let Some(target) = params
                    .get("target")
                    .and_then(Value::as_str)
                    .and_then(RemoteInputTarget::parse)
                else {
                    return response(400, "Bad Request", "invalid input target");
                };
                let Some(raw) = params.get("value").and_then(Value::as_str) else {
                    return response(400, "Bad Request", "input value is required");
                };
                if remote_input_units(raw).is_none() {
                    return response(413, "Content Too Large", "input value too large");
                }
                let value = if target.is_address() {
                    raw.trim().to_owned()
                } else {
                    raw.to_owned()
                };
                // The bounded HTTP worker may wait briefly; it holds no state
                // mutex and never blocks the Android/UI owner.
                let filled = self
                    .put_input(target, value)
                    .wait(Duration::from_millis(500));
                field_response(
                    target,
                    filled,
                    if filled {
                        "已填入对应输入框，请在软件中手动确认保存"
                    } else {
                        "已发送，打开对应设置框填入后请手动确认保存"
                    },
                )
            }
            "/api" | "/config" => {
                // Presence, not nonemptiness, indicates a requested change.
                // An explicit empty value clears only that field.
                let field = |value: Option<&Value>| -> Result<Option<String>, ()> {
                    value
                        .map(|value| {
                            let value = value.as_str().ok_or(())?.trim();
                            if value.len() > 8192 || (!value.is_empty() && !uri(value)) {
                                return Err(());
                            }
                            Ok(value.to_owned())
                        })
                        .transpose()
                };
                let subscription_url =
                    match field(params.get("subscription_url").or_else(|| params.get("url"))) {
                        Ok(value) => value,
                        Err(()) => return response(400, "Bad Request", "invalid subscription URL"),
                    };
                let live_url = match field(params.get("live_url")) {
                    Ok(value) => value,
                    Err(()) => return response(400, "Bad Request", "invalid live URL"),
                };
                if subscription_url.is_none() && live_url.is_none() {
                    return response(400, "Bad Request", "at least one address field is required");
                }
                // Admit the pair as one data-only action; queue pressure cannot
                // silently accept just half, nor can two generations cancel it.
                self.enqueue(RemoteAction::Configure {
                    subscription_url,
                    live_url,
                })
            }
            "/search" => {
                let keyword = ["keyword", "wd", "word"]
                    .into_iter()
                    .map(text)
                    .find(|value| !value.is_empty())
                    .unwrap_or("");
                if keyword.is_empty() || keyword.len() > 512 {
                    return response(400, "Bad Request", "invalid search keyword");
                }
                self.enqueue(RemoteAction::Search(keyword.into()))
            }
            "/push" | "/play" => {
                let url = text("url");
                if !uri(url) {
                    return response(400, "Bad Request", "invalid media URL");
                }
                let headers = params
                    .get("headers")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                if !headers.is_object() {
                    return response(400, "Bad Request", "headers must be an object");
                }
                self.enqueue(RemoteAction::Push {
                    url: url.into(),
                    headers,
                })
            }
            "/control" => {
                if let Some(code) = params.get("key").and_then(|value| {
                    value
                        .as_i64()
                        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                }) {
                    if !matches!(code, 4 | 19..=23 | 66 | 67) {
                        return response(400, "Bad Request", "invalid remote key");
                    }
                    return self.enqueue(RemoteAction::Key(code as i32));
                }
                let action = match text("action") {
                    "pause" => RemoteAction::Media(MediaAction::Pause),
                    "resume" => RemoteAction::Media(MediaAction::Resume),
                    "stop" => RemoteAction::Media(MediaAction::Stop),
                    "seek_start" => RemoteAction::Media(MediaAction::SeekStart),
                    "seek_end" => RemoteAction::Media(MediaAction::SeekEnd),
                    "home" => RemoteAction::Open(Page::Home),
                    "settings" => RemoteAction::Open(Page::Settings),
                    _ => return response(400, "Bad Request", "invalid control action"),
                };
                self.enqueue(action)
            }
            _ => LocalResponse::not_found(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tvbox_network::LocalHandler;

    const INPUT_TARGETS: [RemoteInputTarget; REMOTE_DRAFTS] = [
        RemoteInputTarget::Config,
        RemoteInputTarget::Live,
        RemoteInputTarget::WebDavUrl,
        RemoteInputTarget::WebDavUsername,
        RemoteInputTarget::WebDavPassword,
    ];

    fn bridge() -> (ManagementBridge, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let bridge = ManagementBridge::new(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }))
        .unwrap();
        (bridge, wakes)
    }

    fn action_request(code: &str, fields: Value) -> LocalRequest {
        let mut request = config_request(code, fields);
        request.path = "/action".into();
        request
    }

    fn input_request(code: &str, target: &str, value: &str) -> LocalRequest {
        action_request(
            code,
            serde_json::json!({
                "do": "inputField",
                "target": target,
                "value": value,
            }),
        )
    }

    fn form_request(mut request: LocalRequest, fields: &[(&str, &str)]) -> LocalRequest {
        request
            .headers
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .unwrap()
            .1 = "application/x-www-form-urlencoded; charset=UTF-8".into();
        request.body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().copied())
            .finish()
            .into_bytes();
        request
    }

    fn response_header<'a>(response: &'a LocalResponse, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn assert_error(response: LocalResponse, status: u16, error: &str) {
        assert_eq!(response.status, status);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            serde_json::json!({"error": error})
        );
        assert_eq!(
            response_header(&response, "cache-control"),
            Some("no-store")
        );
    }

    fn assert_accepted(response: LocalResponse) {
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            serde_json::json!({"accepted": true})
        );
        assert_eq!(
            response_header(&response, "content-type"),
            Some("application/json; charset=utf-8")
        );
    }

    // Exercise the HTTP handler and its exact receipt without paying the queued
    // timeout for every boundary case. The editor is still only a component.
    fn assert_input_applied(
        target: RemoteInputTarget,
        expected: &str,
        request: impl FnOnce(&str) -> LocalRequest,
    ) {
        let (wake, awakened) = std::sync::mpsc::sync_channel(8);
        let bridge = ManagementBridge::new(Arc::new(move || {
            let _ = wake.try_send(());
        }))
        .unwrap();
        bridge.set_active_input(Some(target));
        awakened.try_recv().unwrap();
        let kind = match target {
            RemoteInputTarget::Config => crate::ui::InputKind::Subscription,
            RemoteInputTarget::Live => crate::ui::InputKind::LiveUrl,
            RemoteInputTarget::WebDavUrl => crate::ui::InputKind::WebDavBase,
            RemoteInputTarget::WebDavUsername => crate::ui::InputKind::WebDavUser,
            RemoteInputTarget::WebDavPassword => crate::ui::InputKind::WebDavPassword,
        };
        let mut editor = crate::ui::UiController::new();
        editor.begin_input(kind);
        let (_, code) = bridge.credentials();
        let request = request(&code);
        let handler = bridge.clone();
        let response = std::thread::scope(|scope| {
            let response = scope.spawn(move || handler.handle(&request));
            awakened.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(bridge.take_input(target).unwrap().apply(|value| {
                assert_eq!(value, expected);
                editor.fill_input(kind, value)
            }));
            response.join().unwrap()
        });
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["success"], true);
        assert_eq!(body["target"], target.as_str());
        assert_eq!(body["state"], "filled");
        assert_eq!(body["updated"], true);
        assert_eq!(body["saved"], false);
        assert_eq!(
            response_header(&response, "cache-control"),
            Some("no-store")
        );
        assert!(bridge.try_action().is_none());
        assert!(bridge.0.state.lock().unwrap().drafts.is_empty());
        assert_eq!(editor.input_kind(), Some(kind));
        assert!(editor.editing());
        // Only this explicit test-side commit produces an action; the request
        // above must leave the editor open and must not save or submit it.
        let committed = match editor.commit_text().unwrap() {
            crate::ui::Action::Subscription(value)
            | crate::ui::Action::LiveUrl(value)
            | crate::ui::Action::WebDavSetting { value, .. } => value,
            _ => panic!("unexpected input action"),
        };
        assert_eq!(committed, expected);
    }

    #[test]
    fn response_reports_filled_only_after_the_editor_applies_that_draft() {
        let (wake, awakened) = std::sync::mpsc::sync_channel(8);
        let bridge = ManagementBridge::new(Arc::new(move || {
            let _ = wake.try_send(());
        }))
        .unwrap();
        bridge.set_active_input(Some(RemoteInputTarget::WebDavUsername));
        let _ = awakened.try_recv();
        let mut editor = crate::ui::UiController::new();
        editor.begin_input(crate::ui::InputKind::WebDavUser);
        let (_, code) = bridge.credentials();
        let request = input_request(&code, "webdav_username", "  tv-user  ");
        let handler = bridge.clone();
        std::thread::scope(|scope| {
            let response = scope.spawn(move || handler.handle(&request));
            awakened.recv_timeout(Duration::from_secs(2)).unwrap();
            let draft = bridge
                .take_input(RemoteInputTarget::WebDavUsername)
                .unwrap();
            assert!(draft.apply(|value| editor.fill_input(crate::ui::InputKind::WebDavUser, value)));
            let response = response.join().unwrap();
            assert_eq!(response.status, 200);
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["state"], "filled");
            assert_eq!(body["saved"], false);
            assert!(bridge.try_action().is_none());
            assert!(editor.editing());
            assert!(
                matches!(editor.commit_text(), Some(crate::ui::Action::WebDavSetting { field, value }) if field == "username" && value == "  tv-user  ")
            );
        });
    }

    #[test]
    fn an_open_editor_without_an_application_ack_reports_queued() {
        let (bridge, _) = bridge();
        bridge.set_active_input(Some(RemoteInputTarget::Config));
        let (_, code) = bridge.credentials();
        let response = bridge.handle(&input_request(&code, "config", ""));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["state"], "queued");
        assert_eq!(body["updated"], false);
        assert_eq!(body["saved"], false);
        let draft = bridge.take_input(RemoteInputTarget::Config).unwrap();
        assert!(draft.apply(|value| value.is_empty()));
    }

    #[test]
    fn draft_targets_preserve_spaces_empty_values_and_unrelated_queue_entries() {
        let (bridge, _) = bridge();
        let config = bridge.put_input(RemoteInputTarget::Config, String::new());
        let live = bridge.put_input(RemoteInputTarget::Live, "https://example.test/live".into());
        let password = bridge.put_input(RemoteInputTarget::WebDavPassword, "  pass word  ".into());
        assert!(bridge.take_input(RemoteInputTarget::Config).is_none());
        bridge.set_active_input(Some(RemoteInputTarget::WebDavPassword));
        assert!(bridge.take_input(RemoteInputTarget::Live).is_none());
        assert!(bridge
            .take_input(RemoteInputTarget::WebDavPassword)
            .unwrap()
            .apply(|value| {
                assert_eq!(value, "  pass word  ");
                true
            }));
        assert!(password.wait(Duration::ZERO));
        assert!(!config.wait(Duration::ZERO));
        assert!(!live.wait(Duration::ZERO));
        bridge.set_active_input(Some(RemoteInputTarget::Config));
        assert!(bridge
            .take_input(RemoteInputTarget::Config)
            .unwrap()
            .apply(|value| value.is_empty()));
        assert!(config.wait(Duration::ZERO));
    }

    #[test]
    fn replacement_ack_is_not_mistaken_for_the_new_value_and_wakes_are_bounded() {
        let (bridge, wakes) = bridge();
        bridge.set_active_input(Some(RemoteInputTarget::Config));
        let before = wakes.load(Ordering::Relaxed);
        let first = bridge.put_input(RemoteInputTarget::Config, "first".into());
        let second = bridge.put_input(RemoteInputTarget::Config, "second".into());
        assert!(!first.wait(Duration::ZERO));
        assert!(bridge
            .take_input(RemoteInputTarget::Config)
            .unwrap()
            .apply(|value| {
                assert_eq!(value, "second");
                true
            }));
        assert!(second.wait(Duration::ZERO));
        bridge.set_active_input(Some(RemoteInputTarget::Config));
        assert_eq!(wakes.load(Ordering::Relaxed), before + 2);
        bridge.set_active_input(None);
        bridge.put_input(RemoteInputTarget::Config, "later".into());
        assert!(bridge.take_input(RemoteInputTarget::Config).is_none());
    }

    #[test]
    fn multiple_active_fields_are_a_bounded_order_independent_set() {
        let (bridge, wakes) = bridge();
        bridge.set_active_inputs(&[
            RemoteInputTarget::WebDavUrl,
            RemoteInputTarget::WebDavUsername,
            RemoteInputTarget::WebDavPassword,
        ]);
        let before = wakes.load(Ordering::Relaxed);
        for _ in 0..100 {
            bridge.set_active_inputs(&[
                RemoteInputTarget::WebDavPassword,
                RemoteInputTarget::WebDavUrl,
                RemoteInputTarget::WebDavUsername,
                RemoteInputTarget::WebDavPassword,
            ]);
        }
        assert_eq!(wakes.load(Ordering::Relaxed), before);
        assert_eq!(bridge.0.state.lock().unwrap().active_inputs.count_ones(), 3);
        let config = bridge.put_input(RemoteInputTarget::Config, "unrelated".into());
        assert!(bridge.take_input(RemoteInputTarget::Config).is_none());
        for (target, value) in [
            (RemoteInputTarget::WebDavUrl, "https://example.test"),
            (RemoteInputTarget::WebDavUsername, " username "),
            (RemoteInputTarget::WebDavPassword, " password "),
        ] {
            let receipt = bridge.put_input(target, value.into());
            assert!(!receipt.wait(Duration::ZERO));
            assert!(bridge
                .take_input(target)
                .unwrap()
                .apply(|draft| draft == value));
            assert!(receipt.wait(Duration::ZERO));
        }
        assert!(!config.wait(Duration::ZERO));
        assert!(bridge.try_action().is_none());
        bridge.set_active_input(None);
        let inactive = bridge.put_input(RemoteInputTarget::WebDavPassword, "later".into());
        assert!(bridge
            .take_input(RemoteInputTarget::WebDavPassword)
            .is_none());
        assert!(!inactive.wait(Duration::ZERO));
    }

    #[test]
    fn simultaneous_modal_drafts_only_acknowledge_their_own_application() {
        let (bridge, _) = bridge();
        let mut ui = crate::ui::UiController::new();
        assert!(ui.open_form(crate::ui_form::FormConfig {
            kind: crate::ui_form::FormKind::Subscription,
            active: 0,
            values: vec![String::new(), String::new()]
        }));
        bridge.set_active_inputs(&[RemoteInputTarget::Config, RemoteInputTarget::Live]);
        let config = bridge.put_input(
            RemoteInputTarget::Config,
            "https://example.test/config".into(),
        );
        let live = bridge.put_input(RemoteInputTarget::Live, "https://example.test/live".into());
        assert!(bridge
            .take_input(RemoteInputTarget::Live)
            .unwrap()
            .apply(|value| ui.fill_input(crate::ui::InputKind::LiveUrl, value)));
        assert!(live.wait(Duration::ZERO));
        assert!(!config.wait(Duration::ZERO));
        assert!(bridge
            .take_input(RemoteInputTarget::Config)
            .unwrap()
            .apply(|value| ui.fill_input(crate::ui::InputKind::Subscription, value)));
        assert!(config.wait(Duration::ZERO));
        assert!(!ui.editing());
        assert_eq!(ui.remote_input_kinds().len(), 2);
        assert!(bridge.try_action().is_none());
        let generation = ui.generation();
        let stale = bridge.put_input(RemoteInputTarget::Config, "stale".into());
        let draft = bridge.take_input(RemoteInputTarget::Config).unwrap();
        assert!(ui.back());
        assert!(!draft.apply(|value| ui.generation() == generation
            && ui.fill_input(crate::ui::InputKind::Subscription, value)));
        assert!(!stale.wait(Duration::ZERO));
    }

    fn config_request(code: &str, fields: Value) -> LocalRequest {
        LocalRequest {
            method: "POST".into(),
            path: "/config".into(),
            headers: vec![
                ("X-TVBox-Code".into(), code.into()),
                ("Content-Type".into(), "application/json".into()),
            ],
            body: serde_json::to_vec(&fields).unwrap(),
        }
    }

    #[test]
    fn both_configuration_fields_are_admitted_as_one_action_and_empty_means_clear() {
        let (bridge, _) = bridge();
        let (_, code) = bridge.credentials();
        let response = bridge.handle(&config_request(
            &code,
            serde_json::json!({
                "subscription_url": " https://example.test/config.json ", "live_url": ""
            }),
        ));
        assert_eq!(response.status, 200);
        assert!(
            matches!(bridge.try_action(), Some(RemoteAction::Configure { subscription_url: Some(url), live_url: Some(live) }) if url == "https://example.test/config.json" && live.is_empty())
        );
        assert!(bridge.try_action().is_none());
        let response = bridge.handle(&config_request(&code, serde_json::json!({"url": ""})));
        assert_eq!(response.status, 200);
        assert!(
            matches!(bridge.try_action(), Some(RemoteAction::Configure { subscription_url: Some(url), live_url: None }) if url.is_empty())
        );
    }

    #[test]
    fn invalid_pair_and_full_queue_never_accept_half_a_configuration() {
        let (bridge, _) = bridge();
        let (_, code) = bridge.credentials();
        let pair = serde_json::json!({"url":"https://example.test/config", "live_url":"https://example.test/live"});
        let response = bridge.handle(&config_request(
            &code,
            serde_json::json!({"url":"https://example.test/config", "live_url":"invalid"}),
        ));
        assert_eq!(response.status, 400);
        assert!(bridge.try_action().is_none());
        for _ in 0..INBOX_CAPACITY - 1 {
            assert_eq!(bridge.enqueue(RemoteAction::Key(4)).status, 200);
        }
        assert_eq!(
            bridge.handle(&config_request(&code, pair.clone())).status,
            200
        );
        assert_eq!(bridge.handle(&config_request(&code, pair)).status, 503);
        let actions = std::iter::from_fn(|| bridge.try_action()).collect::<Vec<_>>();
        assert_eq!(actions.len(), INBOX_CAPACITY);
        assert_eq!(
            actions
                .iter()
                .filter(|action| matches!(action, RemoteAction::Configure { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn all_five_drafts_remain_independent_and_apply_only_to_the_visible_target() {
        let (bridge, _) = bridge();
        let fields = [
            (
                RemoteInputTarget::Config,
                crate::ui::InputKind::Subscription,
            ),
            (RemoteInputTarget::Live, crate::ui::InputKind::LiveUrl),
            (
                RemoteInputTarget::WebDavUrl,
                crate::ui::InputKind::WebDavBase,
            ),
            (
                RemoteInputTarget::WebDavUsername,
                crate::ui::InputKind::WebDavUser,
            ),
            (
                RemoteInputTarget::WebDavPassword,
                crate::ui::InputKind::WebDavPassword,
            ),
        ];
        let receipts = fields.map(|(target, _)| bridge.put_input(target, target.as_str().into()));
        assert_eq!(bridge.0.state.lock().unwrap().drafts.len(), REMOTE_DRAFTS);
        for (index, (target, kind)) in fields.into_iter().enumerate() {
            let mut editor = crate::ui::UiController::new();
            editor.begin_input(kind);
            bridge.set_active_input(Some(target));
            assert!(bridge
                .take_input(target)
                .unwrap()
                .apply(|value| editor.fill_input(kind, value)));
            assert!(receipts[index].wait(Duration::ZERO));
            assert!(editor.editing());
        }
        assert!(bridge.0.state.lock().unwrap().drafts.is_empty());
        assert!(bridge.try_action().is_none());
    }

    #[test]
    fn config_presence_and_type_validation_preserve_independent_clear_semantics() {
        let (bridge, _) = bridge();
        let (_, code) = bridge.credentials();
        let request = config_request(
            &code,
            serde_json::json!({"subscription_url":"", "url":"https://example.test/ignored"}),
        );
        assert_eq!(bridge.handle(&request).status, 200);
        assert!(
            matches!(bridge.try_action(), Some(RemoteAction::Configure { subscription_url:Some(url), live_url:None }) if url.is_empty())
        );
        let request = config_request(&code, serde_json::json!({"live_url":""}));
        assert_eq!(bridge.handle(&request).status, 200);
        assert!(
            matches!(bridge.try_action(), Some(RemoteAction::Configure { subscription_url:None, live_url:Some(url) }) if url.is_empty())
        );
        for fields in [
            serde_json::json!({}),
            serde_json::json!({"url":null}),
            serde_json::json!({"live_url":17}),
        ] {
            assert_eq!(bridge.handle(&config_request(&code, fields)).status, 400);
            assert!(bridge.try_action().is_none());
        }
    }

    #[test]
    fn utf16_budget_counts_bmp_supplementary_and_combining_characters() {
        assert_eq!(REMOTE_INPUT_MAX_UNITS, 65536);
        for (value, units) in [
            ("", 0),
            ("ASCII", 5),
            ("汉字Ω", 3),
            ("\u{1f3ac}", 2),
            ("e\u{301}", 2),
            ("汉\u{1f3ac}e\u{301}", 5),
        ] {
            assert_eq!(remote_input_units(value), Some(units));
        }
        for (value, units) in [
            ("a".repeat(65536), 65536),
            ("汉".repeat(65536), 65536),
            ("\u{1f3ac}".repeat(32768), 65536),
            (format!("{}a", "\u{1f3ac}".repeat(32767)), 65535),
        ] {
            assert_eq!(remote_input_units(&value), Some(units));
        }
        for value in [
            "a".repeat(65537),
            "汉".repeat(65537),
            "\u{1f3ac}".repeat(32769),
            format!("{}a", "\u{1f3ac}".repeat(32768)),
        ] {
            assert!(remote_input_units(&value).is_none());
        }
    }

    #[test]
    fn all_five_http_fields_keep_unicode_spaces_and_empty_values_as_unsaved_drafts() {
        for target in INPUT_TARGETS {
            for raw in ["  汉字Ω e\u{301} \u{1f3ac} +&=%  ", ""] {
                let expected = if target.is_address() { raw.trim() } else { raw };
                assert_input_applied(target, expected, |code| {
                    input_request(code, target.as_str(), raw)
                });
            }
        }
    }

    #[test]
    fn all_five_http_fields_accept_exactly_65536_utf16_units_without_truncation() {
        for value in [
            "a".repeat(65536),
            "汉".repeat(65536),
            "\u{1f3ac}".repeat(32768),
        ] {
            for target in INPUT_TARGETS {
                assert_input_applied(target, &value, |code| {
                    input_request(code, target.as_str(), &value)
                });
            }
        }
    }

    #[test]
    fn oversized_http_drafts_are_rejected_before_trimming_or_replacing_existing_values() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        let receipts = INPUT_TARGETS.map(|target| bridge.put_input(target, "previous".into()));
        let before = wakes.load(Ordering::Relaxed);
        for value in [
            "a".repeat(65537),
            "汉".repeat(65537),
            format!("{}a", "\u{1f3ac}".repeat(32768)),
            "\u{1f3ac}".repeat(32769),
            format!(" {} ", "a".repeat(65536)),
        ] {
            for target in INPUT_TARGETS {
                assert_error(
                    bridge.handle(&input_request(&code, target.as_str(), &value)),
                    413,
                    "input value too large",
                );
            }
        }
        assert_eq!(wakes.load(Ordering::Relaxed), before);
        assert_eq!(bridge.0.state.lock().unwrap().drafts.len(), REMOTE_DRAFTS);
        assert!(bridge.try_action().is_none());
        for (target, receipt) in INPUT_TARGETS.into_iter().zip(receipts) {
            bridge.set_active_input(Some(target));
            assert!(bridge
                .take_input(target)
                .unwrap()
                .apply(|value| value == "previous"));
            assert!(receipt.wait(Duration::ZERO));
        }
    }

    #[test]
    fn form_and_escaped_json_envelopes_allow_the_decoded_utf16_limit() {
        for target in INPUT_TARGETS {
            let value = "  汉字 e\u{301} \u{1f3ac} +&=%  ";
            let expected = if target.is_address() {
                value.trim()
            } else {
                value
            };
            assert_input_applied(target, expected, |code| {
                form_request(
                    input_request(code, target.as_str(), value),
                    &[
                        ("do", "inputField"),
                        ("target", target.as_str()),
                        ("value", value),
                    ],
                )
            });
        }
        for value in ["汉".repeat(65536), "\u{1f3ac}".repeat(32768)] {
            assert_input_applied(RemoteInputTarget::Config, &value, |code| {
                let request = form_request(
                    input_request(code, "config", &value),
                    &[
                        ("do", "inputField"),
                        ("target", "config"),
                        ("value", &value),
                    ],
                );
                assert!(request.body.len() > 64 * 1024);
                assert!(request.body.len() < 1024 * 1024);
                request
            });
        }
        for (escaped, value) in [
            ("\\u6c49".repeat(65536), "汉".repeat(65536)),
            ("\\ud83c\\udfac".repeat(32768), "\u{1f3ac}".repeat(32768)),
        ] {
            assert_input_applied(RemoteInputTarget::WebDavPassword, &value, |code| {
                let mut request = input_request(code, "webdav_password", "");
                request.body = format!(
                    r#"{{"do":"inputField","target":"webdav_password","value":"{escaped}"}}"#
                )
                .into_bytes();
                assert!(request.body.len() > 64 * 1024);
                assert!(request.body.len() < 1024 * 1024);
                request
            });
        }
    }

    #[test]
    fn form_decoded_overflow_and_body_envelope_overflow_are_distinct_and_have_no_side_effects() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        for value in [
            "a".repeat(65537),
            "汉".repeat(65537),
            format!("{}a", "\u{1f3ac}".repeat(32768)),
        ] {
            for target in INPUT_TARGETS {
                let request = form_request(
                    input_request(&code, target.as_str(), &value),
                    &[
                        ("do", "inputField"),
                        ("target", target.as_str()),
                        ("value", &value),
                    ],
                );
                assert_error(bridge.handle(&request), 413, "input value too large");
            }
        }
        let mut request = input_request(&code, "config", "");
        request.body.resize(REMOTE_INPUT_MAX_BYTES * 3 + 1025, b' ');
        assert_error(bridge.handle(&request), 413, "request body too large");
        let mut request = action_request(&code, serde_json::json!({"do":"search", "word":"ok"}));
        request.path = "/search".into();
        request.body.resize(64 * 1024 + 1, b' ');
        assert_error(bridge.handle(&request), 413, "request body too large");
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert!(bridge.0.state.lock().unwrap().drafts.is_empty());
        assert!(bridge.try_action().is_none());
    }

    #[test]
    fn legacy_get_push_accepts_percent_and_b64_urls_with_bounded_plain_ok() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        let requests = [
            (
                "/push/https%3A%2F%2Fexample.test%2Fvideo%3Fpart%3D1",
                "https://example.test/video?part=1",
            ),
            (
                "/push/b64:aHR0cHM6Ly9leGFtcGxlLnRlc3QvdmlkZW8",
                "https://example.test/video",
            ),
        ];
        for (path, expected) in requests {
            let response = bridge.handle(&LocalRequest {
                method: "GET".into(),
                path: path.into(),
                headers: vec![("X-TVBox-Code".into(), code.clone())],
                body: Vec::new(),
            });
            assert_eq!(response.status, 200);
            assert_eq!(response.body, b"ok");
            assert_eq!(
                response_header(&response, "content-type"),
                Some("text/plain; charset=utf-8")
            );
            assert!(matches!(
                bridge.try_action(),
                Some(RemoteAction::Push { url, headers })
                    if url == expected && headers == serde_json::json!({})
            ));
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn legacy_get_push_rejects_invalid_or_unauthorized_payload_without_echoing_it() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        for (path, expected) in [
            ("/push/b64:not-valid*", "invalid push URL"),
            ("/push/https%3A%2F%2F", "invalid push URL"),
        ] {
            let response = bridge.handle(&LocalRequest {
                method: "GET".into(),
                path: path.into(),
                headers: vec![("X-TVBox-Code".into(), code.clone())],
                body: Vec::new(),
            });
            assert_error(response, 400, expected);
        }
        let response = bridge.handle(&LocalRequest {
            method: "GET".into(),
            path: "/push/https%3A%2F%2Fexample.test%2Fprivate".into(),
            headers: Vec::new(),
            body: Vec::new(),
        });
        assert_error(response, 403, "access code or origin rejected");
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert!(bridge.try_action().is_none());
    }

    #[test]
    fn legacy_get_push_decoded_url_budget_is_bounded() {
        let (bridge, _) = bridge();
        let (_, code) = bridge.credentials();
        let oversized = format!("/push/{}", "x".repeat(MAX_PUSH_PATH_BYTES + 1));
        let response = bridge.handle(&LocalRequest {
            method: "GET".into(),
            path: oversized,
            headers: vec![("X-TVBox-Code".into(), code)],
            body: Vec::new(),
        });
        assert_error(response, 400, "invalid push URL");
        assert!(bridge.try_action().is_none());
    }

    #[test]
    fn file_manager_lists_root_relative_entries_and_hides_internal_files() {
        let (bridge, wakes) = bridge();
        let root = std::env::temp_dir().join(format!(
            "tvbox-file-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("folder")).unwrap();
        fs::write(root.join("visible.txt"), b"hello").unwrap();
        fs::write(root.join(".hidden"), b"secret").unwrap();
        assert!(bridge.set_file_root(&root));
        let (_, code) = bridge.credentials();
        let response = bridge.handle(&LocalRequest {
            method: "GET".into(),
            path: "/file/".into(),
            headers: vec![("X-TVBox-Code".into(), code)],
            body: Vec::new(),
        });
        assert_eq!(response.status, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["parent"], ".");
        assert_eq!(body["del"], 0);
        assert_eq!(body["files"][0]["name"], "folder");
        assert_eq!(body["files"][0]["dir"], 1);
        assert_eq!(body["files"][1]["name"], "visible.txt");
        assert!(body["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| { entry["name"] != ".hidden" }));
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_manager_mutations_are_contained_and_mark_created_folders() {
        let (bridge, _) = bridge();
        let root = std::env::temp_dir().join(format!(
            "tvbox-file-mutation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("keep.txt"), b"keep").unwrap();
        assert!(bridge.set_file_root(&root));
        let (_, code) = bridge.credentials();
        let post = |path: &str, fields: Value| {
            bridge.handle(&LocalRequest {
                method: "POST".into(),
                path: path.into(),
                headers: vec![
                    ("X-TVBox-Code".into(), code.clone()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: serde_json::to_vec(&fields).unwrap(),
            })
        };
        assert_eq!(
            post("/newFolder", serde_json::json!({"path":"", "name":"new"})).body,
            b"ok"
        );
        assert!(root.join("new/.tvbox_folder").is_file());
        assert_eq!(
            post("/delFile", serde_json::json!({"path":"keep.txt"})).body,
            b"ok"
        );
        assert!(!root.join("keep.txt").exists());
        assert_eq!(
            post("/delFolder", serde_json::json!({"path":"new"})).body,
            b"ok"
        );
        assert!(!root.join("new").exists());
        let traversal = post("/delFile", serde_json::json!({"path":"../outside"}));
        assert_eq!(traversal.status, 200);
        assert!(root.parent().unwrap().join("outside").exists() == false);
        let root_delete = post("/delFolder", serde_json::json!({"path":""}));
        assert_eq!(root_delete.status, 400);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_manager_reads_files_with_a_bounded_binary_response_and_rejects_traversal() {
        let (bridge, _) = bridge();
        let root = std::env::temp_dir().join(format!(
            "tvbox-file-read-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("clip.bin"), [1u8, 2, 3]).unwrap();
        assert!(bridge.set_file_root(&root));
        let (_, code) = bridge.credentials();
        let request = |path: &str| LocalRequest {
            method: "GET".into(),
            path: path.into(),
            headers: vec![("X-TVBox-Code".into(), code.clone())],
            body: Vec::new(),
        };
        let response = bridge.handle(&request("/file/clip.bin"));
        assert_eq!(response.status, 200);
        assert_eq!(response.body, [1u8, 2, 3]);
        assert_eq!(
            response_header(&response, "content-type"),
            Some("application/octet-stream")
        );
        assert_eq!(bridge.handle(&request("/file/%2E%2E/clip.bin")).status, 404);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_manager_uploads_bounded_multipart_parts_atomically() {
        let (bridge, _) = bridge();
        let root = std::env::temp_dir().join(format!(
            "tvbox-file-upload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("inbox")).unwrap();
        assert!(bridge.set_file_root(&root));
        let (_, code) = bridge.credentials();
        let boundary = "tvbox-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\ninbox\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"files-0\"; filename=\"clip.txt\"\r\nContent-Type: application/octet-stream\r\n\r\nhello\r\n--{boundary}--\r\n"
        )
        .into_bytes();
        let request = LocalRequest {
            method: "POST".into(),
            path: "/upload".into(),
            headers: vec![
                ("X-TVBox-Code".into(), code.clone()),
                (
                    "Content-Type".into(),
                    format!("multipart/form-data; boundary={boundary}"),
                ),
            ],
            body,
        };
        assert!(multipart_parts(&request).is_some());
        let response = bridge.handle(&request);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"ok");
        assert_eq!(fs::read(root.join("inbox/clip.txt")).unwrap(), b"hello");
        let traversal = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"files-0\"; filename=\"../escape\"\r\n\r\nnope\r\n--{boundary}--\r\n"
        )
        .into_bytes();
        let response = bridge.handle(&LocalRequest {
            method: "POST".into(),
            path: "/upload".into(),
            headers: vec![
                ("X-TVBox-Code".into(), code),
                (
                    "Content-Type".into(),
                    format!("multipart/form-data; boundary={boundary}"),
                ),
            ],
            body: traversal,
        });
        assert_eq!(response.status, 400);
        assert!(!root.parent().unwrap().join("escape").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_manager_supports_resumable_chunk_upload_with_atomic_finalization() {
        let (bridge, _) = bridge();
        let root = std::env::temp_dir().join(format!(
            "tvbox-file-chunk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("inbox")).unwrap();
        assert!(bridge.set_file_root(&root));
        let (_, code) = bridge.credentials();
        let request = |offset: u64, body: &[u8], final_chunk: bool| {
            bridge.handle(&LocalRequest {
                method: "POST".into(),
                path: "/upload/chunk?path=inbox".into(),
                headers: vec![
                    ("X-TVBox-Code".into(), code.clone()),
                    ("X-Upload-Id".into(), "fixture-1".into()),
                    ("X-Upload-Name".into(), "clip.bin".into()),
                    ("X-Upload-Offset".into(), offset.to_string()),
                    ("X-Upload-Total".into(), "11".into()),
                    (
                        "X-Upload-Final".into(),
                        if final_chunk { "1" } else { "0" }.into(),
                    ),
                ],
                body: body.to_vec(),
            })
        };
        assert_eq!(request(0, b"hello ", false).body, b"6");
        assert_eq!(request(0, b"wrong", false).status, 409);
        assert_eq!(request(6, b"world", true).body, b"complete");
        assert_eq!(
            fs::read(root.join("inbox/clip.bin")).unwrap(),
            b"hello world"
        );
        assert!(!root.join("inbox/.tvbox-chunk-fixture-1-clip.bin").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn file_manager_extracts_stored_zip_and_rejects_traversal() {
        fn stored_zip(name: &[u8], body: &[u8]) -> Vec<u8> {
            let crc = crc32(body);
            let mut out = Vec::new();
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(body);
            let offset = 0u32;
            out.extend_from_slice(b"PK\x01\x02");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(name);
            let central_size = (46 + name.len()) as u32;
            out.extend_from_slice(b"PK\x05\x06");
            out.extend_from_slice(&[0; 4]);
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&central_size.to_le_bytes());
            out.extend_from_slice(&((30 + name.len() + body.len()) as u32).to_le_bytes());
            out.extend_from_slice(&[0; 2]);
            out
        }
        let (bridge, _) = bridge();
        let root = std::env::temp_dir().join(format!("tvbox-zip-{}", std::process::id()));
        fs::create_dir_all(root.join("out")).unwrap();
        fs::write(
            root.join("ok.zip"),
            stored_zip(b"nested/file.txt", b"hello"),
        )
        .unwrap();
        fs::write(root.join("bad.zip"), stored_zip(b"../escape.txt", b"nope")).unwrap();
        assert!(bridge.set_file_root(&root));
        let (_, code) = bridge.credentials();
        let post = |archive: &str| {
            bridge.handle(&LocalRequest {
                method: "POST".into(),
                path: "/unzip".into(),
                headers: vec![
                    ("X-TVBox-Code".into(), code.clone()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: serde_json::to_vec(&serde_json::json!({"archive": archive, "path": "out"}))
                    .unwrap(),
            })
        };
        assert_eq!(post("ok.zip").status, 200);
        assert_eq!(
            fs::read(root.join("out/nested/file.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(post("bad.zip").status, 400);
        assert!(!root.parent().unwrap().join("escape.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn original_resource_get_aliases_serve_exact_assets_with_security_headers_without_auth() {
        let (bridge, wakes) = bridge();
        let mut assets = [
            "/",
            "/index.html",
            "/api",
            "/api/",
            "/api/index.html",
            "/api.html",
            "/push.html",
            "/all.html",
        ]
        .map(|path| (path, "text/html; charset=utf-8", PAGE))
        .to_vec();
        assets.extend([
            ("/style.css", "text/css; charset=utf-8", STYLE),
            ("/ui.css", "text/css; charset=utf-8", UI_STYLE),
            (
                "/jquery.js",
                "application/javascript; charset=utf-8",
                JQUERY,
            ),
            (
                "/script.js",
                "application/javascript; charset=utf-8",
                PAGE_SCRIPT,
            ),
            (
                "/access.js",
                "application/javascript; charset=utf-8",
                ACCESS_SCRIPT,
            ),
        ]);
        for (path, content_type, content) in assets {
            assert!(!content.is_empty());
            for suffix in ["", "?cache=1"] {
                let response = bridge.handle(&LocalRequest {
                    method: "GET".into(),
                    path: format!("{path}{suffix}"),
                    headers: Vec::new(),
                    body: Vec::new(),
                });
                assert_eq!(response.status, 200, "{path}{suffix}");
                assert_eq!(response.reason, "OK");
                assert_eq!(response.body.as_slice(), content.as_bytes());
                for (header, expected) in [
                    ("content-type", content_type),
                    ("cache-control", "no-store"),
                    ("x-content-type-options", "nosniff"),
                    ("referrer-policy", "no-referrer"),
                    ("content-security-policy", "default-src 'none'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
                ] {
                    assert_eq!(response_header(&response, header), Some(expected), "{path}: {header}");
                }
                assert!(response_header(&response, "access-control-allow-origin").is_none());
                assert!(response_header(&response, "set-cookie").is_none());
            }
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert!(bridge.0.state.lock().unwrap().drafts.is_empty());
        assert!(bridge.try_action().is_none());
    }

    #[test]
    fn legacy_action_search_push_and_api_accept_form_and_json_as_one_action_each() {
        let fields = [
            serde_json::json!({"do":"search", "word":"  汉字 \u{1f3ac} +&=%  "}),
            serde_json::json!({"do":"push", "url":" https://example.test/video.m3u8?name=a&v=1 "}),
            serde_json::json!({"do":"api", "url":" https://example.test/config.json ", "live_url":""}),
        ];
        for form in [false, true] {
            let (bridge, wakes) = bridge();
            let (_, code) = bridge.credentials();
            for (index, fields) in fields.iter().enumerate() {
                let mut request = action_request(&code, fields.clone());
                if form {
                    let pairs = fields
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(name, value)| (name.as_str(), value.as_str().unwrap()))
                        .collect::<Vec<_>>();
                    request = form_request(request, &pairs);
                }
                assert_accepted(bridge.handle(&request));
                match (index, bridge.try_action().unwrap()) {
                    (0, RemoteAction::Search(word)) => assert_eq!(word, "汉字 \u{1f3ac} +&=%"),
                    (1, RemoteAction::Push { url, headers }) => {
                        assert_eq!(url, "https://example.test/video.m3u8?name=a&v=1");
                        assert_eq!(headers, serde_json::json!({}));
                    }
                    (
                        2,
                        RemoteAction::Configure {
                            subscription_url,
                            live_url,
                        },
                    ) => {
                        assert_eq!(
                            subscription_url.as_deref(),
                            Some("https://example.test/config.json")
                        );
                        assert_eq!(live_url.as_deref(), Some(""));
                    }
                    _ => panic!("legacy operation enqueued the wrong action"),
                }
                assert!(bridge.try_action().is_none());
            }
            assert_eq!(wakes.load(Ordering::Relaxed), 3);
            assert!(bridge.0.state.lock().unwrap().drafts.is_empty());
        }
    }

    #[test]
    fn legacy_action_push_preserves_json_headers_and_invalid_operations_do_not_enqueue() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        let headers = serde_json::json!({"Referer":"https://example.test/", "X-Test":"汉字"});
        assert_accepted(bridge.handle(&action_request(
            &code,
            serde_json::json!({
                "do":"push", "url":"https://example.test/video", "headers":headers.clone()
            }),
        )));
        assert!(
            matches!(bridge.try_action(), Some(RemoteAction::Push { url, headers: actual })
            if url == "https://example.test/video" && actual == headers)
        );
        for (fields, error) in [
            (
                serde_json::json!({"do":"search", "word":"  "}),
                "invalid search keyword",
            ),
            (
                serde_json::json!({"do":"search", "word":"x".repeat(513)}),
                "invalid search keyword",
            ),
            (
                serde_json::json!({"do":"push", "url":"invalid"}),
                "invalid media URL",
            ),
            (
                serde_json::json!({"do":"push", "url":"https://example.test/video", "headers":"{}"}),
                "headers must be an object",
            ),
            (
                serde_json::json!({"do":"api"}),
                "at least one address field is required",
            ),
            (
                serde_json::json!({"do":"api", "url":"https://example.test/config", "live_url":"invalid"}),
                "invalid live URL",
            ),
            (
                serde_json::json!({"do":"unsupported"}),
                "unsupported action",
            ),
        ] {
            assert_error(bridge.handle(&action_request(&code, fields)), 400, error);
            assert!(bridge.try_action().is_none());
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn legacy_and_input_actions_require_access_code_and_reject_foreign_or_malformed_origins() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        let host = "192.168.1.2:9978";
        let mut wrong_code = code.clone().into_bytes();
        wrong_code[0] = if wrong_code[0] == b'0' { b'1' } else { b'0' };
        let wrong_code = String::from_utf8(wrong_code).unwrap();
        for fields in [
            serde_json::json!({"do":"search", "word":"safe"}),
            serde_json::json!({"do":"push", "url":"https://example.test/video"}),
            serde_json::json!({"do":"api", "url":"https://example.test/config", "live_url":""}),
            serde_json::json!({"do":"inputField", "target":"config", "value":"draft"}),
        ] {
            for provided in [None, Some(""), Some("short"), Some(wrong_code.as_str())] {
                let mut request = action_request(provided.unwrap_or(&code), fields.clone());
                if provided.is_none() {
                    request
                        .headers
                        .retain(|(name, _)| !name.eq_ignore_ascii_case("x-tvbox-code"));
                    request.path.push_str(&format!("?access={code}"));
                }
                request.headers.push(("Host".into(), host.into()));
                request
                    .headers
                    .push(("Origin".into(), format!("http://{host}")));
                assert_error(
                    bridge.handle(&request),
                    403,
                    "access code or origin rejected",
                );
            }
            for (origin, host) in [
                ("http://evil.test:9978", Some(host)),
                ("http://192.168.1.2:9980", Some(host)),
                ("http://192.168.1.2", Some(host)),
                ("http://192.168.1.2:9980", Some("192.168.1.2:9980")),
                ("http://192.168.1.2:9978", None),
                ("http://192.168.1.2:9978", Some("[")),
                ("null", Some(host)),
                ("not a URL", Some(host)),
                ("ftp://192.168.1.2:9978", Some(host)),
            ] {
                let mut request = action_request(&code, fields.clone());
                request.headers.push(("Origin".into(), origin.into()));
                if let Some(host) = host {
                    request.headers.push(("Host".into(), host.into()));
                }
                assert_error(
                    bridge.handle(&request),
                    403,
                    "access code or origin rejected",
                );
            }
            let mut request = action_request(&code, fields);
            request.method = "GET".into();
            assert_error(bridge.handle(&request), 405, "POST is required");
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert!(bridge.0.state.lock().unwrap().drafts.is_empty());
        assert!(bridge.try_action().is_none());
    }

    #[test]
    fn matching_origin_and_case_insensitive_access_headers_allow_legacy_actions() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        for fields in [
            serde_json::json!({"do":"search", "word":"safe"}),
            serde_json::json!({"do":"push", "url":"https://example.test/video"}),
            serde_json::json!({"do":"api", "url":"https://example.test/config", "live_url":""}),
        ] {
            let mut request = action_request(&code, fields);
            request
                .headers
                .iter_mut()
                .find(|(name, _)| name == "X-TVBox-Code")
                .unwrap()
                .0 = "x-tvbox-code".into();
            request
                .headers
                .push(("host".into(), "192.168.1.2:9978".into()));
            request
                .headers
                .push(("origin".into(), "http://192.168.1.2:9978".into()));
            assert_accepted(bridge.handle(&request));
        }
        assert!(matches!(bridge.try_action(), Some(RemoteAction::Search(_))));
        assert!(matches!(
            bridge.try_action(),
            Some(RemoteAction::Push { .. })
        ));
        assert!(matches!(
            bridge.try_action(),
            Some(RemoteAction::Configure { .. })
        ));
        assert!(bridge.try_action().is_none());
        assert_eq!(wakes.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn legacy_actions_share_a_bounded_fifo_and_configuration_pairs_are_atomic_when_full() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        for index in 0..INBOX_CAPACITY {
            assert_accepted(bridge.handle(&action_request(
                &code,
                serde_json::json!({"do":"search", "word":format!("item-{index}")}),
            )));
        }
        let before = wakes.load(Ordering::Relaxed);
        for fields in [
            serde_json::json!({"do":"search", "word":"overflow"}),
            serde_json::json!({"do":"push", "url":"https://example.test/video"}),
            serde_json::json!({"do":"api", "url":"https://example.test/config", "live_url":"https://example.test/live"}),
        ] {
            assert_error(
                bridge.handle(&action_request(&code, fields)),
                503,
                "management inbox is full",
            );
        }
        assert_eq!(wakes.load(Ordering::Relaxed), before);
        assert!(
            matches!(bridge.try_action(), Some(RemoteAction::Search(word)) if word == "item-0")
        );
        assert_accepted(bridge.handle(&action_request(&code, serde_json::json!({
            "do":"api", "url":"https://example.test/config", "live_url":"https://example.test/live"
        }))));
        for index in 1..INBOX_CAPACITY {
            assert!(
                matches!(bridge.try_action(), Some(RemoteAction::Search(word))
                if word == format!("item-{index}"))
            );
        }
        assert!(matches!(bridge.try_action(), Some(RemoteAction::Configure {
            subscription_url:Some(url), live_url:Some(live)
        }) if url == "https://example.test/config" && live == "https://example.test/live"));
        assert!(bridge.try_action().is_none());
        assert_eq!(wakes.load(Ordering::Relaxed), before + 1);
        assert!(bridge.0.state.lock().unwrap().drafts.is_empty());
    }

    #[test]
    fn legacy_push_retained_byte_budget_rejects_before_the_item_capacity_and_recovers() {
        let (bridge, wakes) = bridge();
        let (_, code) = bridge.credentials();
        let request = action_request(
            &code,
            serde_json::json!({
                "do":"push", "url":"https://example.test/video", "headers":{"X-Padding":"x".repeat(60 * 1024)}
            }),
        );
        assert!(request.body.len() <= 64 * 1024);
        let mut accepted = 0;
        loop {
            let response = bridge.handle(&request);
            if response.status == 503 {
                assert_error(response, 503, "management inbox is full");
                break;
            }
            assert_accepted(response);
            accepted += 1;
            assert!(
                accepted < INBOX_CAPACITY,
                "retained bytes should fill the inbox first"
            );
        }
        assert!(accepted > 0);
        let retained = {
            let state = bridge.0.state.lock().unwrap();
            assert_eq!(state.inbox.len(), accepted);
            state
                .inbox
                .iter()
                .map(RemoteAction::retained_bytes)
                .sum::<usize>()
        };
        let removed = bridge.try_action().unwrap();
        let amount = removed.retained_bytes();
        assert!(retained <= 512 * 1024);
        assert!(retained.saturating_add(amount) > 512 * 1024);
        assert!(matches!(removed, RemoteAction::Push { .. }));
        assert_eq!(wakes.load(Ordering::Relaxed), accepted);
        assert_accepted(bridge.handle(&request));
        assert_eq!(wakes.load(Ordering::Relaxed), accepted + 1);
        assert_eq!(std::iter::from_fn(|| bridge.try_action()).count(), accepted);
    }

    #[test]
    fn input_fields_reject_missing_value_invalid_target_and_oversized_decoded_value() {
        let (bridge, _) = bridge();
        let (_, code) = bridge.credentials();
        let mut request = input_request(&code, "invalid", "x");
        assert_eq!(bridge.handle(&request).status, 400);
        request.body = br#"{"do":"inputField","target":"config"}"#.to_vec();
        assert_eq!(bridge.handle(&request).status, 400);
        request = input_request(&code, "config", &"x".repeat(REMOTE_INPUT_MAX_BYTES + 1));
        assert_eq!(bridge.handle(&request).status, 413);
        let response = bridge.handle(&input_request(&code, "webdav_url", "  example.test  "));
        assert_eq!(response.status, 200);
        bridge.set_active_input(Some(RemoteInputTarget::WebDavUrl));
        bridge
            .take_input(RemoteInputTarget::WebDavUrl)
            .unwrap()
            .apply(|value| {
                assert_eq!(value, "example.test");
                true
            });
    }
}

const PAGE: &str = include_str!("../assets/management/index.html");
const STYLE: &str = include_str!("../assets/management/style.css");
const UI_STYLE: &str = include_str!("../assets/management/ui.css");
const JQUERY: &str = include_str!("../assets/management/jquery.js");
const PAGE_SCRIPT: &str = include_str!("../assets/management/script.js");
const ACCESS_SCRIPT: &str = include_str!("../assets/management/access.js");

fn page_response(content_type: &str, content: &str) -> LocalResponse {
    LocalResponse {
        status: 200,
        reason: "OK",
        headers: vec![
            ("Content-Type".into(), content_type.into()),
            ("Cache-Control".into(), "no-store".into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
            ("Referrer-Policy".into(), "no-referrer".into()),
            ("Content-Security-Policy".into(), "default-src 'none'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'".into()),
        ],
        body: content.as_bytes().to_vec(),
    }
}

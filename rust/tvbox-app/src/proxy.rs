//! Bounded source-bound native proxy dispatch. HTTP workers call registered
//! engine owners directly (not the service actor that may itself wait on JS).
//! Each URL carries a per-process capability; host access uses Weak ownership so
//! registry -> engine -> host cannot form an Arc cycle.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tvbox_compat::CancellationToken;
use tvbox_network::{Header, LocalResponse};

pub const MAX_PROXY_BODY: usize = 16 * 1024 * 1024;
type Handler = dyn Fn(Value, CancellationToken) -> Result<LocalResponse, String> + Send + Sync;
struct Shared {
    handlers: Mutex<HashMap<String, Arc<Handler>>>,
    closed: std::sync::atomic::AtomicBool,
    code: String,
}
#[derive(Clone)]
pub struct ProxyBridge(Arc<Shared>);
#[derive(Clone)]
pub struct ProxyAccess(Weak<Shared>);
impl ProxyBridge {
    pub fn new() -> std::io::Result<Self> {
        let mut bytes = [0; 16];
        getrandom::getrandom(&mut bytes).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::Other, "proxy entropy unavailable")
        })?;
        let code = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self(Arc::new(Shared {
            handlers: Mutex::new(HashMap::new()),
            closed: std::sync::atomic::AtomicBool::new(false),
            code,
        })))
    }
    pub fn access(&self) -> ProxyAccess {
        ProxyAccess(Arc::downgrade(&self.0))
    }
    pub fn authorize(&self, code: &str) -> bool {
        if code.len() != self.0.code.len() {
            return false;
        }
        code.bytes()
            .zip(self.0.code.bytes())
            .fold(0u8, |m, (a, b)| m | (a ^ b))
            == 0
    }
    pub fn register(&self, source: String, handler: Arc<Handler>) -> Result<(), String> {
        if source.is_empty()
            || source.len() > 1024
            || self.0.closed.load(std::sync::atomic::Ordering::Acquire)
        {
            return Err("invalid/closed proxy source".into());
        }
        let mut handlers = self.0.handlers.lock().unwrap_or_else(|p| p.into_inner());
        if !handlers.contains_key(&source) && handlers.len() >= 128 {
            return Err("proxy source limit reached".into());
        }
        handlers.insert(source, handler);
        Ok(())
    }
    pub fn clear(&self) {
        self.0
            .handlers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }
    pub fn remove(&self, source: &str) {
        self.0
            .handlers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(source);
    }
    pub fn close(&self) {
        self.0
            .closed
            .store(true, std::sync::atomic::Ordering::Release);
        self.clear();
    }
    pub fn execute(&self, source: &str, params: Value) -> Result<LocalResponse, String> {
        if self.0.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("proxy closed".into());
        }
        if crate::footprint::json(&params) > 256 * 1024 {
            return Err("proxy input exceeds limit".into());
        }
        let handler = self
            .0
            .handlers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(source)
            .cloned()
            .ok_or("proxy source is not initialized")?;
        handler(params, CancellationToken::new())
    }
}
impl ProxyAccess {
    pub fn url(&self, source: &str) -> Result<String, String> {
        let shared = self.0.upgrade().ok_or("proxy server no longer available")?;
        if shared.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("proxy closed".into());
        }
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query
            .append_pair("do", "js")
            .append_pair("siteKey", source)
            .append_pair("access", &shared.code);
        Ok(format!("http://127.0.0.1:9978/proxy?{}", query.finish()))
    }
}

pub fn decode(value: Value, token: &CancellationToken) -> Result<LocalResponse, String> {
    let (status, mime, body, headers, base64) = if let Some(array) = value.as_array() {
        if !(3..=5).contains(&array.len()) {
            return Err("proxy array must contain 3..5 fields".into());
        }
        (
            array[0]
                .as_u64()
                .or_else(|| array[0].as_str().and_then(|value| value.parse().ok()))
                .unwrap_or(0),
            array[1]
                .as_str()
                .unwrap_or("application/octet-stream")
                .to_string(),
            array[2].clone(),
            array.get(3).cloned().unwrap_or(Value::Null),
            array.get(4).and_then(Value::as_i64) == Some(1),
        )
    } else if let Some(fields) = value.as_object() {
        (
            fields
                .get("status")
                .or_else(|| fields.get("code"))
                .and_then(Value::as_u64)
                .unwrap_or(200),
            fields
                .get("mime")
                .or_else(|| fields.get("contentType"))
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream")
                .to_string(),
            fields
                .get("body_base64")
                .or_else(|| fields.get("content"))
                .cloned()
                .unwrap_or(Value::String(String::new())),
            fields.get("headers").cloned().unwrap_or(Value::Null),
            fields.contains_key("body_base64")
                || fields.get("buffer").and_then(Value::as_i64) == Some(2),
        )
    } else {
        return Err("proxy result is neither array nor object".into());
    };
    if !(100..=599).contains(&status) {
        return Err("invalid proxy status".into());
    }
    let mut output_headers = Vec::new();
    let parsed_headers = if let Some(text) = headers.as_str() {
        serde_json::from_str::<Value>(text).map_err(|_| "invalid proxy header JSON")?
    } else {
        headers
    };
    if !parsed_headers.is_null() && !parsed_headers.is_object() {
        return Err("proxy headers must be an object".into());
    }
    if let Some(fields) = parsed_headers.as_object() {
        for (key, value) in fields {
            let value = value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string());
            Header::new(key, &value).map_err(|error| error.to_string())?;
            output_headers.push((key.clone(), value));
        }
    }
    if !output_headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("content-type"))
    {
        Header::new("Content-Type", &mime).map_err(|error| error.to_string())?;
        output_headers.push(("Content-Type".into(), mime));
    }
    if output_headers.len() > 64 {
        return Err("proxy header count exceeded".into());
    }
    let context = tvbox_compat::crypto::CryptoContext::with_deadline(
        token,
        Instant::now() + Duration::from_secs(5),
    );
    let body = if base64 {
        let text = body.as_str().ok_or("base64 proxy body is not a string")?;
        let text = text
            .split_once("base64,")
            .map(|(_, text)| text)
            .unwrap_or(text);
        tvbox_compat::crypto::decode_base64(text, &context).map_err(|error| error.to_string())?
    } else if let Some(values) = body.as_array() {
        if values.len() > MAX_PROXY_BODY {
            return Err("proxy body exceeds limit".into());
        }
        let mut bytes = Vec::with_capacity(values.len());
        for value in values {
            let byte = value.as_i64().ok_or("proxy byte is not an integer")?;
            if !(-128..=255).contains(&byte) {
                return Err("invalid proxy byte".into());
            }
            bytes.push(byte as u8);
        }
        bytes
    } else {
        body.as_str()
            .ok_or("proxy content must be string or bytes")?
            .as_bytes()
            .to_vec()
    };
    if body.len() > MAX_PROXY_BODY || token.is_cancelled() {
        return Err("proxy body exceeds limit or was cancelled".into());
    }
    Ok(LocalResponse {
        status: status as u16,
        reason: "Proxy",
        headers: output_headers,
        body,
    })
}

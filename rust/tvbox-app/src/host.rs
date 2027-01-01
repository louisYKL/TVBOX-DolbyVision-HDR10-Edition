//! Rust network and local-storage capabilities for native crawler engines.
//! Blocking host calls belong to the owning crawler thread; HTTP clients share
//! one pooled Rustls client/runtime. No Java/OkHttp/Hawk helpers are called.

use serde_json::{Map, Value};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;
use tvbox_compat::quickjs::{
    QuickJsHost, QuickJsHostContext, QuickJsHostError, MAX_QUICKJS_JSON_BYTES,
};
use tvbox_config::store::JsonStore;
use tvbox_network::{
    HttpMethod, NetworkClient, RedirectPolicy, Request, ReqwestTransport, Transport,
    TransportError, TransportResponse,
};

#[derive(Clone)]
pub struct NetworkStorageHost {
    http: ReqwestTransport,
    config: tvbox_network::ClientConfig,
    local: JsonStore,
    proxy_base: Option<String>,
    proxy_access: Option<crate::proxy::ProxyAccess>,
}
impl NetworkStorageHost {
    pub fn with_proxy(mut self, access: crate::proxy::ProxyAccess) -> Self {
        self.proxy_access = Some(access);
        self
    }
    pub fn new(
        directory: impl AsRef<Path>,
        proxy_base: Option<String>,
    ) -> Result<Self, QuickJsHostError> {
        Self::with_http(
            directory,
            proxy_base,
            ReqwestTransport::new().map_err(|error| failed(error.to_string()))?,
        )
    }

    pub fn with_http(
        directory: impl AsRef<Path>,
        proxy_base: Option<String>,
        http: ReqwestTransport,
    ) -> Result<Self, QuickJsHostError> {
        let proxy_base = proxy_base
            .map(|base| {
                let url = url::Url::parse(&base).map_err(|_| failed("invalid proxy base"))?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err(failed("invalid proxy base"));
                }
                Ok(url.to_string())
            })
            .transpose()?;
        let config = tvbox_network::ClientConfig {
            buffer_pool: tvbox_network::BufferPool::new(8, tvbox_network::DEFAULT_BUFFER_SIZE),
            ..tvbox_network::ClientConfig::default()
        };
        Ok(Self {
            http,
            config,
            local: JsonStore::open(directory, "rust-js-local.json", tvbox_config::MAX_DOCUMENT)
                .map_err(|error| failed(error.to_string()))?,
            proxy_base,
            proxy_access: None,
        })
    }
}
fn failed(message: impl Into<String>) -> QuickJsHostError {
    QuickJsHostError::Failed(message.into())
}
fn string(args: &[Value], index: usize) -> Result<&str, QuickJsHostError> {
    args.get(index)
        .and_then(Value::as_str)
        .ok_or_else(|| failed("invalid host arguments"))
}
fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}
fn text(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

struct SizeCounter {
    bytes: usize,
    limit: usize,
}
impl Write for SizeCounter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "host JSON exceeds limit",
            ));
        }
        self.bytes += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn bounded(value: &Value) -> Result<(), QuickJsHostError> {
    serde_json::to_writer(
        SizeCounter {
            bytes: 0,
            limit: MAX_QUICKJS_JSON_BYTES,
        },
        value,
    )
    .map_err(|_| failed("host JSON exceeds limit"))
}

struct ScopedTransport {
    inner: ReqwestTransport,
    context: QuickJsHostContext,
}
impl Transport for ScopedTransport {
    fn send(&mut self, request: &Request) -> Result<TransportResponse, TransportError> {
        self.context
            .check()
            .map_err(|_| TransportError::Cancelled)?;
        let result = self.inner.send(request);
        self.context
            .check()
            .map_err(|_| TransportError::Cancelled)?;
        result
    }
}
fn multipart(data: &Map<String, Value>) -> Result<(Vec<u8>, String), QuickJsHostError> {
    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|_| failed("multipart entropy unavailable"))?;
    let mut boundary = "tvbox-rust-".to_string();
    for byte in nonce {
        use std::fmt::Write;
        // Writing into a `String` is infallible. Keep the result explicit so a
        // future formatter change cannot turn malformed input into a process
        // abort through `unwrap`.
        let _ = write!(boundary, "{byte:02x}");
    }
    let mut body = Vec::new();
    for (name, value) in data {
        if name.chars().any(char::is_control) {
            return Err(failed("invalid multipart name"));
        }
        let name = name.replace('\\', "\\\\").replace('"', "\\\"");
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{}\r\n",
            text(value)
        )
        .map_err(|error| failed(error.to_string()))?;
        if body.len() > tvbox_network::MAX_REQUEST_BODY_BYTES {
            return Err(failed("multipart exceeds limit"));
        }
    }
    write!(body, "--{boundary}--\r\n").map_err(|error| failed(error.to_string()))?;
    Ok((body, format!("multipart/form-data; boundary={boundary}")))
}
fn charset(content_type: &str) -> Option<&str> {
    content_type.split(';').skip(1).find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then_some(value.trim().trim_matches('"'))
    })
}

impl QuickJsHost for NetworkStorageHost {
    fn module_source(
        &self,
        context: &QuickJsHostContext,
        canonical_url: &str,
    ) -> Result<String, QuickJsHostError> {
        context.check()?;
        if let Some(module) = tvbox_compat::resources::bundled_js_module(canonical_url) {
            context.check()?;
            return Ok(module.to_owned());
        }
        let observed = context.clone();
        let cancellation =
            tvbox_network::CancellationToken::with_observer(move || observed.check().is_err());
        let request = Request::builder(canonical_url)
            .map_err(|error| failed(error.to_string()))?
            .cancellation_token(cancellation)
            .max_response_body_bytes(tvbox_compat::MAX_QUICKJS_MODULE_BYTES)
            .build()
            .map_err(|error| failed(error.to_string()))?;
        let transport = ScopedTransport {
            inner: self
                .http
                .with_maximum_timeout(context.remaining())
                .map_err(|error| failed(error.to_string()))?,
            context: context.clone(),
        };
        let response = NetworkClient::with_config(transport, self.config.clone())
            .execute(request)
            .map_err(|error| failed(error.to_string()))?;
        context.check()?;
        if !(200..=299).contains(&response.status()) {
            return Err(failed(format!(
                "module returned HTTP {}",
                response.status()
            )));
        }
        let code =
            std::str::from_utf8(response.body()).map_err(|_| failed("module is not UTF-8"))?;
        if code.starts_with("//bb") || code.starts_with("//DRPY") {
            return Err(QuickJsHostError::Unsupported(
                "legacy QuickJS bytecode".into(),
            ));
        }
        Ok(code.to_string())
    }
    fn req(
        &self,
        context: &QuickJsHostContext,
        url: &str,
        options: &Value,
    ) -> Result<Value, QuickJsHostError> {
        context.check()?;
        bounded(options)?;
        if !options.is_null() && !options.is_object() {
            return Err(failed("request options must be an object"));
        }
        let method_name = options
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("get")
            .to_ascii_uppercase();
        let method = match method_name.as_str() {
            "GET" => HttpMethod::Get,
            "HEADER" | "HEAD" => HttpMethod::Head,
            "POST" => HttpMethod::Post,
            "PUT" => HttpMethod::Put,
            "PATCH" => HttpMethod::Patch,
            "DELETE" => HttpMethod::Delete,
            "OPTIONS" => HttpMethod::Options,
            other => HttpMethod::custom(other).map_err(|error| failed(error.to_string()))?,
        };
        let buffer_mode = options.get("buffer").and_then(integer).unwrap_or(0);
        if !(0..=2).contains(&buffer_mode) {
            return Err(failed("unsupported response buffer mode"));
        }
        let observed = context.clone();
        let cancellation =
            tvbox_network::CancellationToken::with_observer(move || observed.check().is_err());
        let mut builder = Request::builder(url)
            .map_err(|error| failed(error.to_string()))?
            .method(method.clone())
            .cancellation_token(cancellation);
        let mut request_charset = None;
        let mut has_content_type = false;
        if let Some(headers) = options.get("headers").filter(|value| !value.is_null()) {
            let headers = headers
                .as_object()
                .ok_or_else(|| failed("request headers must be an object"))?;
            for (key, value) in headers {
                let value = text(value);
                if key.eq_ignore_ascii_case("content-type") {
                    has_content_type = true;
                    request_charset = charset(&value).map(str::to_string);
                }
                builder = builder
                    .header(key, &value)
                    .map_err(|error| failed(error.to_string()))?;
            }
        }
        let mut content_type = None;
        let body = if method != HttpMethod::Get && method != HttpMethod::Head {
            if let Some(data) = options.get("data").filter(|value| !value.is_null()) {
                match options
                    .get("postType")
                    .and_then(Value::as_str)
                    .unwrap_or("json")
                {
                    "json" => {
                        content_type = Some("application/json".into());
                        serde_json::to_vec(data).map_err(|_| failed("invalid JSON body"))?
                    }
                    "form" => {
                        let fields = data
                            .as_object()
                            .ok_or_else(|| failed("form data must be an object"))?;
                        let mut form = url::form_urlencoded::Serializer::new(String::new());
                        for (key, value) in fields {
                            form.append_pair(key, &text(value));
                        }
                        content_type = Some("application/x-www-form-urlencoded".into());
                        form.finish().into_bytes()
                    }
                    "form-data" => {
                        let fields = data
                            .as_object()
                            .ok_or_else(|| failed("multipart data must be an object"))?;
                        if has_content_type {
                            return Err(failed(
                                "multipart content type must use its generated boundary",
                            ));
                        }
                        let (body, kind) = multipart(fields)?;
                        content_type = Some(kind);
                        body
                    }
                    _ => return Err(failed("unsupported postType")),
                }
            } else if let Some(body) = options.get("body_base64").and_then(Value::as_str) {
                let control = tvbox_compat::crypto::CryptoContext::with_deadline(
                    &context.cancellation,
                    context.deadline,
                );
                tvbox_compat::crypto::decode_base64(body, &control)
                    .map_err(|error| failed(error.to_string()))?
            } else {
                options
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec()
            }
        } else {
            Vec::new()
        };
        if !has_content_type {
            if let Some(kind) = content_type {
                builder = builder
                    .header("Content-Type", &kind)
                    .map_err(|error| failed(error.to_string()))?;
            }
        }
        let redirects = if options.get("redirect").and_then(integer).unwrap_or(1) == 1 {
            RedirectPolicy {
                max_redirects: 8,
                allow_cross_origin: true,
                preserve_method: false,
            }
        } else {
            RedirectPolicy::none()
        };
        // Signed-byte array JSON has up to six output bytes per input byte.
        let body_limit = if buffer_mode == 1 {
            MAX_QUICKJS_JSON_BYTES / 6
        } else {
            MAX_QUICKJS_JSON_BYTES
        };
        let request = builder
            .body(body)
            .map_err(|error| failed(error.to_string()))?
            .redirect_policy(redirects)
            .max_response_body_bytes(body_limit)
            .build()
            .map_err(|error| failed(error.to_string()))?;
        context.check()?;
        let requested = options
            .get("timeout")
            .and_then(integer)
            .filter(|value| *value > 0)
            .map(|value| Duration::from_millis(value as u64));
        let timeout = requested
            .map(|timeout| timeout.min(context.remaining()))
            .unwrap_or_else(|| context.remaining());
        let transport = ScopedTransport {
            inner: self
                .http
                .with_maximum_timeout(timeout)
                .map_err(|error| failed(error.to_string()))?,
            context: context.clone(),
        };
        let result = NetworkClient::with_config(transport, self.config.clone()).execute(request);
        context.check()?;
        let response = result.map_err(|error| failed(error.to_string()))?;
        let mut headers = Map::new();
        for header in response.headers() {
            let name = header.name().to_string();
            let value = Value::String(header.value().to_string());
            match headers.get_mut(&name) {
                None => {
                    headers.insert(name, value);
                }
                Some(Value::Array(values)) => values.push(value),
                Some(existing) => {
                    let previous = std::mem::replace(existing, Value::Null);
                    *existing = Value::Array(vec![previous, value]);
                }
            }
        }
        let content = match buffer_mode {
            1 => Value::Array(
                response
                    .body()
                    .iter()
                    .map(|byte| Value::from(i64::from(*byte as i8)))
                    .collect(),
            ),
            2 => {
                let control = tvbox_compat::crypto::CryptoContext::with_deadline(
                    &context.cancellation,
                    context.deadline,
                );
                Value::String(
                    tvbox_compat::crypto::encode_base64(response.body(), &control)
                        .map_err(|error| failed(error.to_string()))?,
                )
            }
            _ => {
                let response_charset = response.headers().get("content-type").and_then(charset);
                let label = request_charset
                    .as_deref()
                    .or(response_charset)
                    .unwrap_or("utf-8");
                let encoding = encoding_rs::Encoding::for_label(label.as_bytes())
                    .ok_or_else(|| failed("unsupported response charset"))?;
                Value::String(encoding.decode(response.body()).0.into_owned())
            }
        };
        let output =
            serde_json::json!({"code":response.status(),"headers":headers,"content":content});
        bounded(&output)?;
        context.check()?;
        Ok(output)
    }
    fn other(
        &self,
        context: &QuickJsHostContext,
        operation: &str,
        args: &[Value],
    ) -> Result<Value, QuickJsHostError> {
        context.check()?;
        match operation {
            "local.get" | "local.set" | "local.delete" => {
                let namespace = string(args, 0)?;
                let key = string(args, 1)?;
                if namespace.len() > 1024 || key.len() > 1024 {
                    return Err(failed("local key exceeds limit"));
                }
                if operation == "local.get" {
                    let document = self
                        .local
                        .read()
                        .map_err(|error| failed(error.to_string()))?;
                    let value = document
                        .as_ref()
                        .and_then(|document| document.get(namespace))
                        .and_then(|namespace| namespace.get(key))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    context.check()?;
                    return Ok(Value::String(value));
                }
                let value = if operation == "local.set" {
                    let value = string(args, 2)?;
                    if value.len() > MAX_QUICKJS_JSON_BYTES {
                        return Err(failed("local value exceeds limit"));
                    }
                    Some(value.to_string())
                } else {
                    None
                };
                self.local
                    .update(|document| {
                        let root = document
                            .as_object_mut()
                            .ok_or(tvbox_config::store::StoreError::InvalidDocument)?;
                        let namespace = root
                            .entry(namespace.to_string())
                            .or_insert_with(|| Value::Object(Map::new()));
                        let namespace = namespace
                            .as_object_mut()
                            .ok_or(tvbox_config::store::StoreError::InvalidDocument)?;
                        if let Some(value) = value {
                            namespace.insert(key.to_string(), Value::String(value));
                        } else {
                            namespace.remove(key);
                        }
                        Ok(())
                    })
                    .map_err(|error| failed(error.to_string()))?;
                context.check()?;
                Ok(Value::Null)
            }
            "getProxy" => {
                if let Some(access) = &self.proxy_access {
                    return access
                        .url(&context.source_id)
                        .map(Value::String)
                        .map_err(failed);
                }
                let base = self.proxy_base.as_ref().ok_or_else(|| {
                    QuickJsHostError::Unsupported("proxy server not configured".into())
                })?;
                Ok(Value::String(format!(
                    "{}/proxy?do=js",
                    base.trim_end_matches('/')
                )))
            }
            "js2Proxy" => {
                if let Some(access) = &self.proxy_access {
                    let url = string(args, 3)?;
                    let headers = args
                        .get(4)
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}));
                    bounded(&headers)?;
                    let mut base =
                        url::Url::parse(&access.url(&context.source_id).map_err(failed)?)
                            .map_err(|_| failed("proxy base invalid"))?;
                    base.query_pairs_mut()
                        .append_pair("from", "catvod")
                        .append_pair("url", url)
                        .append_pair("header", &headers.to_string());
                    if base.as_str().len() > tvbox_network::MAX_URL_LENGTH {
                        return Err(failed("proxy URL exceeds limit"));
                    }
                    return Ok(Value::String(base.into()));
                }
                let base = self.proxy_base.as_ref().ok_or_else(|| {
                    QuickJsHostError::Unsupported("proxy server not configured".into())
                })?;
                let url = string(args, 3)?;
                let site_key = string(args, 2)?;
                let site_type = args
                    .get(1)
                    .and_then(integer)
                    .ok_or_else(|| failed("invalid proxy site type"))?;
                let headers = args
                    .get(4)
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                bounded(&headers)?;
                let mut query = url::form_urlencoded::Serializer::new(String::new());
                query
                    .append_pair("do", "js")
                    .append_pair("from", "catvod")
                    .append_pair("siteType", &site_type.to_string())
                    .append_pair("siteKey", site_key)
                    .append_pair("header", &headers.to_string())
                    .append_pair("url", url);
                let output = format!("{}/proxy?{}", base.trim_end_matches('/'), query.finish());
                if output.len() > tvbox_network::MAX_URL_LENGTH {
                    return Err(failed("proxy URL exceeds limit"));
                }
                Ok(Value::String(output))
            }
            _ => Err(QuickJsHostError::Unsupported(operation.into())),
        }
    }
}

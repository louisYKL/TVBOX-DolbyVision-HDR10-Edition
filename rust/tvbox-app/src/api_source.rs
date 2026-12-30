//! Native XML/JSON/remote-API VOD sources (legacy source types 0, 1 and 4).
//! All operations use the Rust HTTP core. The UI dispatches this blocking work
//! to an I/O worker and receives data only; no Android View or Java is involved.

use quick_xml::events::Event;
use quick_xml::Reader;
use serde_json::{Map, Value};
use std::fmt;
use std::sync::{Arc, Mutex};
use tvbox_config::model::SourceRef;
use tvbox_network::{
    CancellationToken, HttpMethod, NetworkClient, NetworkError, RedirectPolicy, Request,
    ReqwestTransport,
};
use url::Url;

pub const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CATALOG_NODES: usize = 32_768;
#[derive(Clone, Debug)]
pub enum ApiOperation {
    Home,
    HomeVideos,
    Category {
        id: String,
        page: u32,
        filters: Value,
    },
    Detail {
        ids: Vec<String>,
    },
    Search {
        keyword: String,
        quick: bool,
    },
    Play {
        flag: String,
        id: String,
    },
}
#[derive(Debug)]
pub enum SourceError {
    Unsupported(i32),
    InvalidConfiguration,
    InvalidResponse,
    Limit,
    Http(u16),
    Network(NetworkError),
    Transport(tvbox_network::TransportError),
}
impl From<NetworkError> for SourceError {
    fn from(error: NetworkError) -> Self {
        Self::Network(error)
    }
}
impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "source operation failed: {self:?}")
    }
}
impl std::error::Error for SourceError {}

#[derive(Clone)]
pub struct ApiSource {
    key: Arc<str>,
    kind: i32,
    endpoint: Url,
    extend: Option<Value>,
    player_url: Arc<str>,
    headers: tvbox_network::Headers,
    transport: ReqwestTransport,
    resolved_extend: Arc<Mutex<Option<Arc<str>>>>,
}
impl ApiSource {
    pub fn new(source: SourceRef<'_>) -> Result<Self, SourceError> {
        Self::with_transport(
            source,
            ReqwestTransport::new().map_err(SourceError::Transport)?,
        )
    }
    pub fn with_transport(
        source: SourceRef<'_>,
        transport: ReqwestTransport,
    ) -> Result<Self, SourceError> {
        let kind = source.kind();
        if !matches!(kind, 0 | 1 | 4) {
            return Err(SourceError::Unsupported(kind));
        }
        let endpoint = Url::parse(source.api()).map_err(|_| SourceError::InvalidConfiguration)?;
        if !matches!(endpoint.scheme(), "http" | "https") {
            return Err(SourceError::InvalidConfiguration);
        }
        let mut headers = tvbox_network::Headers::new();
        if let Some(values) = source
            .fields()
            .get("headers")
            .or_else(|| source.fields().get("header"))
        {
            let values = values
                .as_object()
                .ok_or(SourceError::InvalidConfiguration)?;
            for (key, value) in values {
                let value = value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string());
                headers.insert(key, &value)?;
            }
        }
        Ok(Self {
            key: Arc::from(source.key()),
            kind,
            endpoint,
            extend: source.ext().cloned(),
            player_url: Arc::from(
                source
                    .fields()
                    .get("playUrl")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
            headers,
            transport,
            resolved_extend: Arc::new(Mutex::new(None)),
        })
    }
    pub fn key(&self) -> &str {
        &self.key
    }
    fn extend(&self, cancellation: &CancellationToken) -> Result<Arc<str>, SourceError> {
        if let Some(value) = self
            .resolved_extend
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            return Ok(value);
        }
        let raw = self
            .extend
            .as_ref()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string())
            })
            .unwrap_or_default();
        let value: Arc<str> = if raw.starts_with("http://") || raw.starts_with("https://") {
            let request = Request::builder(&raw)?
                .cancellation_token(cancellation.clone())
                .max_response_body_bytes(MAX_CATALOG_BYTES)
                .build()?;
            let response = NetworkClient::new(self.transport.clone()).execute(request)?;
            if !(200..=299).contains(&response.status()) {
                return Err(SourceError::Http(response.status()));
            }
            Arc::from(
                std::str::from_utf8(response.body()).map_err(|_| SourceError::InvalidResponse)?,
            )
        } else {
            Arc::from(raw)
        };
        cancellation.check()?;
        *self
            .resolved_extend
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(Arc::clone(&value));
        Ok(value)
    }
    pub fn fetch(
        &self,
        operation: ApiOperation,
        cancellation: CancellationToken,
    ) -> Result<Value, SourceError> {
        cancellation.check()?;
        if let ApiOperation::Play { flag, id } = &operation {
            if self.kind != 4 {
                let direct = id.split('?').next().unwrap_or(id).to_ascii_lowercase();
                let media = [".m3u8", ".mp4", ".mkv", ".flv", ".ts", ".mp3", ".m4a"]
                    .iter()
                    .any(|suffix| direct.ends_with(suffix));
                return Ok(
                    serde_json::json!({"url":id,"flag":flag,"playUrl":self.player_url.as_ref(),"parse":if media && self.player_url.is_empty(){0}else{1}}),
                );
            }
        }
        let mut parameters = Vec::<(String, String)>::new();
        let mut add = |name: &str, value: String| parameters.push((name.to_string(), value));
        match &operation {
            ApiOperation::Home => {
                if self.kind == 4 {
                    add("filter", "true".into());
                }
            }
            ApiOperation::HomeVideos => {
                if self.kind == 4 {
                    add("ac", "detail".into());
                }
            }
            ApiOperation::Category { id, page, filters } => {
                add(
                    "ac",
                    if self.kind == 0 {
                        "videolist"
                    } else {
                        "detail"
                    }
                    .into(),
                );
                add("t", id.clone());
                add("pg", page.to_string());
                if self.kind == 4 {
                    add("filter", "true".into());
                    let token = tvbox_compat::CancellationToken::new();
                    let control = tvbox_compat::crypto::CryptoContext::new(&token);
                    add(
                        "ext",
                        tvbox_compat::crypto::encode_base64(
                            filters.to_string().as_bytes(),
                            &control,
                        )
                        .map_err(|_| SourceError::Limit)?,
                    );
                } else {
                    if let Some(fields) = filters.as_object() {
                        for (key, value) in fields {
                            add(
                                key,
                                value
                                    .as_str()
                                    .map(str::to_string)
                                    .unwrap_or_else(|| value.to_string()),
                            );
                        }
                    }
                    add(
                        "f",
                        if filters.as_object().is_some_and(|fields| !fields.is_empty()) {
                            filters.to_string()
                        } else {
                            String::new()
                        },
                    );
                }
            }
            ApiOperation::Detail { ids } => {
                add(
                    "ac",
                    if self.kind == 0 {
                        "videolist"
                    } else {
                        "detail"
                    }
                    .into(),
                );
                add("ids", ids.join(","));
            }
            ApiOperation::Search { keyword, quick } => {
                add("wd", keyword.clone());
                if self.kind != 0 {
                    add("ac", "detail".into());
                }
                if self.kind == 4 {
                    add("quick", quick.to_string());
                }
            }
            ApiOperation::Play { flag, id } => {
                add("play", id.clone());
                add("flag", flag.clone());
            }
        }
        if self.kind == 4 {
            let extend = self.extend(&cancellation)?;
            if !extend.is_empty() {
                parameters.push(("extend".into(), extend.to_string()));
            }
        }
        let mut url = self.endpoint.clone();
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in &parameters {
            form.append_pair(key, value);
        }
        let form = form.finish();
        let post = self.kind == 4 && form.len() >= 1000;
        if !post {
            url.query_pairs_mut()
                .extend_pairs(parameters.iter().map(|(key, value)| (key, value)));
        }
        let mut builder = Request::builder(url.as_str())?
            .headers(self.headers.clone())?
            .cancellation_token(cancellation.clone())
            .redirect_policy(RedirectPolicy {
                max_redirects: 8,
                allow_cross_origin: true,
                preserve_method: false,
            })
            .max_response_body_bytes(MAX_CATALOG_BYTES);
        if post {
            builder = builder
                .method(HttpMethod::Post)
                .header("Content-Type", "application/x-www-form-urlencoded")?
                .body(form.into_bytes())?;
        }
        let response = NetworkClient::new(self.transport.clone()).execute(builder.build()?)?;
        if !(200..=299).contains(&response.status()) {
            return Err(SourceError::Http(response.status()));
        }
        let bytes = response
            .body()
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(response.body());
        let _permit = tvbox_compat::resources::CpuGovernor::global()
            .acquire_checked(
                std::time::Instant::now() + std::time::Duration::from_secs(5),
                || cancellation.is_cancelled(),
            )
            .map_err(|_| SourceError::Limit)?;
        let result = if self.kind == 0 {
            xml_catalog(bytes, &cancellation)?
        } else {
            json_preflight(bytes)?;
            let result: Value =
                serde_json::from_slice(bytes).map_err(|_| SourceError::InvalidResponse)?;
            if !result.is_object() {
                return Err(SourceError::InvalidResponse);
            }
            result
        };
        cancellation.check()?;
        Ok(result)
    }
}

/// Bound the allocation-heavy JSON tree before constructing it. This lexical
/// preflight does not accept JSON; serde_json still performs full validation.
fn json_preflight(bytes: &[u8]) -> Result<(), SourceError> {
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(SourceError::Limit);
    }
    let (mut string, mut escape, mut primitive) = (false, false, false);
    let (mut nodes, mut depth) = (0usize, 0usize);
    for &byte in bytes {
        if string {
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                string = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                string = true;
                primitive = false;
                nodes += 1;
            }
            b'{' | b'[' => {
                depth += 1;
                nodes += 1;
                primitive = false;
                if depth > 128 {
                    return Err(SourceError::Limit);
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                primitive = false;
            }
            b',' | b':' | b' ' | b'\n' | b'\r' | b'\t' => primitive = false,
            _ if !primitive => {
                primitive = true;
                nodes += 1;
            }
            _ => {}
        }
        if nodes > MAX_CATALOG_NODES {
            return Err(SourceError::Limit);
        }
    }
    Ok(())
}
fn xml_catalog(bytes: &[u8], cancellation: &CancellationToken) -> Result<Value, SourceError> {
    let xml = std::str::from_utf8(bytes).map_err(|_| SourceError::InvalidResponse)?;
    let mut reader = Reader::from_str(xml);
    let mut stack = Vec::<String>::new();
    let mut root_seen = false;
    let mut classes = Vec::new();
    let mut videos = Vec::new();
    let mut video: Option<Map<String, Value>> = None;
    let mut root = Map::new();
    let mut field = None::<String>;
    let mut text = String::new();
    let mut class_id = String::new();
    let mut streams = Vec::<(String, String)>::new();
    let mut stream_flag = String::new();
    let mut events = 0usize;
    loop {
        cancellation.check()?;
        events += 1;
        if events > MAX_CATALOG_NODES * 4 {
            return Err(SourceError::Limit);
        }
        let event = reader
            .read_event()
            .map_err(|_| SourceError::InvalidResponse)?;
        let empty = matches!(&event, Event::Empty(_));
        match event {
            Event::Start(start) | Event::Empty(start) => {
                let name = String::from_utf8_lossy(start.local_name().as_ref()).into_owned();
                if stack.is_empty() {
                    if root_seen || name != "rss" {
                        return Err(SourceError::InvalidResponse);
                    }
                    root_seen = true;
                }
                if !empty {
                    stack.push(name.clone());
                    if stack.len() > 128 {
                        return Err(SourceError::Limit);
                    }
                }
                if name == "list" {
                    for attribute in start.attributes() {
                        let attribute = attribute.map_err(|_| SourceError::InvalidResponse)?;
                        let key = String::from_utf8_lossy(attribute.key.as_ref());
                        let key = match key.as_ref() {
                            "recordcount" => "total",
                            "pagesize" => "limit",
                            other => other,
                        };
                        root.insert(
                            key.to_string(),
                            Value::String(
                                attribute
                                    .unescape_value()
                                    .map_err(|_| SourceError::InvalidResponse)?
                                    .into_owned(),
                            ),
                        );
                    }
                }
                if name == "video" && !empty {
                    if video.is_some() {
                        return Err(SourceError::InvalidResponse);
                    }
                    video = Some(Map::new());
                    streams.clear();
                }
                if name == "ty" && stack.iter().any(|tag| tag == "class") && !empty {
                    class_id = start
                        .attributes()
                        .filter_map(Result::ok)
                        .find(|attr| attr.key.as_ref() == b"id")
                        .and_then(|attr| attr.unescape_value().ok().map(|value| value.into_owned()))
                        .unwrap_or_default();
                    field = Some(name);
                    text.clear();
                } else if video.is_some() && name == "dd" && !empty {
                    stream_flag = start
                        .attributes()
                        .filter_map(Result::ok)
                        .find(|attr| attr.key.as_ref() == b"flag")
                        .and_then(|attr| attr.unescape_value().ok().map(|value| value.into_owned()))
                        .unwrap_or_default();
                    field = Some(name);
                    text.clear();
                } else if video.is_some() && !empty && !matches!(name.as_str(), "video" | "dl") {
                    field = Some(name);
                    text.clear();
                }
            }
            Event::Text(value) if field.is_some() => {
                text.push_str(&value.unescape().map_err(|_| SourceError::InvalidResponse)?);
                if text.len() > MAX_CATALOG_BYTES {
                    return Err(SourceError::Limit);
                }
            }
            Event::CData(value) if field.is_some() => {
                text.push_str(
                    std::str::from_utf8(value.as_ref())
                        .map_err(|_| SourceError::InvalidResponse)?,
                );
                if text.len() > MAX_CATALOG_BYTES {
                    return Err(SourceError::Limit);
                }
            }
            Event::End(end) => {
                let name = String::from_utf8_lossy(end.local_name().as_ref()).into_owned();
                if field.as_deref() == Some(&name) {
                    if name == "ty" && video.is_none() {
                        classes.push(serde_json::json!({"type_id":class_id,"type_name":text}));
                    } else if name == "dd" {
                        streams.push((stream_flag.clone(), std::mem::take(&mut text)));
                    } else if let Some(video) = &mut video {
                        let key = match name.as_str() {
                            "id" => "vod_id",
                            "name" => "vod_name",
                            "pic" => "vod_pic",
                            "type" => "type_name",
                            "des" => "vod_content",
                            "note" => "vod_remarks",
                            "year" => "vod_year",
                            "area" => "vod_area",
                            "lang" => "vod_lang",
                            "actor" => "vod_actor",
                            "director" => "vod_director",
                            other => other,
                        };
                        video.insert(key.to_string(), Value::String(std::mem::take(&mut text)));
                    }
                    field = None;
                    text.clear();
                }
                if name == "video" {
                    let mut video = video.take().ok_or(SourceError::InvalidResponse)?;
                    video.insert(
                        "vod_play_from".into(),
                        Value::String(
                            streams
                                .iter()
                                .map(|(flag, _)| flag.as_str())
                                .collect::<Vec<_>>()
                                .join("$$$"),
                        ),
                    );
                    video.insert(
                        "vod_play_url".into(),
                        Value::String(
                            streams
                                .iter()
                                .map(|(_, url)| url.as_str())
                                .collect::<Vec<_>>()
                                .join("$$$"),
                        ),
                    );
                    videos.push(Value::Object(video));
                    if videos.len() > 4096 {
                        return Err(SourceError::Limit);
                    }
                }
                if stack.pop().as_deref() != Some(&name) {
                    return Err(SourceError::InvalidResponse);
                }
            }
            Event::DocType(_) => return Err(SourceError::InvalidResponse),
            Event::Eof => {
                if !root_seen || !stack.is_empty() || video.is_some() {
                    return Err(SourceError::InvalidResponse);
                }
                break;
            }
            _ => {}
        }
    }
    root.insert("class".into(), Value::Array(classes));
    root.insert("list".into(), Value::Array(videos));
    Ok(Value::Object(root))
}

//! Rust WebDAV browsing and bounded subtitle reads. Server-provided hrefs may
//! never escape the configured origin/mount. XML entities/DTD are not fetched.

use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;
use std::fmt;
use tvbox_network::{
    CancellationToken, HttpMethod, NetworkClient, NetworkError, Request, ReqwestTransport,
    TransportError,
};
use url::Url;

pub const MAX_DAV_ENTRIES: usize = 2000;
pub const MAX_DAV_XML: usize = 4 * 1024 * 1024;
pub const MAX_DAV_SUBTITLE: usize = 8 * 1024 * 1024;
const PROPFIND: &[u8] = br#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:displayname/><d:resourcetype/><d:getcontentlength/><d:getcontenttype/></d:prop></d:propfind>"#;

#[derive(Clone, Debug)]
pub struct DavEntry {
    pub name: String,
    pub url: Url,
    pub directory: bool,
    pub size: Option<u64>,
    pub content_type: Option<String>,
}
#[derive(Debug)]
pub enum DavError {
    InvalidMount,
    OutsideMount,
    InvalidXml,
    Limit,
    Http(u16),
    EmptySubtitle,
    Network(NetworkError),
    Transport(TransportError),
}
impl fmt::Display for DavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WebDAV operation failed: {self:?}")
    }
}
impl std::error::Error for DavError {}
impl From<NetworkError> for DavError {
    fn from(error: NetworkError) -> Self {
        Self::Network(error)
    }
}

#[derive(Clone)]
pub struct WebDavClient {
    base: Url,
    authorization: Option<String>,
    transport: ReqwestTransport,
}
impl WebDavClient {
    /// Pass an explicitly configured Authorization header (e.g. Basic). It is
    /// never exposed in entry models, logs, cache names or serialized settings.
    pub fn new(base: &str, authorization: Option<String>) -> Result<Self, DavError> {
        let mut base = Url::parse(base).map_err(|_| DavError::InvalidMount)?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(DavError::InvalidMount);
        }
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        if let Some(auth) = &authorization {
            tvbox_network::Header::new("Authorization", auth)
                .map_err(|_| DavError::InvalidMount)?;
        }
        Ok(Self {
            base,
            authorization,
            transport: ReqwestTransport::new().map_err(DavError::Transport)?,
        })
    }
    pub fn root(&self) -> &Url {
        &self.base
    }
    pub fn resolve(&self, href: &str) -> Result<Url, DavError> {
        let mut target = self.base.join(href).map_err(|_| DavError::OutsideMount)?;
        target.set_fragment(None);
        let root = self.base.path().trim_end_matches('/');
        if target.origin() != self.base.origin()
            || !target.username().is_empty()
            || target.password().is_some()
            || !(target.path() == root || target.path().starts_with(self.base.path()))
        {
            return Err(DavError::OutsideMount);
        }
        for segment in target.path().split('/') {
            let decoded = percent_decode(segment)?;
            if decoded == b".." || decoded.iter().any(|byte| matches!(byte, b'/' | b'\\' | 0)) {
                return Err(DavError::OutsideMount);
            }
        }
        Ok(target)
    }
    pub fn list(
        &self,
        directory: &str,
        cancellation: CancellationToken,
    ) -> Result<Vec<DavEntry>, DavError> {
        let target = self.resolve(directory)?;
        let mut builder = Request::builder(target.as_str())?
            .method(HttpMethod::custom("PROPFIND")?)
            .header("Depth", "1")?
            .header("Accept", "application/xml, text/xml")?
            .header("Content-Type", "application/xml; charset=utf-8")?
            .body(PROPFIND.to_vec())?
            .max_response_body_bytes(MAX_DAV_XML)
            .cancellation_token(cancellation.clone());
        if let Some(auth) = &self.authorization {
            builder = builder.header("Authorization", auth)?;
        }
        let response = NetworkClient::new(self.transport.clone()).execute(builder.build()?)?;
        if !(200..=299).contains(&response.status()) {
            return Err(DavError::Http(response.status()));
        }
        self.parse_listing(response.body(), &target, &cancellation)
    }
    pub fn subtitle_bytes(
        &self,
        entry: &DavEntry,
        cancellation: CancellationToken,
    ) -> Result<Vec<u8>, DavError> {
        if entry.directory {
            return Err(DavError::EmptySubtitle);
        }
        let target = self.resolve(entry.url.as_str())?;
        let mut builder = Request::builder(target.as_str())?
            .max_response_body_bytes(MAX_DAV_SUBTITLE)
            .cancellation_token(cancellation);
        if let Some(auth) = &self.authorization {
            builder = builder.header("Authorization", auth)?;
        }
        let response = NetworkClient::new(self.transport.clone()).execute(builder.build()?)?;
        if !(200..=299).contains(&response.status()) {
            return Err(DavError::Http(response.status()));
        }
        if response.body().is_empty() {
            return Err(DavError::EmptySubtitle);
        }
        Ok(response.into_body())
    }
    pub fn parse_listing(
        &self,
        bytes: &[u8],
        current: &Url,
        cancellation: &CancellationToken,
    ) -> Result<Vec<DavEntry>, DavError> {
        if bytes.len() > MAX_DAV_XML {
            return Err(DavError::Limit);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| DavError::InvalidXml)?;
        let mut reader = NsReader::from_str(text);
        let mut depth = 0usize;
        let mut root_seen = false;
        let mut responses = 0usize;
        let mut events = 0usize;
        let mut entries = Vec::new();
        let mut item: Option<Item> = None;
        let mut prop: Option<Properties> = None;
        let mut capture: Option<&'static str> = None;
        let mut captured = String::new();
        loop {
            cancellation.check()?;
            events += 1;
            if events > 100_000 {
                return Err(DavError::Limit);
            }
            let (namespace, event) = reader
                .read_resolved_event()
                .map_err(|_| DavError::InvalidXml)?;
            let dav = matches!(&namespace, ResolveResult::Unbound)
                || matches!(&namespace, ResolveResult::Bound(namespace) if namespace.as_ref() == b"DAV:");
            let is_empty = matches!(&event, Event::Empty(_));
            match event {
                Event::Start(start) | Event::Empty(start) => {
                    let name = start.local_name();
                    let name = name.as_ref();
                    // Empty elements don't affect nesting; read their properties
                    // using the same handling path and close them immediately.
                    let empty = is_empty;
                    if depth == 0 {
                        if root_seen || !dav || name != b"multistatus" {
                            return Err(DavError::InvalidXml);
                        }
                        root_seen = true;
                    }
                    if !empty {
                        depth += 1;
                        if depth > 128 {
                            return Err(DavError::Limit);
                        }
                    }
                    if !dav {
                        continue;
                    }
                    match name {
                        b"response" if !empty => {
                            if item.is_some() {
                                return Err(DavError::InvalidXml);
                            }
                            responses += 1;
                            if responses > MAX_DAV_ENTRIES + 1 {
                                return Err(DavError::Limit);
                            }
                            item = Some(Item::default());
                        }
                        b"propstat" if item.is_some() && !empty => {
                            if prop.is_some() {
                                return Err(DavError::InvalidXml);
                            }
                            prop = Some(Properties::default());
                        }
                        b"collection" if item.is_some() => {
                            if let Some(prop) = &mut prop {
                                prop.directory = true;
                            } else if let Some(item) = &mut item {
                                item.properties.directory = true;
                            }
                        }
                        b"href" | b"displayname" | b"getcontentlength" | b"getcontenttype"
                        | b"status"
                            if item.is_some() && !empty =>
                        {
                            capture = Some(match name {
                                b"href" => "href",
                                b"displayname" => "displayname",
                                b"getcontentlength" => "getcontentlength",
                                b"getcontenttype" => "getcontenttype",
                                _ => "status",
                            });
                            captured.clear();
                        }
                        _ => {}
                    }
                }
                Event::Text(value) if capture.is_some() => {
                    let value = value.unescape().map_err(|_| DavError::InvalidXml)?;
                    if captured.len() + value.len() > 8192 {
                        return Err(DavError::Limit);
                    }
                    captured.push_str(&value);
                }
                Event::CData(value) if capture.is_some() => {
                    let value =
                        std::str::from_utf8(value.as_ref()).map_err(|_| DavError::InvalidXml)?;
                    if captured.len() + value.len() > 8192 {
                        return Err(DavError::Limit);
                    }
                    captured.push_str(value);
                }
                Event::End(end) => {
                    depth = depth.checked_sub(1).ok_or(DavError::InvalidXml)?;
                    if !dav {
                        continue;
                    }
                    let name = end.local_name();
                    let name = name.as_ref();
                    if capture.is_some_and(|field| field.as_bytes() == name) {
                        let field = capture.take().unwrap();
                        let item = item.as_mut().ok_or(DavError::InvalidXml)?;
                        if field == "href" {
                            item.href = std::mem::take(&mut captured);
                        } else if field == "status" {
                            let status = captured
                                .split_whitespace()
                                .nth(1)
                                .and_then(|code| code.parse::<u16>().ok())
                                .ok_or(DavError::InvalidXml)?;
                            if let Some(prop) = &mut prop {
                                prop.status = Some(status);
                            } else {
                                item.status = Some(status);
                            }
                        } else {
                            let properties = prop.as_mut().unwrap_or(&mut item.properties);
                            match field {
                                "displayname" => properties.name = captured.trim().to_string(),
                                "getcontentlength" => {
                                    properties.size = captured.trim().parse().ok()
                                }
                                "getcontenttype" => {
                                    properties.kind = Some(captured.trim().to_string())
                                }
                                _ => {}
                            }
                        }
                        captured.clear();
                    }
                    if name == b"propstat" {
                        if let Some(properties) = prop.take() {
                            if properties
                                .status
                                .map(|status| (200..=299).contains(&status))
                                .unwrap_or(true)
                            {
                                item.as_mut()
                                    .ok_or(DavError::InvalidXml)?
                                    .properties
                                    .merge(properties);
                            }
                        }
                    }
                    if name == b"response" {
                        let item = item.take().ok_or(DavError::InvalidXml)?;
                        if item
                            .status
                            .is_some_and(|status| !(200..=299).contains(&status))
                        {
                            continue;
                        }
                        if item.href.is_empty() {
                            continue;
                        }
                        let mut target = self.resolve(item.href.trim())?;
                        if target.path().trim_end_matches('/')
                            == current.path().trim_end_matches('/')
                            && target.origin() == current.origin()
                        {
                            continue;
                        }
                        if item.properties.directory && !target.path().ends_with('/') {
                            let path = format!("{}/", target.path());
                            target.set_path(&path);
                        }
                        let name = if item.properties.name.is_empty() {
                            let segment = target
                                .path_segments()
                                .and_then(|segments| {
                                    segments.filter(|part| !part.is_empty()).last()
                                })
                                .unwrap_or("");
                            String::from_utf8_lossy(&percent_decode(segment)?).into_owned()
                        } else {
                            item.properties.name
                        };
                        entries.push(DavEntry {
                            name,
                            url: target,
                            directory: item.properties.directory,
                            size: item.properties.size,
                            content_type: item.properties.kind,
                        });
                    }
                }
                Event::DocType(_) => return Err(DavError::InvalidXml),
                Event::Eof => {
                    if !root_seen || depth != 0 || item.is_some() {
                        return Err(DavError::InvalidXml);
                    }
                    break;
                }
                _ => {}
            }
        }
        entries.sort_by_cached_key(|entry| (!entry.directory, entry.name.to_lowercase()));
        Ok(entries)
    }
}
#[derive(Default)]
struct Item {
    href: String,
    properties: Properties,
    status: Option<u16>,
}
#[derive(Default)]
struct Properties {
    name: String,
    size: Option<u64>,
    kind: Option<String>,
    directory: bool,
    status: Option<u16>,
}
impl Properties {
    fn merge(&mut self, other: Self) {
        if !other.name.is_empty() {
            self.name = other.name;
        }
        if other.size.is_some() {
            self.size = other.size;
        }
        if other.kind.is_some() {
            self.kind = other.kind;
        }
        self.directory |= other.directory;
    }
}
fn percent_decode(value: &str) -> Result<Vec<u8>, DavError> {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(DavError::OutsideMount);
            }
            let hex = |byte: u8| (byte as char).to_digit(16).map(|value| value as u8);
            let a = hex(bytes[index + 1]).ok_or(DavError::OutsideMount)?;
            let b = hex(bytes[index + 2]).ok_or(DavError::OutsideMount)?;
            output.push(a * 16 + b);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    Ok(output)
}

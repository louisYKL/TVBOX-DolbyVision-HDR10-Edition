//! Bounded native application service owner. UI/native callbacks submit commands;
//! all disk/network/crawler operations run on the Rust service thread or QuickJS
//! owners. Results carry the UI generation and never touch Android objects.

use crate::api_source::{ApiOperation, ApiSource};
use crate::dom_host::DomHost;
use crate::host::NetworkStorageHost;
use crate::ui::{self, Item, Page};
use crate::ui_scene::UiCard;
use serde_json::Value;
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use tvbox_compat::crypto::{aes_bytes, decode_base64, CryptoContext};
use tvbox_compat::jar::{
    JarArtifact, JarCache, JarCall, JarOutput, JarPlatform, JarPool, JarReference, JarSource,
};
use tvbox_compat::{
    CancellationToken, Engine, QuickJsEntry, QuickJsForeground, QuickJsHost, QuickJsMethod,
    QuickJsOutput, QuickJsPool, QuickJsSource,
};
use tvbox_config::model::Subscription;
use tvbox_config::store::{JsonStore, StoreError};
use tvbox_config::user_state::UserStateStore;
use tvbox_network::{
    HttpMethod, LocalResponse, NetworkClient, RedirectPolicy, Request, ReqwestTransport, Transport,
};

const COMMAND_CAPACITY: usize = 8;
const EVENT_CAPACITY: usize = 8;
/// Built-in addresses used on a fresh installation. User supplied values and
/// an explicit empty value always take precedence over this address.
// The official 饭太硬 configuration is published by the qist/tvbox project
// and mirrored through its Cloudflare Pages endpoint. It is a direct JSON
// document, updated with the upstream source, and keeps relative JAR assets
// under the same origin for Android TV firmware that cannot reach GitHub raw.
pub const DEFAULT_SUBSCRIPTION_URL: &str = "https://qist.wyfc.qzz.io/fty.json";
/// Single built-in playlist of mainland China channels used on a fresh
/// installation. The jsDelivr mirror is maintained upstream and the parser
/// supplies Chinese groups when the playlist omits group-title metadata.
/// User supplied values and an explicit empty value take precedence.
pub const DEFAULT_LIVE_URL: &str = "http://193.123.86.190:14888/TV/iptv.php";

const MAX_WRAPPED_CONFIG_BYTES: usize = tvbox_config::MAX_DOCUMENT;

#[cfg(target_os = "android")]
fn runtime_android_log(message: &str) {
    crate::ndk::android_log(message);
}

#[cfg(not(target_os = "android"))]
fn runtime_android_log(_: &str) {}

fn legacy_config_url(value: &str) -> Result<(String, Option<String>), String> {
    let Some((base, key)) = value.split_once(";pk;") else {
        return Ok((legacy_clan_to_http(value), None));
    };
    if base.is_empty() || key.is_empty() || key.len() > 256 || key.contains(';') {
        return Err("订阅密钥无效".into());
    }
    let base = legacy_clan_to_http(base);
    if let Err(error) = tvbox_network::ValidatedUrl::new(&base) {
        runtime_android_log(&format!(
            "subscription URL validation failed {base}: {error}"
        ));
        return Err(error.to_string());
    }
    Ok((base, Some(key.to_owned())))
}

/// The legacy client exposes its private file server through `clan://` and
/// accepts `file://` as an alias. Convert those addresses before the Rust
/// HTTP layer validates a request. The native management server listens on
/// the same loopback port as the original implementation.
fn legacy_clan_to_http(value: &str) -> String {
    let normalized = value
        .strip_prefix("file://")
        .map(|path| return_value_with_prefix("clan://localhost/", path));
    let value = normalized.as_deref().unwrap_or(value);
    let Some(rest) = value.strip_prefix("clan://") else {
        return value.to_owned();
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() {
        return value.to_owned();
    }
    let authority = if authority.eq_ignore_ascii_case("localhost") {
        "127.0.0.1:9978"
    } else {
        authority
    };
    format!("http://{authority}/file/{}", path.trim_start_matches('/'))
}

fn return_value_with_prefix(prefix: &str, value: &str) -> String {
    let mut output = String::with_capacity(prefix.len().saturating_add(value.len()));
    output.push_str(prefix);
    output.push_str(value.trim_start_matches('/'));
    output
}

/// Public navigation pages sometimes wrap a raw GitHub URL in a proxy host.
/// The proxy certificate is unavailable on some Android 10 TV firmware even
/// though the origin is reachable. Keep the bounded discovery behavior while
/// removing only the known wrapper prefixes.
fn unwrap_navigation_proxy(value: &str) -> String {
    for (prefix, scheme) in [
        ("https://gh-proxy.net/https://", "https://"),
        ("https://ghproxy.net/https://", "https://"),
        ("http://gh-proxy.net/http://", "http://"),
        ("http://ghproxy.net/http://", "http://"),
    ] {
        if let Some(origin) = value.strip_prefix(prefix) {
            return return_value_with_prefix(scheme, origin);
        }
    }
    value.to_owned()
}

fn legacy_clan_content_fix(mut content: Vec<u8>) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(&content) else {
        return content;
    };
    if !text.contains("clan://") && !text.contains("file://") {
        return content;
    }
    let mut fixed = text.replace("clan://localhost/", "http://127.0.0.1:9978/file/");
    fixed = fixed.replace("file://", "http://127.0.0.1:9978/file/");
    if fixed.len() <= MAX_WRAPPED_CONFIG_BYTES {
        content = fixed.into_bytes();
    }
    content
}

fn legacy_live_source_url(value: &str, token: &CancellationToken) -> Result<String, String> {
    let value = if let Some(query) = value.strip_prefix("proxy://") {
        let encoded = url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "ext" || key == "url")
            .map(|(_, value)| value.into_owned())
            .ok_or("直播代理 URL 缺少地址")?;
        if encoded.starts_with("http://")
            || encoded.starts_with("https://")
            || encoded.starts_with("clan://")
            || encoded.starts_with("file://")
        {
            encoded
        } else {
            let context = CryptoContext::new(token);
            let decoded = decode_base64(&encoded, &context).map_err(|error| error.to_string())?;
            String::from_utf8(decoded).map_err(|_| "直播代理地址不是 UTF-8")?
        }
    } else {
        value.to_owned()
    };
    Ok(legacy_clan_to_http(&value))
}

fn legacy_right_pad(value: &str) -> Option<Vec<u8>> {
    let value = value.trim();
    if value.len() > 16 {
        return Some(value.as_bytes()[..16].to_vec());
    }
    let mut output = value.as_bytes().to_vec();
    output.resize(16, b'0');
    Some(output)
}

fn legacy_hex(value: &str) -> Result<Vec<u8>, String> {
    if value.is_empty() || value.len() % 2 != 0 || value.len() > MAX_WRAPPED_CONFIG_BYTES * 2 {
        return Err("加密订阅数据长度无效".into());
    }
    let mut output = Vec::with_capacity(value.len() / 2);
    let bytes = value.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or("加密订阅数据不是十六进制")?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or("加密订阅数据不是十六进制")?;
        output.push(((high << 4) | low) as u8);
    }
    Ok(output)
}

fn legacy_json_object(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .is_some_and(|value| value.is_object())
}

/// Decode the encrypted/base64 configuration envelopes accepted by the old
/// Java ApiConfig.FindResult helper. Plain JSON remains byte-for-byte intact.
fn legacy_config_content(
    input: &[u8],
    key: Option<&str>,
    token: &CancellationToken,
) -> Result<Vec<u8>, String> {
    if input.len() > MAX_WRAPPED_CONFIG_BYTES {
        return Err("订阅响应超过大小限制".into());
    }
    if legacy_json_object(input) {
        return Ok(input.to_vec());
    }
    let mut content = input.to_vec();
    let text = std::str::from_utf8(&content).map_err(|_| "订阅响应不是 UTF-8")?;
    let marker = text.as_bytes().windows(10).position(|window| {
        window[8..] == *b"**"
            && window[..8]
                .iter()
                .all(|byte| byte.is_ascii_alphabetic() || *byte == b'0')
    });
    if let Some(index) = marker {
        let encoded = &text[index + 10..];
        let context = CryptoContext::new(token);
        content = decode_base64(encoded, &context).map_err(|error| error.to_string())?;
    }
    if token.is_cancelled() {
        return Err("请求已取消".into());
    }
    let text = std::str::from_utf8(&content).map_err(|_| "订阅响应不是 UTF-8")?;
    if text.starts_with("2423") {
        let marker = text.find("2324").ok_or("加密订阅头无效")?;
        let end = text.len().checked_sub(26).ok_or("加密订阅头过短")?;
        if marker + 4 >= end {
            return Err("加密订阅数据为空".into());
        }
        let cipher = legacy_hex(&text[marker + 4..end])?;
        let decoded_header = legacy_hex(text)?;
        let header = std::str::from_utf8(&decoded_header).map_err(|_| "加密订阅头不是 UTF-8")?;
        let key_start = header.find("$#").ok_or("加密订阅密钥缺失")? + 2;
        let key_end = header[key_start..]
            .find("#$")
            .map(|offset| key_start + offset)
            .ok_or("加密订阅密钥缺失")?;
        let aes_key = legacy_right_pad(&header[key_start..key_end]).ok_or("加密订阅密钥无效")?;
        let iv_start = header.len().checked_sub(13).ok_or("加密订阅向量缺失")?;
        let iv = legacy_right_pad(&header[iv_start..]).ok_or("加密订阅向量无效")?;
        let context = CryptoContext::new(token);
        return aes_bytes(
            "AES/CBC/PKCS7",
            false,
            &cipher,
            &aes_key,
            Some(&iv),
            &context,
        )
        .map_err(|error| error.to_string());
    }
    if let Some(key) = key {
        let cipher = legacy_hex(text)?;
        let aes_key = legacy_right_pad(key).ok_or("订阅密钥无效")?;
        let context = CryptoContext::new(token);
        return aes_bytes("AES/ECB/PKCS7", false, &cipher, &aes_key, None, &context)
            .map_err(|error| error.to_string());
    }
    Ok(content)
}

/// Navigation pages used by several public TVBox addresses keep the actual
/// configuration URLs in `data-clipboard-text` attributes. Extract only those
/// bounded attributes and validate every candidate as an HTTP(S) URL. Generic
/// links, scripts and inline text are intentionally ignored.
fn navigation_candidates(input: &[u8], base_url: &str) -> Vec<String> {
    const MAX_CANDIDATES: usize = 32;
    let Ok(document) = std::str::from_utf8(input) else {
        return Vec::new();
    };
    if document.len() > MAX_WRAPPED_CONFIG_BYTES {
        return Vec::new();
    }
    let base = url::Url::parse(base_url).ok();
    let mut candidates = Vec::new();
    for (prefix, quote) in [
        ("data-clipboard-text=\"", '"'),
        ("data-clipboard-text='", '\''),
    ] {
        for (index, _) in document.match_indices(prefix) {
            let rest = &document[index + prefix.len()..];
            let Some(end) = rest.find(quote) else {
                continue;
            };
            let raw = &rest[..end];
            let value = raw
                .replace("&amp;", "&")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">");
            let value = unwrap_navigation_proxy(value.trim());
            let resolved = url::Url::parse(&value)
                .ok()
                .or_else(|| base.as_ref().and_then(|base| base.join(&value).ok()));
            let Some(resolved) = resolved else {
                continue;
            };
            if !matches!(resolved.scheme(), "http" | "https") {
                continue;
            }
            let candidate = resolved.to_string();
            let Ok(candidate) = tvbox_network::ValidatedUrl::new(&candidate) else {
                continue;
            };
            let candidate = candidate.as_str().to_owned();
            if candidate == base_url || candidates.iter().any(|item| item == &candidate) {
                continue;
            }
            candidates.push(candidate);
            if candidates.len() == MAX_CANDIDATES {
                return candidates;
            }
        }
    }
    // Several maintained navigation pages moved their interface list into an
    // inline JavaScript array. The legacy client accepted those pages because
    // it inspected the resolved WebView links. Accept bounded URL literals as
    // well, while requiring a configuration looking path so analytics, image,
    // stylesheet and script hosts are never queued as subscriptions.
    for prefix in ["http://", "https://"] {
        for (index, _) in document.match_indices(prefix) {
            if candidates.len() >= MAX_CANDIDATES {
                return candidates;
            }
            let rest = &document[index..];
            let end = rest
                .find(|character: char| {
                    character.is_whitespace()
                        || matches!(character, '\"' | '\'' | '<' | '>' | ')' | ']' | '`')
                })
                .unwrap_or(rest.len());
            let raw = rest[..end].replace("\\/", "/");
            let raw = unwrap_navigation_proxy(
                raw.trim_end_matches(|character| character == ';' || character == ','),
            );
            let Ok(parsed) = url::Url::parse(&raw) else {
                continue;
            };
            if !matches!(parsed.scheme(), "http" | "https") {
                continue;
            }
            let path = parsed.path().to_ascii_lowercase();
            let likely_config = path.ends_with(".json")
                || path.ends_with(".txt")
                || path.ends_with(".bmp")
                || path.ends_with("/tv")
                || path.contains("config")
                || path.contains("/api/");
            if !likely_config {
                continue;
            }
            let candidate = parsed.to_string();
            let Ok(candidate) = tvbox_network::ValidatedUrl::new(&candidate) else {
                continue;
            };
            let candidate = candidate.as_str().to_owned();
            if candidate == base_url || candidates.iter().any(|item| item == &candidate) {
                continue;
            }
            candidates.push(candidate);
        }
    }
    candidates
}

fn fetch_subscription(
    url: &str,
    http: &ReqwestTransport,
    token: &CancellationToken,
) -> Result<(String, Subscription), String> {
    const MAX_ATTEMPTS: usize = 9;
    let mut attempts = vec![url.to_owned()];
    let mut index = 0;
    let mut last_error = "订阅无效".to_owned();
    while index < attempts.len() && index < MAX_ATTEMPTS {
        if token.is_cancelled() {
            return Err("请求已取消".into());
        }
        let candidate = attempts[index].clone();
        index += 1;
        runtime_android_log(&format!("subscription candidate {candidate}"));
        let (request_url, config_key) = legacy_config_url(&candidate)?;
        let request = match Request::builder(&request_url) {
            Ok(request) => request,
            Err(error) => {
                runtime_android_log(&format!(
                    "subscription request URL invalid {request_url}: {error}"
                ));
                return Err(error.to_string());
            }
        }
        // Public TVBox subscription endpoints commonly redirect a short
        // HTTP address to a canonical host or HTTPS. Follow a small,
        // bounded chain for subscription discovery, including a host
        // change, just like the legacy client did.
        .redirect_policy(RedirectPolicy {
            max_redirects: 5,
            allow_cross_origin: true,
            preserve_method: false,
        })
        .max_response_body_bytes(tvbox_config::MAX_DOCUMENT)
        .cancellation_token(network_token(token))
        .build()
        .map_err(|error| error.to_string())?;
        let response = NetworkClient::new(http.clone())
            .execute(request)
            .map_err(|error| error.to_string())?;
        runtime_android_log(&format!(
            "subscription response {} {}",
            response.status(),
            response.url().as_str()
        ));
        if !(200..=299).contains(&response.status()) {
            last_error = format!("订阅返回 HTTP {}", response.status());
            continue;
        }
        // Resolve navigation links relative to the final URL after the bounded
        // redirect chain. Using the pre-redirect candidate breaks common
        // `/tv` endpoints that redirect to a different host or directory.
        let effective_url = response.url().as_str().to_owned();
        let body = legacy_clan_content_fix(legacy_config_content(
            response.body(),
            config_key.as_deref(),
            token,
        )?);
        match Subscription::parse(&effective_url, &body) {
            Ok(subscription) => return Ok((effective_url, subscription)),
            Err(error) => {
                last_error = format!("订阅无效: {error:?}");
                runtime_android_log(&format!("subscription parse failed: {error:?}"));
                if index == 1 && config_key.is_none() {
                    attempts.extend(navigation_candidates(&body, &effective_url));
                }
            }
        }
    }
    Err(last_error)
}
#[derive(Clone)]
pub enum Command {
    Startup,
    SearchSources,
    ToggleSearchSource(String),
    Subscription {
        url: String,
    },
    Configure {
        subscription_url: Option<String>,
        live_url: Option<String>,
    },
    Subtitle {
        url: String,
        headers: Value,
    },
    SubtitleSearch {
        query: String,
        page: u32,
    },
    SubtitleSearchDetail {
        url: String,
    },
    Live,
    LiveGroupIndex(usize),
    LiveSetting {
        key: String,
        value: Value,
    },
    LiveEpg {
        channel_name: String,
        group: String,
        epg_id: Option<String>,
    },
    LiveUrl(String),
    Sources,
    Home {
        source: String,
    },
    Catalog {
        source: String,
        id: String,
        page: u32,
        filters: Value,
    },
    Detail {
        source: String,
        id: String,
    },
    SearchAll {
        keyword: String,
    },
    /// Load the bounded local search panel without contacting providers.
    SearchHistory,
    Search {
        source: String,
        keyword: String,
    },
    Play {
        source: String,
        flag: String,
        id: String,
        video_id: String,
        title: String,
        play_index: usize,
        previous_id: Option<String>,
        next_id: Option<String>,
    },
    SpecialPlayback {
        source: String,
        url: String,
        title: String,
    },
    History(tvbox_config::user_state::LibraryRecord),
    Library {
        favorites: bool,
    },
    Settings,
    Setting {
        key: String,
        value: Value,
    },
    AddressHistory {
        kind: ui::InputKind,
    },
    RemoveAddressHistory {
        kind: ui::InputKind,
        value: String,
        protected: String,
    },
    ApplyLiveHistory(String),
    Form {
        kind: crate::ui_form::FormKind,
        active: usize,
        value: Option<String>,
    },
    WebDavConfigure {
        base: String,
        username: String,
        password: String,
    },
    WebDavSetting {
        field: String,
        value: String,
    },
    Favorite {
        source: String,
        id: String,
        title: String,
        poster: String,
    },
    RemoveLibrary {
        favorites: bool,
        source: String,
        id: String,
    },
    ClearLibrary {
        favorites: bool,
    },
    DavMedia {
        url: String,
        title: String,
    },
    RemotePush {
        host: String,
        url: String,
        headers: Value,
    },
    RemoteDiscover,
    WebDav {
        directory: String,
        mode: crate::ui_webdav::DavMode,
    },
    DavSelect {
        listing: Arc<crate::ui_webdav::DavListing>,
        index: usize,
    },
}
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Command")
            .field("variant", &std::mem::discriminant(self))
            .finish_non_exhaustive()
    }
}
impl Command {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::ToggleSearchSource(source) => source.capacity(),
            Self::Subtitle { url, headers } => url.capacity() + crate::footprint::json(headers),
            Self::SubtitleSearch { query, .. } => query.capacity(),
            Self::SubtitleSearchDetail { url } => url.capacity(),
            Self::Subscription { url } | Self::LiveUrl(url) => url.capacity(),
            Self::Configure {
                subscription_url,
                live_url,
            } => subscription_url
                .as_ref()
                .map_or(0, String::capacity)
                .saturating_add(live_url.as_ref().map_or(0, String::capacity)),
            Self::Home { source } => source.capacity(),
            Self::Catalog {
                source,
                id,
                filters,
                ..
            } => source.capacity() + id.capacity() + crate::footprint::json(filters),
            Self::Detail { source, id } => source.capacity() + id.capacity(),
            Self::SearchAll { keyword } => keyword.capacity(),
            Self::SearchHistory => 0,
            Self::Search { source, keyword } => source.capacity() + keyword.capacity(),
            Self::Play {
                source,
                flag,
                id,
                video_id,
                title,
                play_index: _,
                previous_id,
                next_id,
            } => {
                source.capacity()
                    + flag.capacity()
                    + id.capacity()
                    + video_id.capacity()
                    + title.capacity()
                    + previous_id.as_ref().map_or(0, String::capacity)
                    + next_id.as_ref().map_or(0, String::capacity)
            }
            Self::SpecialPlayback { source, url, title } => {
                source.capacity() + url.capacity() + title.capacity()
            }
            Self::History(record) => {
                record.source.capacity()
                    + record.id.capacity()
                    + record.title.capacity()
                    + record.poster.capacity()
            }
            Self::Setting { key, value } => {
                key.capacity().saturating_add(crate::footprint::json(value))
            }
            Self::ApplyLiveHistory(value) => value.capacity(),
            Self::LiveGroupIndex(_) => 0,
            Self::LiveSetting { key, value } => {
                key.capacity().saturating_add(crate::footprint::json(value))
            }
            Self::LiveEpg {
                channel_name,
                group,
                epg_id,
            } => channel_name
                .capacity()
                .saturating_add(group.capacity())
                .saturating_add(epg_id.as_ref().map_or(0, String::capacity)),
            Self::RemoveAddressHistory {
                value, protected, ..
            } => value.capacity().saturating_add(protected.capacity()),
            Self::Form { value, .. } => value.as_ref().map_or(0, String::capacity),
            Self::WebDavConfigure {
                base,
                username,
                password,
            } => base
                .capacity()
                .saturating_add(username.capacity())
                .saturating_add(password.capacity()),
            Self::WebDavSetting { field, value } => field.capacity() + value.capacity(),
            Self::Favorite {
                source,
                id,
                title,
                poster,
            } => source.capacity() + id.capacity() + title.capacity() + poster.capacity(),
            Self::RemoveLibrary { source, id, .. } => source.capacity() + id.capacity(),
            Self::DavMedia { url, title } => url.capacity() + title.capacity(),
            Self::RemotePush { host, url, headers } => {
                host.capacity() + url.capacity() + crate::footprint::json(headers)
            }
            Self::WebDav { directory, .. } => directory.capacity(),
            Self::DavSelect { listing, .. } => listing.retained_bytes(),
            _ => 0,
        })
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveOptions {
    pub cross_group: bool,
    pub channel_reverse: bool,
    pub group_index: usize,
    pub show_time: bool,
    pub show_net_speed: bool,
    pub connect_timeout: u64,
    pub player_type: u64,
}
#[derive(Clone)]
pub enum Event {
    WebDav {
        generation: u64,
        listing: Arc<crate::ui_webdav::DavListing>,
    },
    DavPlayback {
        generation: u64,
        result: Value,
        subtitle: Option<crate::subtitle::SubtitleHandle>,
        message: String,
    },
    DavSubtitle {
        generation: u64,
        track: crate::subtitle::SubtitleHandle,
        label: String,
    },
    AddressHistory {
        generation: u64,
        config: crate::ui_address_history::AddressHistoryConfig,
    },
    LiveHistoryApplied {
        generation: u64,
        value: String,
    },
    LiveEpg {
        generation: u64,
        channel_name: String,
        title: Option<String>,
    },
    Form {
        generation: u64,
        config: crate::ui_form::FormConfig,
    },
    WebDavSaved {
        generation: u64,
    },
    Home {
        generation: u64,
        data: ui::HomeData,
        message: String,
    },
    Detail {
        generation: u64,
        model: ui::DetailModel,
    },
    Favorite {
        generation: u64,
        source: String,
        id: String,
        added: bool,
    },
    Subtitle {
        generation: u64,
        track: crate::subtitle::SubtitleHandle,
    },
    Notice {
        generation: u64,
        message: String,
    },
    Items {
        generation: u64,
        page: Page,
        source: Option<String>,
        title: String,
        items: Vec<Item>,
        message: String,
        wallpaper: Option<String>,
        live_options: Option<LiveOptions>,
    },
    Player {
        generation: u64,
        source: String,
        result: Value,
    },
    Error {
        generation: u64,
        message: String,
    },
}
impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Playback headers/form drafts/address tokens must not enter diagnostics.
        f.debug_struct("Event")
            .field("variant", &std::mem::discriminant(self))
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}
impl Event {
    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(match self {
            Self::WebDav { listing, .. } => listing.retained_bytes(),
            Self::DavPlayback {
                result,
                subtitle,
                message,
                ..
            } => crate::footprint::json(result)
                .saturating_add(
                    subtitle
                        .as_ref()
                        .map_or(0, crate::subtitle::SubtitleHandle::retained_bytes),
                )
                .saturating_add(message.capacity()),
            Self::DavSubtitle { track, label, .. } => {
                track.retained_bytes().saturating_add(label.capacity())
            }
            Self::AddressHistory { config, .. } => config.retained_bytes(),
            Self::LiveHistoryApplied { value, .. } => value.capacity(),
            Self::LiveEpg {
                channel_name,
                title,
                ..
            } => channel_name
                .capacity()
                .saturating_add(title.as_ref().map_or(0, String::capacity)),
            Self::Form { config, .. } => config.retained_bytes(),
            Self::WebDavSaved { .. } => 0,
            Self::Home { data, message, .. } => {
                data.retained_bytes().saturating_add(message.capacity())
            }
            Self::Detail { model, .. } => model.retained_bytes(),
            Self::Favorite { source, id, .. } => source.capacity().saturating_add(id.capacity()),
            Self::Subtitle { track, .. } => track.retained_bytes(),
            Self::Notice { message, .. } | Self::Error { message, .. } => message.capacity(),
            Self::Player { source, result, .. } => source
                .capacity()
                .saturating_add(crate::footprint::json(result)),
            Self::Items {
                source,
                title,
                items,
                message,
                wallpaper,
                ..
            } => source
                .as_ref()
                .map(String::capacity)
                .unwrap_or(0)
                .saturating_add(title.capacity())
                .saturating_add(message.capacity())
                .saturating_add(wallpaper.as_ref().map_or(0, String::capacity))
                .saturating_add(items.capacity() * std::mem::size_of::<Item>())
                .saturating_add(
                    items
                        .iter()
                        .map(Item::retained_bytes)
                        .fold(0usize, usize::saturating_add),
                ),
        })
    }
    pub fn generation(&self) -> u64 {
        match self {
            Self::WebDav { generation, .. }
            | Self::DavPlayback { generation, .. }
            | Self::DavSubtitle { generation, .. }
            | Self::AddressHistory { generation, .. }
            | Self::LiveHistoryApplied { generation, .. }
            | Self::LiveEpg { generation, .. }
            | Self::Form { generation, .. }
            | Self::WebDavSaved { generation }
            | Self::Home { generation, .. }
            | Self::Detail { generation, .. }
            | Self::Favorite { generation, .. }
            | Self::Subtitle { generation, .. }
            | Self::Notice { generation, .. }
            | Self::Items { generation, .. }
            | Self::Player { generation, .. }
            | Self::Error { generation, .. } => *generation,
        }
    }
}
#[derive(Debug)]
pub enum SubmitError {
    Busy,
    Closed,
}
struct Job {
    generation: u64,
    command: Command,
    cancellation: CancellationToken,
    _bytes: tvbox_compat::resources::BytePermit,
}
struct BufferedEvent {
    event: Event,
    _bytes: tvbox_compat::resources::BytePermit,
}
struct Shared {
    stop: AtomicBool,
    generation: AtomicU64,
    active: Mutex<Option<CancellationToken>>,
    events: Mutex<VecDeque<BufferedEvent>>,
    command_bytes: tvbox_compat::resources::ByteBudget,
    event_bytes: tvbox_compat::resources::ByteBudget,
    wake: Arc<dyn Fn() + Send + Sync>,
}
pub struct Runtime {
    sender: Option<SyncSender<Job>>,
    shared: Arc<Shared>,
    proxy: crate::proxy::ProxyBridge,
}

const MAX_BACKUP_BUNDLES: usize = 5;
const MAX_RUNTIME_BACKUP_BYTES: usize = tvbox_config::MAX_DOCUMENT;
impl Runtime {
    /// Share the bounded proxy registry with the local management server. The
    /// returned handle carries the same per-process capability and does not
    /// duplicate a listener or worker pool.
    pub fn proxy_bridge(&self) -> crate::proxy::ProxyBridge {
        self.proxy.clone()
    }
    pub fn new(directory: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        Self::with_jar_platform(directory, wake, None)
    }
    pub fn with_jar_platform(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
    ) -> std::io::Result<Self> {
        Self::with_android_platform(directory, wake, platform, None)
    }
    pub fn with_android_platform(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
        default_python_interpreter: Option<PathBuf>,
    ) -> std::io::Result<Self> {
        Self::with_native_platform_and_python(
            directory,
            wake,
            platform,
            crate::proxy::ProxyBridge::new()?,
            default_python_interpreter,
            None,
        )
    }
    /// The service worker, scripts, API sources and poster workers share one
    /// transport pool. No additional per-page reqwest runtime is constructed.
    pub fn with_android_http(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
        default_python_interpreter: Option<PathBuf>,
        http: ReqwestTransport,
    ) -> std::io::Result<Self> {
        Self::with_native_platform_and_python(
            directory,
            wake,
            platform,
            crate::proxy::ProxyBridge::new()?,
            default_python_interpreter,
            Some(http),
        )
    }
    pub fn with_native_platform(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
        proxy: crate::proxy::ProxyBridge,
    ) -> std::io::Result<Self> {
        Self::with_native_platform_and_python(directory, wake, platform, proxy, None, None)
    }
    fn with_native_platform_and_python(
        directory: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        platform: Option<JarPlatform>,
        proxy: crate::proxy::ProxyBridge,
        default_python_interpreter: Option<PathBuf>,
        http: Option<ReqwestTransport>,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = sync_channel::<Job>(COMMAND_CAPACITY);
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            generation: AtomicU64::new(1),
            active: Mutex::new(None),
            events: Mutex::new(VecDeque::with_capacity(EVENT_CAPACITY)),
            command_bytes: tvbox_compat::resources::ByteBudget::new(8 * 1024 * 1024),
            event_bytes: tvbox_compat::resources::ByteBudget::new(16 * 1024 * 1024),
            wake,
        });
        let worker = Arc::clone(&shared);
        let worker_proxy = proxy.clone();
        thread::Builder::new()
            .name("tvbox-native-services".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let mut backend = match Backend::new(
                    &directory,
                    platform,
                    worker_proxy,
                    default_python_interpreter,
                    http,
                ) {
                    Ok(backend) => backend,
                    Err(error) => {
                        publish(
                            &worker,
                            Event::Error {
                                generation: 1,
                                message: error,
                            },
                        );
                        return;
                    }
                };
                while let Ok(job) = receiver.recv() {
                    if worker.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let auxiliary =
                        matches!(job.command, Command::History(_) | Command::LiveEpg { .. });
                    let ready = {
                        let _guard = worker.active.lock().unwrap_or_else(|p| p.into_inner());
                        !worker.stop.load(Ordering::Acquire)
                            && (auxiliary
                                || worker.generation.load(Ordering::Acquire) == job.generation)
                            && !job.cancellation.is_cancelled()
                    };
                    if !ready {
                        continue;
                    }
                    let result = backend.run(job.generation, job.command, &job.cancellation);
                    let _guard = worker.active.lock().unwrap_or_else(|p| p.into_inner());
                    if job.cancellation.is_cancelled()
                        || (!auxiliary
                            && worker.generation.load(Ordering::Acquire) != job.generation)
                    {
                        continue;
                    }
                    let event = match result {
                        Ok(event) => event,
                        Err(message) => Event::Error {
                            generation: job.generation,
                            message,
                        },
                    };
                    publish(&worker, event);
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            shared,
            proxy,
        })
    }
    /// New UI work cancels older work before it can publish results. Admission is
    /// nonblocking; a full queue returns Busy rather than blocking remote input.
    pub fn submit(&self, generation: u64, command: Command) -> Result<(), SubmitError> {
        let sender = self.sender.as_ref().ok_or(SubmitError::Closed)?;
        let cancellation = CancellationToken::new();
        let bytes = self
            .shared
            .command_bytes
            .try_acquire(command.retained_bytes())
            .map_err(|_| SubmitError::Busy)?;
        let mut active = match self.shared.active.try_lock() {
            Ok(active) => active,
            Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(SubmitError::Busy),
        };
        match sender.try_send(Job {
            generation,
            command,
            cancellation: cancellation.clone(),
            _bytes: bytes,
        }) {
            Ok(()) => {
                if let Some(previous) = active.replace(cancellation) {
                    previous.cancel();
                }
                self.shared.generation.store(generation, Ordering::Release);
                Ok(())
            }
            Err(TrySendError::Full(_)) => Err(SubmitError::Busy),
            Err(TrySendError::Disconnected(_)) => Err(SubmitError::Closed),
        }
    }
    /// Submit a non-blocking result such as EPG metadata without replacing the
    /// active page task or advancing the UI generation.
    pub fn submit_auxiliary(&self, generation: u64, command: Command) -> Result<(), SubmitError> {
        let sender = self.sender.as_ref().ok_or(SubmitError::Closed)?;
        let cancellation = CancellationToken::new();
        let bytes = self
            .shared
            .command_bytes
            .try_acquire(command.retained_bytes())
            .map_err(|_| SubmitError::Busy)?;
        sender
            .try_send(Job {
                generation,
                command,
                cancellation,
                _bytes: bytes,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => SubmitError::Busy,
                TrySendError::Disconnected(_) => SubmitError::Closed,
            })
    }
    pub fn record_history(
        &self,
        generation: u64,
        record: tvbox_config::user_state::LibraryRecord,
    ) -> Result<(), SubmitError> {
        let sender = self.sender.as_ref().ok_or(SubmitError::Closed)?;
        let command = Command::History(record);
        let bytes = self
            .shared
            .command_bytes
            .try_acquire(command.retained_bytes())
            .map_err(|_| SubmitError::Busy)?;
        sender
            .try_send(Job {
                generation,
                command,
                cancellation: CancellationToken::new(),
                _bytes: bytes,
            })
            .map_err(|error| match error {
                TrySendError::Full(_) => SubmitError::Busy,
                TrySendError::Disconnected(_) => SubmitError::Closed,
            })
    }
    pub fn cancel(&self, generation: u64) {
        self.shared.generation.store(generation, Ordering::Release);
        if let Some(token) = self
            .shared
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            token.cancel();
        }
    }
    pub fn try_event(&self) -> Option<Event> {
        self.shared
            .events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front()
            .map(|buffered| buffered.event)
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.proxy.close();
        self.shared.stop.store(true, Ordering::Release);
        self.cancel(u64::MAX);
        self.sender.take();
    }
}
fn publish(shared: &Shared, event: Event) {
    if shared.stop.load(Ordering::Acquire) {
        return;
    }
    let mut events = shared.events.lock().unwrap_or_else(|p| p.into_inner());
    if events.len() == EVENT_CAPACITY {
        events.pop_front();
    }
    let mut event = event;
    let size = event.retained_bytes();
    let bytes = loop {
        if let Ok(permit) = shared.event_bytes.try_acquire(size) {
            break Some(permit);
        }
        if events.pop_front().is_none() {
            break None;
        }
    };
    let permit = if let Some(permit) = bytes {
        permit
    } else {
        event = Event::Error {
            generation: event.generation(),
            message: "应用结果超过内存预算".into(),
        };
        match shared.event_bytes.try_acquire(event.retained_bytes()) {
            Ok(permit) => permit,
            Err(_) => return,
        }
    };
    events.push_back(BufferedEvent {
        event,
        _bytes: permit,
    });
    drop(events);
    (shared.wake)();
}
fn network_token(token: &CancellationToken) -> tvbox_network::CancellationToken {
    let token = token.clone();
    tvbox_network::CancellationToken::with_observer(move || token.is_cancelled())
}
fn item(title: impl Into<String>, subtitle: impl Into<String>, action: ui::Action) -> Item {
    Item {
        card: UiCard::glass(
            title.into().chars().take(256).collect::<String>(),
            subtitle.into().chars().take(128).collect::<String>(),
        ),
        action,
    }
}

enum Scripts {
    Pool(Arc<QuickJsPool>),
    Foreground(QuickJsForeground),
}
impl Scripts {
    fn capacity(&self) -> usize {
        match self {
            Self::Pool(pool) => pool.worker_count() * tvbox_compat::MAX_QUICKJS_CONTEXTS_PER_WORKER,
            Self::Foreground(_) => tvbox_compat::MAX_QUICKJS_CONTEXTS_PER_WORKER,
        }
    }
    fn unload(&mut self, id: &str, token: CancellationToken) -> Result<(), String> {
        match self {
            Self::Pool(pool) => pool.unload(id, token).and_then(|task| task.wait()),
            Self::Foreground(owner) => owner.unload(id, token),
        }
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
    fn load(
        &mut self,
        id: &str,
        source: QuickJsSource,
        token: CancellationToken,
    ) -> Result<(), String> {
        match self {
            Self::Pool(pool) => pool.load(id, source, token).and_then(|task| task.wait()),
            Self::Foreground(owner) => owner.load(id, source, token),
        }
        .map(|_| ())
        .map_err(|error| error.to_string())
    }
    fn call(
        &mut self,
        id: &str,
        method: QuickJsMethod,
        token: CancellationToken,
    ) -> Result<QuickJsOutput, tvbox_compat::QuickJsError> {
        match self {
            Self::Pool(pool) => pool.call(id, method, token).and_then(|task| task.wait()),
            Self::Foreground(owner) => owner.call(id, method, token),
        }
    }
}
fn js_json(output: QuickJsOutput) -> Result<Value, String> {
    match output {
        QuickJsOutput::Json(Value::String(text)) => {
            serde_json::from_str(&text).map_err(|error| error.to_string())
        }
        QuickJsOutput::Json(value) => Ok(value),
        QuickJsOutput::Undefined => Err("JS 来源未返回数据".into()),
    }
}

fn normalize_search_history(value: &str) -> Option<String> {
    let normalized = value
        .replace("<hl>", "")
        .replace("</hl>", "")
        .replace(['《', '》'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let normalized = normalized.chars().take(512).collect::<String>();
    if normalized.is_empty() {
        return None;
    }
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.contains("127.0.0.1")
        || lower.contains("localhost")
        || lower.contains("/proxy/play/")
        || lower.contains("url=")
        || normalized
            .chars()
            .all(|character| character.is_ascii_punctuation() || character.is_whitespace())
    {
        return None;
    }
    Some(normalized)
}

fn dav_authorization(
    settings: &Value,
    token: &CancellationToken,
) -> Result<Option<String>, String> {
    if let Some(auth) = settings.get("authorization").and_then(Value::as_str) {
        tvbox_network::Header::new("Authorization", auth).map_err(|error| error.to_string())?;
        return Ok(Some(auth.to_owned()));
    }
    let user = settings
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let password = settings
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("");
    if user.contains(':') {
        return Err("WebDAV Basic 用户名不能含冒号".into());
    }
    if user.is_empty() && password.is_empty() {
        return Ok(None);
    }
    let context = tvbox_compat::crypto::CryptoContext::new(token);
    Ok(Some(format!(
        "Basic {}",
        tvbox_compat::crypto::encode_base64(format!("{user}:{password}").as_bytes(), &context)
            .map_err(|error| error.to_string())?
    )))
}

struct Backend {
    configuration: JsonStore,
    user: UserStateStore,
    http: ReqwestTransport,
    subscription: Option<Arc<Subscription>>,
    apis: HashMap<String, ApiSource>,
    scripts: Option<Scripts>,
    host: Arc<dyn QuickJsHost>,
    loaded: HashSet<String>,
    modules: HashMap<String, QuickJsSource>,
    jar_platform: Option<JarPlatform>,
    jars: Option<Arc<JarPool>>,
    jar_cache: JarCache,
    jar_sources: HashMap<String, JarSource>,
    directory: PathBuf,
    default_python_interpreter: Option<PathBuf>,
    python: Option<tvbox_compat::PythonUdsPool>,
    python_sources: HashSet<String>,
    jar_artifacts: HashMap<String, JarArtifact>,
    proxy: crate::proxy::ProxyBridge,
    m3u8_source: Option<String>,
    hot_words: Option<(std::time::Instant, Vec<String>)>,
    home_hot: Option<(u64, Vec<ui::Item>)>,
}
impl Backend {
    fn wallpaper_url(&self) -> Result<Option<String>, String> {
        Ok(self
            .user
            .setting("wallpaper")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| !value.is_empty()))
    }
    fn new(
        directory: &Path,
        platform: Option<JarPlatform>,
        proxy: crate::proxy::ProxyBridge,
        default_python_interpreter: Option<PathBuf>,
        http: Option<ReqwestTransport>,
    ) -> Result<Self, String> {
        let configuration = JsonStore::open(
            directory,
            "rust-runtime.json",
            tvbox_config::store::MAX_STORE_BYTES,
        )
        .map_err(|error| error.to_string())?;
        let user = UserStateStore::open(directory).map_err(|error| error.to_string())?;
        // Import a user supplied JSON export once before reading the new Rust
        // state. The importer is bounded and never overwrites an existing
        // state document, so an interrupted first launch can be retried.
        let _ = user.import_legacy_directory(directory);
        let user = match user.ensure_defaults() {
            Ok(()) => user,
            Err(StoreError::Json(_) | StoreError::TooLarge | StoreError::InvalidDocument) => {
                // Preserve a damaged state file for recovery, then start with
                // a clean schema so one bad preference cannot block launch.
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_secs())
                    .unwrap_or(0);
                let original = directory.join("rust-user-state.json");
                let backup = directory.join(format!(
                    "rust-user-state.corrupt-{stamp}-{}.json",
                    std::process::id()
                ));
                std::fs::rename(&original, &backup).map_err(|error| error.to_string())?;
                let fresh = UserStateStore::open(directory).map_err(|error| error.to_string())?;
                fresh.ensure_defaults().map_err(|error| error.to_string())?;
                fresh
            }
            Err(error) => return Err(error.to_string()),
        };
        // Room migration stores auxiliary source tables as bounded arrays.
        // Rehydrate the first usable URL when no explicit Rust value exists,
        // preserving the old app's immediate live entry after upgrade.
        let legacy_url = |setting: &str, keys: &[&str]| -> Option<String> {
            let value = user.setting(setting).ok().flatten()?;
            let rows = value.as_array()?;
            rows.iter().find_map(|row| {
                let object = row.as_object()?;
                keys.iter().find_map(|key| {
                    object
                        .get(*key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .and_then(|text| {
                            if text.len() > 8192 {
                                return None;
                            }
                            let parsed = url::Url::parse(text).ok()?;
                            if matches!(parsed.scheme(), "http" | "https") {
                                Some(text.to_owned())
                            } else {
                                None
                            }
                        })
                })
            })
        };
        let live_missing = user
            .setting("live_url")
            .ok()
            .flatten()
            .and_then(|value| value.as_str().map(str::trim).map(str::is_empty))
            .unwrap_or(true);
        let api_missing = user
            .setting("api_url")
            .ok()
            .flatten()
            .and_then(|value| value.as_str().map(str::trim).map(str::is_empty))
            .unwrap_or(true);
        let mut migrated = Vec::new();
        if live_missing {
            if let Some(url) =
                legacy_url("legacy_local_live", &["url", "live_url", "api", "address"])
            {
                migrated.push(("live_url".into(), Value::String(url.clone())));
                migrated.push(("live_api_url".into(), Value::String(url)));
            }
        }
        if api_missing {
            if let Some(url) =
                legacy_url("legacy_local_source", &["url", "api_url", "api", "address"])
            {
                migrated.push(("api_url".into(), Value::String(url)));
            }
        }
        if !migrated.is_empty() {
            user.set_settings(migrated)
                .map_err(|error| error.to_string())?;
        }
        let http = match http {
            Some(http) => http,
            None => ReqwestTransport::new().map_err(|error| error.to_string())?,
        };
        let doh = user
            .setting("doh_url")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| !value.is_empty());
        let http = http.with_doh_url(doh).map_err(|error| error.to_string())?;
        let host: Arc<dyn QuickJsHost> =
            Arc::new(tvbox_compat::crypto_host::CryptoHost::new(DomHost::new(
                NetworkStorageHost::with_http(directory, None, http.clone())
                    .map_err(|error| error.to_string())?
                    .with_proxy(proxy.access()),
            )));
        let mut backend = Self {
            configuration,
            user,
            http,
            subscription: None,
            apis: HashMap::new(),
            scripts: None,
            host,
            loaded: HashSet::new(),
            modules: HashMap::new(),
            jar_platform: platform,
            jars: None,
            jar_cache: JarCache::new(directory.join("rust-jar-cache"))
                .map_err(|error| error.to_string())?,
            jar_sources: HashMap::new(),
            directory: directory.to_path_buf(),
            default_python_interpreter,
            python: None,
            python_sources: HashSet::new(),
            jar_artifacts: HashMap::new(),
            proxy,
            m3u8_source: None,
            hot_words: None,
            home_hot: None,
        };
        // A truncated or manually edited runtime cache must not prevent the
        // application from starting. Keep the file for forensic recovery and
        // let the next successful subscription write replace it atomically.
        let stored = match backend.configuration.read() {
            Ok(value) => value,
            Err(StoreError::Json(_) | StoreError::TooLarge) => None,
            Err(error) => return Err(error.to_string()),
        };
        if let Some(stored) = stored {
            // A damaged cache must not prevent NativeActivity from starting.
            // Leave the subscription empty so Startup can retry the stored URL
            // (or the built-in default) and report a recoverable UI message.
            let url = stored
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty());
            let parsed = url.and_then(|url| {
                let document = stored.get("subscription")?;
                let bytes = serde_json::to_vec(document).ok()?;
                Subscription::parse(url, &bytes).ok()
            });
            if let Some(subscription) = parsed {
                if backend
                    .user
                    .setting("wallpaper")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .is_none_or(|value| value.is_empty())
                {
                    if let Some(wallpaper) = subscription.wallpaper() {
                        let _ = backend
                            .user
                            .set_setting("wallpaper", Value::String(wallpaper.to_owned()));
                    }
                }
                backend.subscription = Some(Arc::new(subscription));
            } else {
                runtime_android_log(
                    "stored subscription cache is invalid; will recover on Startup",
                );
            }
        }
        Ok(backend)
    }
    fn ensure_scripts(&mut self) -> Result<(), String> {
        if self.scripts.is_none() {
            let cores = thread::available_parallelism()
                .map(|value| value.get())
                .unwrap_or(1);
            self.scripts = Some(if cores > 1 {
                Scripts::Pool(Arc::new(
                    QuickJsPool::for_cores(cores, Arc::clone(&self.host))
                        .map_err(|error| error.to_string())?,
                ))
            } else {
                Scripts::Foreground(
                    QuickJsForeground::new(Arc::clone(&self.host))
                        .map_err(|error| error.to_string())?,
                )
            });
        }
        Ok(())
    }
    fn remember_history(&self, key: &str, value: &str, limit: usize) -> Result<(), String> {
        if value.is_empty() || limit == 0 {
            return Ok(());
        }
        let mut history = self
            .user
            .setting(key)
            .map_err(|error| error.to_string())?
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default();
        if matches!(key, "api_history" | "live_api_history")
            && history.iter().any(|entry| entry.as_str() == Some(value))
        {
            // The original API/live helper preserves the position of an existing
            // address. Search history deliberately keeps its separate recency rule.
            if history.len() <= limit {
                return Ok(());
            }
            history.truncate(limit);
        } else {
            history.retain(|entry| entry.as_str() != Some(value));
            history.truncate(limit.saturating_sub(1));
            history.insert(0, Value::String(value.to_owned()));
        }
        self.user
            .set_setting(key, Value::Array(history))
            .map_err(|error| error.to_string())
    }
    fn history_limit(&self) -> Result<usize, String> {
        let index = self
            .user
            .setting("history_num")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.as_u64())
            .unwrap_or(0);
        Ok(match index {
            1 => 50,
            2 => 100,
            _ => 30,
        })
    }
    fn configured_live_url(&self) -> Result<Option<String>, String> {
        // An explicit empty Rust value is a clear. A malformed value from an
        // older build must not poison the live page, so fall back to a valid
        // legacy alias before allowing the built in source to be selected.
        let primary = self
            .user
            .setting("live_url")
            .map_err(|error| error.to_string())?;
        let legacy = self
            .user
            .setting("live_api_url")
            .map_err(|error| error.to_string())?;
        let valid = |value: Option<Value>| {
            value
                .and_then(|value| value.as_str().map(str::trim).map(str::to_owned))
                .filter(|value| !value.is_empty())
                .filter(|value| tvbox_network::ValidatedUrl::new(value).is_ok())
        };
        Ok(valid(primary).or_else(|| {
            valid(legacy).filter(|_| {
                // Preserve the explicit clear semantics when live_url exists but
                // is empty. A missing or malformed primary may use the alias.
                self.user
                    .setting("live_url")
                    .ok()
                    .flatten()
                    .and_then(|value| value.as_str().map(str::trim).map(str::to_owned))
                    .is_none_or(|value| !value.is_empty())
            })
        }))
    }
    fn live_url_is_unconfigured(&self) -> Result<bool, String> {
        if self.configured_live_url()?.is_some() {
            return Ok(false);
        }
        let explicit_empty = ["live_url", "live_api_url"].into_iter().any(|key| {
            self.user
                .setting(key)
                .ok()
                .flatten()
                .and_then(|value| value.as_str().map(str::trim).map(str::to_owned))
                .is_some_and(|value| value.is_empty())
        });
        Ok(!explicit_empty)
    }
    fn save_live_url(&self, url: &str) -> Result<(), String> {
        self.remember_history("live_api_history", url, 30)?;
        self.user
            .set_settings(vec![
                ("live_url".into(), Value::String(url.to_owned())),
                ("live_api_url".into(), Value::String(url.to_owned())),
            ])
            .map_err(|error| error.to_string())
    }
    fn reset_sources(&mut self, token: &CancellationToken) -> Result<(), String> {
        if let Some(pool) = &self.jars {
            for binding in self.jar_sources.values() {
                let _ = pool.submit(binding.clone(), pool.generation(), JarCall::Destroy);
            }
        }
        self.jar_sources.clear();
        self.jar_artifacts.clear();
        if let Some(scripts) = &mut self.scripts {
            for id in self
                .loaded
                .iter()
                .filter(|id| self.modules.contains_key(*id))
            {
                scripts.unload(id, token.clone())?;
            }
        }
        if let Some(pool) = self.python.take() {
            pool.shutdown();
        }
        self.python_sources.clear();
        self.proxy.clear();
        self.apis.clear();
        self.loaded.clear();
        self.modules.clear();
        Ok(())
    }
    fn address_history(
        &self,
        kind: ui::InputKind,
    ) -> Result<crate::ui_address_history::AddressHistoryConfig, String> {
        use crate::ui_address_history::{AddressHistoryConfig, MAX_ADDRESS_HISTORY};
        let (key, current) = match kind {
            ui::InputKind::Subscription => (
                "api_history",
                self.configuration
                    .read()
                    .map_err(|error| error.to_string())?
                    .and_then(|document| {
                        document
                            .get("url")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_default(),
            ),
            ui::InputKind::LiveUrl => (
                "live_api_history",
                self.configured_live_url()?.unwrap_or_default(),
            ),
            _ => return Err("地址历史类型无效".into()),
        };
        let values = self
            .user
            .setting(key)
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let values = values.as_array().ok_or("地址历史无效")?;
        let mut history = Vec::with_capacity(MAX_ADDRESS_HISTORY);
        for value in values {
            let Some(value) = value
                .as_str()
                .filter(|value| !value.is_empty() && value.len() <= 8192)
            else {
                continue;
            };
            if !history.iter().any(|old| old == value) {
                history.push(value.to_owned());
            }
            if history.len() == MAX_ADDRESS_HISTORY {
                break;
            }
        }
        if history.is_empty() {
            return Err(if kind == ui::InputKind::LiveUrl {
                "直播历史为空"
            } else {
                "历史配置为空"
            }
            .into());
        }
        let selected = history
            .iter()
            .position(|value| value == &current)
            .unwrap_or(0);
        Ok(AddressHistoryConfig {
            kind,
            values: history,
            selected,
        })
    }
    fn form_config(
        &self,
        kind: crate::ui_form::FormKind,
        active: usize,
        value: Option<String>,
    ) -> Result<crate::ui_form::FormConfig, String> {
        use crate::ui_form::{FormConfig, FormKind};
        if active >= kind.fields().len() {
            return Err("表单字段无效".into());
        }
        let mut values = match kind {
            FormKind::Subscription => vec![
                self.configuration
                    .read()
                    .map_err(|error| error.to_string())?
                    .and_then(|document| {
                        document
                            .get("url")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_default(),
                self.configured_live_url()?.unwrap_or_default(),
            ],
            FormKind::WebDav => {
                let settings = self
                    .user
                    .setting("webdav")
                    .map_err(|error| error.to_string())?
                    .unwrap_or_else(|| serde_json::json!({}));
                if !settings.is_object() {
                    return Err("WebDAV 设置无效".into());
                }
                ["base", "username", "password"]
                    .into_iter()
                    .map(|key| {
                        settings
                            .get(key)
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect()
            }
        };
        if let Some(value) = value {
            values[active] = value;
        }
        let config = FormConfig {
            kind,
            values,
            active,
        };
        if !config.validate() {
            return Err("表单内容超过输入预算".into());
        }
        Ok(config)
    }
    fn save_webdav(
        &self,
        base: String,
        username: String,
        password: String,
        token: &CancellationToken,
    ) -> Result<(), String> {
        if [&base, &username, &password]
            .into_iter()
            .any(|field| field.len() > 8192)
        {
            return Err("WebDAV 字段不能超过 8192 字节；草稿已保留".into());
        }
        let username = username.trim().to_owned();
        if username.contains(':') {
            return Err("WebDAV Basic 用户名不能含冒号".into());
        }
        let base = crate::webdav::WebDavClient::normalize_address(&base)
            .map_err(|_| "WebDAV 地址无效；草稿已保留")?;
        if base.len() > 8192 {
            return Err("WebDAV 地址超过保存预算；草稿已保留".into());
        }
        let mut settings = self
            .user
            .setting("webdav")
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| serde_json::json!({}));
        let fields = settings.as_object_mut().ok_or("WebDAV 设置无效")?;
        fields.insert("base".into(), Value::String(base));
        fields.insert("username".into(), Value::String(username));
        fields.insert("password".into(), Value::String(password));
        // New manual credentials must not be shadowed by a previous header.
        fields.remove("authorization");
        if token.is_cancelled() {
            return Err("请求已取消".into());
        }
        self.user
            .set_setting("webdav", settings)
            .map_err(|error| error.to_string())
    }
    fn sources(&self) -> Result<Vec<Item>, String> {
        let mut items = vec![item(
            "添加 / 切换订阅",
            "设置点播与直播地址",
            ui::Action::LoadForm {
                kind: crate::ui_form::FormKind::Subscription,
                active: 0,
                value: None,
            },
        )];
        items.push(item(
            "历史配置列表",
            "选择或删除历史地址",
            ui::Action::AddressHistory(ui::InputKind::Subscription),
        ));
        if let Some(subscription) = &self.subscription {
            items.extend(
                subscription
                    .sources()
                    .filter(|source| source.selectable())
                    .map(|source| {
                        item(
                            source.name(),
                            format!("类型 {}", source.kind()),
                            ui::Action::LoadHome(source.key().into()),
                        )
                    }),
            );
        }
        Ok(items)
    }
    fn fetch(
        &mut self,
        source_id: &str,
        operation: ApiOperation,
        token: &CancellationToken,
    ) -> Result<Value, String> {
        let subscription = Arc::clone(self.subscription.as_ref().ok_or("请先设置订阅")?);
        let source = subscription
            .source(source_id)
            .ok_or("来源不存在或配置无效")?;
        if matches!(source.kind(), 0 | 1 | 4) {
            if !self.apis.contains_key(source_id) {
                self.apis.insert(
                    source_id.to_string(),
                    ApiSource::with_transport(source, self.http.clone())
                        .map_err(|error| error.to_string())?,
                );
            }
            return self.apis[source_id]
                .fetch(operation, network_token(token))
                .map_err(|error| error.to_string());
        }
        if source.kind() == 3 && tvbox_compat::engine(source.api()) == Some(Engine::Jar) {
            return self.fetch_jar(source_id, &subscription, operation, token);
        }
        if source.kind() == 3 && tvbox_compat::engine(source.api()) == Some(Engine::Python) {
            return self.fetch_python(source_id, &subscription, operation, token);
        }
        if source.kind() != 3 || tvbox_compat::engine(source.api()) != Some(Engine::QuickJs) {
            return Err(
                "该来源需要尚未接入的 JAR/Pyramid 兼容宿主；配置已保留，不会伪造结果".into(),
            );
        }
        self.ensure_scripts()?;
        let method = match operation {
            ApiOperation::Home => QuickJsMethod::Home { filter: true },
            ApiOperation::HomeVideos => QuickJsMethod::HomeVod,
            ApiOperation::Category { id, page, filters } => QuickJsMethod::Category {
                tid: id,
                page: page.to_string(),
                filter: true,
                extend: filters,
            },
            ApiOperation::Detail { ids } => QuickJsMethod::Detail { ids },
            ApiOperation::Search { keyword, quick } => QuickJsMethod::Search {
                key: keyword,
                quick,
            },
            ApiOperation::Play { flag, id } => QuickJsMethod::Play {
                flag,
                id,
                vip_flags: Vec::new(),
            },
        };
        if !self.loaded.contains(source_id) {
            self.initialize_script(source_id, &subscription, token)?;
        }
        let output = match self.scripts.as_mut().ok_or("QuickJS 运行时未初始化")?.call(
            source_id,
            method.clone(),
            token.clone(),
        ) {
            Err(tvbox_compat::QuickJsError::NotLoaded(_)) => {
                self.loaded.remove(source_id);
                self.initialize_script(source_id, &subscription, token)?;
                self.scripts
                    .as_mut()
                    .ok_or(tvbox_compat::QuickJsError::NotLoaded(source_id.to_string()))
                    .map_err(|error| error.to_string())?
                    .call(source_id, method, token.clone())
            }
            other => other,
        }
        .map_err(|error| error.to_string())?;
        match output {
            QuickJsOutput::Json(Value::String(text)) => {
                serde_json::from_str(&text).map_err(|error| error.to_string())
            }
            QuickJsOutput::Json(value) => Ok(value),
            QuickJsOutput::Undefined => Err("来源未返回数据".into()),
        }
    }
    fn fetch_python(
        &mut self,
        id: &str,
        subscription: &Subscription,
        operation: ApiOperation,
        token: &CancellationToken,
    ) -> Result<Value, String> {
        if self.python.is_none() {
            let interpreter = self
                .user
                .setting("python_interpreter")
                .map_err(|error| error.to_string())?
                .and_then(|value| value.as_str().map(PathBuf::from))
                .or_else(|| self.default_python_interpreter.clone())
                .ok_or("Android Python 子进程解释器尚未部署")?;
            let directory = self.directory.join("rust-python");
            std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
                    .map_err(|error| error.to_string())?;
            }
            let host = Arc::new(crate::python_host::NativePythonHost::new(Arc::clone(
                &self.host,
            )));
            let pool = tvbox_compat::PythonUdsPool::new(
                tvbox_compat::PythonUdsConfig {
                    interpreter,
                    app_directory: directory,
                    dependency_paths: Vec::new(),
                    workers: 2,
                },
                host,
            )
            .map_err(|error| error.to_string())?;
            self.python = Some(pool);
        }
        if !self.python_sources.contains(id) {
            let source = subscription.source(id).ok_or("Python 来源不存在")?;
            let request = Request::builder(source.api())
                .map_err(|error| error.to_string())?
                .max_response_body_bytes(tvbox_compat::MAX_PYTHON_UDS_MODULE_BYTES)
                .cancellation_token(network_token(token))
                .build()
                .map_err(|error| error.to_string())?;
            let response = NetworkClient::new(self.http.clone())
                .execute(request)
                .map_err(|error| error.to_string())?;
            if !(200..=299).contains(&response.status()) {
                return Err(format!("Python 源返回 HTTP {}", response.status()));
            }
            let code = std::str::from_utf8(response.body())
                .map_err(|_| "Python 源不是 UTF-8")?
                .to_string();
            let extend = source
                .ext()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string())
                })
                .unwrap_or_default();
            let mut dependencies = Vec::new();
            if let Some(values) = source
                .fields()
                .get("dependencies")
                .and_then(Value::as_object)
            {
                for (name, value) in values {
                    let code = value.as_str().ok_or("Python 依赖必须声明源码字符串")?;
                    dependencies.push(tvbox_compat::PythonModule {
                        name: name.clone(),
                        code: code.to_string(),
                        extend: String::new(),
                    });
                }
            }
            self.python
                .as_ref()
                .ok_or("Python 运行时未初始化")?
                .register_source(tvbox_compat::PythonSource {
                    source_id: id.into(),
                    module: tvbox_compat::PythonModule {
                        name: "spider".into(),
                        code,
                        extend,
                    },
                    dependencies,
                })
                .map_err(|error| error.to_string())?;
            self.python_sources.insert(id.into());
        }
        use tvbox_compat::{PythonCall, PythonMethod};
        let call = match operation {
            ApiOperation::Home => PythonCall::new(PythonMethod::Home, vec![Value::Bool(true)]),
            ApiOperation::HomeVideos => PythonCall::new(PythonMethod::HomeVideo, vec![]),
            ApiOperation::Category { id, page, filters } => PythonCall::new(
                PythonMethod::Category,
                vec![
                    Value::String(id),
                    Value::String(page.to_string()),
                    Value::Bool(true),
                    filters,
                ],
            ),
            ApiOperation::Detail { ids } => PythonCall::new(
                PythonMethod::Detail,
                vec![Value::Array(ids.into_iter().map(Value::String).collect())],
            ),
            ApiOperation::Search { keyword, quick } => PythonCall::new(
                PythonMethod::Search,
                vec![Value::String(keyword), Value::Bool(quick)],
            ),
            ApiOperation::Play { flag, id } => PythonCall::new(
                PythonMethod::Player,
                vec![
                    Value::String(flag),
                    Value::String(id),
                    subscription
                        .document()
                        .get("flags")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([])),
                ],
            ),
        };
        let pool = self.python.as_ref().ok_or("Python 运行时未初始化")?;
        // Runtime/protocol failures reset the child slot: re-init before a new
        // operation so persistent crawler fields are never assumed still valid.
        if !self.loaded.contains(id) {
            pool.execute(id, PythonCall::new(PythonMethod::Init, vec![]), token)
                .map_err(|error| error.to_string())?;
            self.loaded.insert(id.into());
        }
        let result = pool.execute(id, call, token);
        if result.is_err() {
            // A failed worker can retain interpreter state from a partially
            // executed module. Recreate the pool before the next source call
            // instead of allowing stale globals or closed sockets to survive.
            self.python.take();
            self.loaded
                .retain(|source| !self.python_sources.contains(source));
            self.python_sources.clear();
        }
        match result.map_err(|error| error.to_string())? {
            Value::String(text) => serde_json::from_str(&text).map_err(|error| error.to_string()),
            value => Ok(value),
        }
    }

    fn fetch_jar(
        &mut self,
        id: &str,
        subscription: &Subscription,
        operation: ApiOperation,
        token: &CancellationToken,
    ) -> Result<Value, String> {
        if self.jars.is_none() {
            let platform = self
                .jar_platform
                .clone()
                .ok_or("Android JAR 平台上下文未初始化")?;
            let workers = thread::available_parallelism()
                .map(|value| value.get())
                .unwrap_or(1)
                .saturating_sub(1)
                .clamp(1, 3);
            self.jars = Some(Arc::new(
                JarPool::new(platform, workers).map_err(|error| error.to_string())?,
            ));
        }
        if !self.jar_sources.contains_key(id) {
            let source = subscription.source(id).ok_or("JAR 来源不存在")?;
            let reference = source
                .jar()
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    subscription
                        .document()
                        .get("spider")
                        .and_then(Value::as_str)
                })
                .ok_or("JAR 来源未声明模块")?;
            let reference = JarReference::parse(reference).map_err(|error| error.to_string())?;
            if !self.jar_artifacts.contains_key(&reference.location) {
                let artifact = if let Some(digest) = &reference.expected_md5 {
                    self.jar_cache
                        .lookup(&format!("{};md5;{digest}", reference.location), digest)
                        .ok()
                } else {
                    None
                };
                let artifact = if let Some(artifact) = artifact {
                    artifact
                } else {
                    let request = Request::builder(&reference.location)
                        .map_err(|error| error.to_string())?
                        .cancellation_token(network_token(token))
                        .build()
                        .map_err(|error| error.to_string())?;
                    let mut transport = self.http.clone();
                    let response = transport
                        .send(&request)
                        .map_err(|error| error.to_string())?;
                    if !(200..=299).contains(&response.status()) {
                        return Err(format!("JAR 返回 HTTP {}", response.status()));
                    }
                    let original = reference
                        .expected_md5
                        .as_ref()
                        .map(|digest| format!("{};md5;{digest}", reference.location))
                        .unwrap_or_else(|| reference.location.clone());
                    self.jar_cache
                        .publish(&original, response.into_reader())
                        .map_err(|error| error.to_string())?
                };
                if self.jar_artifacts.len() >= 64 {
                    self.jar_artifacts.clear();
                } // Owner refs keep active artifacts alive.
                self.jar_artifacts
                    .insert(reference.location.clone(), artifact);
            }
            let artifact = self
                .jar_artifacts
                .get(&reference.location)
                .cloned()
                .ok_or("JAR 缓存对象丢失")?;
            let binding = JarSource::new(
                subscription.base().as_str(),
                source.key(),
                source.api(),
                source.ext().cloned(),
                source.jar().unwrap_or(""),
                artifact,
            )
            .map_err(|error| error.to_string())?;
            if self.jar_sources.len() >= tvbox_compat::MAX_JAR_SOURCES {
                return Err("JAR 来源实例达到上限".into());
            }
            self.jar_sources.insert(id.to_string(), binding);
        }
        let pool = self.jars.as_ref().ok_or("JAR 运行时未初始化")?;
        let binding = self
            .jar_sources
            .get(id)
            .cloned()
            .ok_or("JAR 来源实例丢失")?;
        let wait = |call: JarCall| -> Result<JarOutput, String> {
            let ticket = pool
                .submit(binding.clone(), pool.generation(), call)
                .map_err(|error| error.to_string())?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if token.is_cancelled() {
                    ticket.cancel();
                    let _ = pool.cancel_source(binding.clone());
                    return Err("JAR 调用已取消".into());
                }
                match ticket.try_recv() {
                    Ok(Some(result)) => return Ok(result),
                    Err(error) => return Err(error.to_string()),
                    Ok(None) => {}
                }
                if std::time::Instant::now() >= deadline {
                    ticket.cancel();
                    let _ = pool.cancel_source(binding.clone());
                    return Err("JAR 调用超时；底层 Java 调用无法强制终止".into());
                }
                token.wait_cancelled_timeout(std::time::Duration::from_millis(5));
            }
        };
        if !self.loaded.contains(id) {
            wait(JarCall::Init)?;
            self.loaded.insert(id.to_string());
        }
        let call = match operation {
            ApiOperation::Home => JarCall::Home { filter: true },
            ApiOperation::HomeVideos => JarCall::HomeVideo,
            ApiOperation::Category { id, page, filters } => JarCall::Category {
                tid: id,
                page: page.to_string(),
                filter: true,
                ext: filters
                    .as_object()
                    .map(|fields| {
                        fields
                            .iter()
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect()
                    })
                    .unwrap_or_default(),
            },
            ApiOperation::Detail { ids } => JarCall::Detail { ids },
            ApiOperation::Search { keyword, quick } => JarCall::Search {
                keyword,
                quick,
                page: None,
            },
            ApiOperation::Play { flag, id } => JarCall::Player {
                flag,
                id,
                vip_flags: subscription
                    .document()
                    .get("flags")
                    .and_then(Value::as_array)
                    .map(|flags| {
                        flags
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        };
        match wait(call)? {
            JarOutput::Json(value) => Ok(value),
            _ => Err("JAR 返回了不匹配的结果类型".into()),
        }
    }

    fn initialize_script(
        &mut self,
        id: &str,
        subscription: &Subscription,
        token: &CancellationToken,
    ) -> Result<(), String> {
        let source = subscription.source(id).ok_or("来源不存在")?;
        if !self.modules.contains_key(id) {
            let capacity = self
                .scripts
                .as_ref()
                .ok_or("QuickJS 运行时未初始化")?
                .capacity();
            if self.modules.len() >= capacity {
                let evict = self
                    .modules
                    .keys()
                    .next()
                    .cloned()
                    .ok_or("JS 模块缓存状态无效")?;
                self.scripts
                    .as_mut()
                    .ok_or("QuickJS 运行时未初始化")?
                    .unload(&evict, token.clone())?;
                self.modules.remove(&evict);
                self.loaded.remove(&evict);
            }
            let request = Request::builder(source.api())
                .map_err(|error| error.to_string())?
                .max_response_body_bytes(tvbox_compat::MAX_QUICKJS_MODULE_BYTES)
                .cancellation_token(network_token(token))
                .build()
                .map_err(|error| error.to_string())?;
            let response = NetworkClient::new(self.http.clone())
                .execute(request)
                .map_err(|error| error.to_string())?;
            if !(200..=299).contains(&response.status()) {
                return Err(format!("JS 源返回 HTTP {}", response.status()));
            }
            let code = std::str::from_utf8(response.body())
                .map_err(|_| "JS 源不是 UTF-8")?
                .to_string();
            if code.starts_with("//bb") || code.starts_with("//DRPY") {
                return Err("旧 QuickJS 字节码仍需版本隔离兼容，不能当作源码执行".into());
            }
            let entry = if code.contains("__jsEvalReturn") && !code.contains("export default") {
                QuickJsEntry::CatVodFactory
            } else if code.contains("__JS_SPIDER__") && !code.contains("export default") {
                QuickJsEntry::GlobalSpider
            } else {
                QuickJsEntry::Default
            };
            let control = tvbox_compat::crypto::CryptoContext::new(token);
            let key = tvbox_compat::crypto::hash_hex(
                tvbox_compat::crypto::Hash::Md5,
                id.as_bytes(),
                &control,
            )
            .map_err(|error| error.to_string())?;
            let mut module = QuickJsSource::es_module(source.api(), code)
                .with_entry(entry)
                .with_spider_key(format!("J{key}"));
            if let Some(dependencies) = source
                .fields()
                .get("dependencies")
                .and_then(Value::as_object)
            {
                for (name, code) in dependencies {
                    let code = code.as_str().ok_or("JS 依赖必须是显式源码字符串")?;
                    module.dependencies.insert(name.clone(), code.to_string());
                }
            }
            self.modules.insert(id.to_string(), module);
        }
        let scripts = self.scripts.as_mut().ok_or("QuickJS 运行时未初始化")?;
        scripts.load(id, self.modules[id].clone(), token.clone())?;
        scripts
            .call(
                id,
                QuickJsMethod::Init {
                    ext: source
                        .ext()
                        .cloned()
                        .unwrap_or_else(|| Value::String(String::new())),
                },
                token.clone(),
            )
            .map_err(|error| error.to_string())?;
        self.loaded.insert(id.to_string());
        Ok(())
    }
    fn search_all(
        &mut self,
        generation: u64,
        keyword: String,
        token: &CancellationToken,
    ) -> Result<Event, String> {
        if keyword.is_empty() || keyword.len() > 512 {
            return Err("搜索关键词无效".into());
        }
        if let Some(keyword) = normalize_search_history(&keyword) {
            self.remember_history("search_history", &keyword, 15)?;
        }
        let subscription = Arc::clone(self.subscription.as_ref().ok_or("请先设置订阅")?);
        let source_filter = self
            .user
            .setting("search_sources")
            .map_err(|error| error.to_string())?;
        let quick_search = self
            .user
            .setting("fast_search")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let ids = subscription
            .sources()
            .filter(|source| source.searchable())
            .filter(|source| {
                source_filter
                    .as_ref()
                    .and_then(Value::as_object)
                    .and_then(|fields| fields.get(source.key()))
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
            })
            .map(|source| source.key().to_string())
            .collect::<Vec<_>>();
        let mut combined = Vec::new();
        let mut retained = 0usize;
        let mut errors = Vec::new();
        let mut append = |id: &str, result: Result<Value, String>| match result {
            Ok(value) => {
                for item in ui::catalog_items(id, &value) {
                    let size = item.retained_bytes();
                    if combined.len() == 4096 || retained.saturating_add(size) > 8 * 1024 * 1024 {
                        break;
                    }
                    retained += size;
                    combined.push(item);
                }
            }
            Err(error) => {
                if errors.len() < 16 {
                    errors.push(format!(
                        "{}: {}",
                        id.chars().take(64).collect::<String>(),
                        error.chars().take(256).collect::<String>()
                    ));
                }
            }
        };
        // HTTP sources run in a bounded native I/O fanout. All clients share one
        // Rustls pool/runtime, not an OS/Tokio thread per source.
        let api_ids = ids
            .iter()
            .filter(|id| {
                subscription
                    .source(id)
                    .is_some_and(|source| matches!(source.kind(), 0 | 1 | 4))
            })
            .cloned()
            .collect::<Vec<_>>();
        for id in &api_ids {
            if !self.apis.contains_key(id) {
                let Some(source) = subscription.source(id) else {
                    append(id, Err("来源在搜索期间已失效".into()));
                    continue;
                };
                self.apis.insert(
                    id.clone(),
                    ApiSource::with_transport(source, self.http.clone())
                        .map_err(|error| error.to_string())?,
                );
            }
        }
        let topology = tvbox_compat::DeviceTopology::detect();
        let workers = topology.network_workers.min(api_ids.len()).max(1);
        if workers == 1 {
            for id in &api_ids {
                if token.is_cancelled() {
                    return Err("搜索已取消".into());
                }
                let result = self.apis[id]
                    .fetch(
                        ApiOperation::Search {
                            keyword: keyword.clone(),
                            quick: quick_search,
                        },
                        network_token(token),
                    )
                    .map_err(|error| error.to_string());
                append(id, result);
            }
        } else {
            let next_index = std::sync::atomic::AtomicUsize::new(0);
            let slots: Vec<Mutex<Option<Result<Value, String>>>> =
                (0..api_ids.len()).map(|_| Mutex::new(None)).collect();
            let apis_ref = &self.apis;
            let ids_ref = &api_ids;
            let keyword_ref = &keyword;
            let slots_ref = &slots;
            let next_ref = &next_index;
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for worker_idx in 0..workers {
                    let builder = topology.thread_builder(format!("tvbox-search-{worker_idx}"));
                    let handle = builder.spawn_scoped(scope, move || {
                        while !token.is_cancelled() {
                            let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                            if idx >= ids_ref.len() {
                                break;
                            }
                            let id = &ids_ref[idx];
                            let api = apis_ref[id].clone();
                            let result = api
                                .fetch(
                                    ApiOperation::Search {
                                        keyword: keyword_ref.clone(),
                                        quick: quick_search,
                                    },
                                    network_token(token),
                                )
                                .map_err(|error| error.to_string());
                            if let Ok(mut guard) = slots_ref[idx].lock() {
                                *guard = Some(result);
                            }
                        }
                    });
                    if let Ok(handle) = handle {
                        handles.push(handle);
                    }
                }
                // Drain remaining work inline if thread creation was restricted.
                while !token.is_cancelled() {
                    let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= ids_ref.len() {
                        break;
                    }
                    let id = &ids_ref[idx];
                    let api = apis_ref[id].clone();
                    let result = api
                        .fetch(
                            ApiOperation::Search {
                                keyword: keyword_ref.clone(),
                                quick: quick_search,
                            },
                            network_token(token),
                        )
                        .map_err(|error| error.to_string());
                    if let Ok(mut guard) = slots_ref[idx].lock() {
                        *guard = Some(result);
                    }
                }
                for handle in handles {
                    let _ = handle.join();
                }
            });
            if token.is_cancelled() {
                return Err("搜索已取消".into());
            }
            for (id, slot) in api_ids.iter().zip(slots) {
                let result = slot
                    .into_inner()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| Err("来源解析异常".into()));
                append(id, result);
            }
        }
        let script_ids = ids
            .iter()
            .filter(|id| {
                subscription
                    .source(id)
                    .is_some_and(|source| source.kind() == 3)
            })
            .cloned()
            .collect::<Vec<_>>();
        // Initialize each source once on its real owner. Calls then queue across
        // fixed QuickJS/JAR owners in batches, preserving same-source ordering.
        if script_ids.iter().any(|id| {
            subscription
                .source(id)
                .is_some_and(|source| tvbox_compat::engine(source.api()) == Some(Engine::QuickJs))
        }) {
            self.ensure_scripts()?;
        }
        for chunk in script_ids.chunks(10) {
            if token.is_cancelled() {
                return Err("搜索已取消".into());
            }
            let mut js_tasks = Vec::new();
            let mut jar_tasks = Vec::new();
            for id in chunk {
                let Some(source) = subscription.source(id) else {
                    append(id, Err("来源在搜索期间已失效".into()));
                    continue;
                };
                match tvbox_compat::engine(source.api()) {
                    Some(Engine::QuickJs) => {
                        if !self.loaded.contains(id) {
                            if let Err(error) = self.initialize_script(id, &subscription, token) {
                                append(id, Err(error));
                                continue;
                            }
                        }
                        let method = QuickJsMethod::Search {
                            key: keyword.clone(),
                            quick: quick_search,
                        };
                        let Some(scripts) = self.scripts.as_mut() else {
                            append(id, Err("QuickJS 运行时未初始化".into()));
                            continue;
                        };
                        match scripts {
                            Scripts::Pool(pool) => match pool.call(id, method, token.clone()) {
                                Ok(task) => js_tasks.push((id, task)),
                                Err(error) => append(id, Err(error.to_string())),
                            },
                            Scripts::Foreground(owner) => append(
                                id,
                                owner
                                    .call(id, method, token.clone())
                                    .map_err(|error| error.to_string())
                                    .and_then(js_json),
                            ),
                        }
                    }
                    Some(Engine::Jar) => {
                        if !self.jar_sources.contains_key(id) || !self.loaded.contains(id) {
                            // fetch_jar binds/initializes once; the first search is
                            // real work, so its result is retained rather than repeated.
                            append(
                                id,
                                self.fetch_jar(
                                    id,
                                    &subscription,
                                    ApiOperation::Search {
                                        keyword: keyword.clone(),
                                        quick: quick_search,
                                    },
                                    token,
                                ),
                            );
                            continue;
                        }
                        let Some(pool) = self.jars.as_ref() else {
                            append(id, Err("JAR 运行时未初始化".into()));
                            continue;
                        };
                        match pool.submit(
                            self.jar_sources[id].clone(),
                            pool.generation(),
                            JarCall::Search {
                                keyword: keyword.clone(),
                                quick: quick_search,
                                page: None,
                            },
                        ) {
                            Ok(ticket) => jar_tasks.push((id, ticket)),
                            Err(error) => append(id, Err(error.to_string())),
                        }
                    }
                    Some(Engine::Python) => append(
                        id,
                        self.fetch_python(
                            id,
                            &subscription,
                            ApiOperation::Search {
                                keyword: keyword.clone(),
                                quick: quick_search,
                            },
                            token,
                        ),
                    ),
                    _ => append(id, Err("未知爬虫引擎".into())),
                }
            }
            for (id, task) in js_tasks {
                append(
                    id,
                    task.wait()
                        .map_err(|error| error.to_string())
                        .and_then(js_json),
                );
            }
            for (id, ticket) in jar_tasks {
                if token.is_cancelled() {
                    ticket.cancel();
                    return Err("搜索已取消".into());
                }
                append(
                    id,
                    ticket
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .map_err(|error| error.to_string())
                        .and_then(|output| match output {
                            JarOutput::Json(value) => Ok(value),
                            _ => Err("JAR 搜索结果类型无效".into()),
                        }),
                );
            }
        }
        if token.is_cancelled() {
            return Err("搜索已取消".into());
        }
        let history = self
            .user
            .setting("search_history")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let mut items = ui::search_history_items(&history);
        items.extend(combined);
        Ok(Event::Items {
            generation,
            page: Page::Search,
            source: None,
            title: format!("搜索 · {}", keyword.chars().take(128).collect::<String>()),
            items,
            message: if errors.is_empty() {
                String::new()
            } else {
                format!("部分来源不可用: {}", errors.join("; "))
            },
            wallpaper: self.wallpaper_url()?,
            live_options: None,
        })
    }

    /// Refresh the legacy Douban hot word rail with a small, cancellable
    /// request. A provider outage simply leaves the deterministic local words
    /// visible on the search screen.
    fn remote_hot_words(&mut self, token: &CancellationToken) -> Result<Vec<String>, String> {
        if let Some((updated, words)) = &self.hot_words {
            if updated.elapsed() < std::time::Duration::from_secs(600) {
                return Ok(words.clone());
            }
        }
        let transport = self
            .http
            .with_maximum_timeout(std::time::Duration::from_secs(4))
            .map_err(|error| error.to_string())?;
        let request = Request::builder(
            "https://movie.douban.com/j/search_subjects?type=tv&tag=%E7%83%AD%E9%97%A8&sort=recommend&page_limit=20&page_start=0",
        )
        .map_err(|error| error.to_string())?
        .header("accept", "application/json")
        .map_err(|error| error.to_string())?
        .max_response_body_bytes(256 * 1024)
        .cancellation_token(network_token(token))
        .build()
        .map_err(|error| error.to_string())?;
        let response = NetworkClient::new(transport)
            .execute(request)
            .map_err(|error| error.to_string())?;
        if !(200..=299).contains(&response.status()) {
            return Err(format!("热词请求返回 HTTP {}", response.status()));
        }
        let document: Value =
            serde_json::from_slice(response.body()).map_err(|error| error.to_string())?;
        let words: Vec<String> = document
            .get("subjects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|subject| subject.get("title").and_then(Value::as_str))
            .map(|value| value.chars().take(128).collect::<String>())
            .filter(|value| !value.trim().is_empty())
            .take(20)
            .collect();
        self.hot_words = Some((std::time::Instant::now(), words.clone()));
        Ok(words)
    }

    /// Load the default home recommendation rail used by the legacy
    /// `UserFragment` when `HOME_REC` is set to Douban hot titles. Keep one
    /// bounded day cache in the runtime so source refreshes do not repeat the
    /// same request, and fall back to source recommendations on any failure.
    fn remote_home_recommendations(
        &mut self,
        token: &CancellationToken,
    ) -> Result<Vec<ui::Item>, String> {
        let day = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_secs()
            / 86_400;
        if let Some((cached_day, items)) = &self.home_hot {
            if *cached_day == day && !items.is_empty() {
                return Ok(items.clone());
            }
        }
        if self
            .user
            .setting("home_hot_day")
            .map_err(|error| error.to_string())?
            .and_then(|value| value.as_u64())
            == Some(day)
        {
            if let Some(document) = self
                .user
                .setting("home_hot")
                .map_err(|error| error.to_string())?
            {
                let items = ui::douban_items(&document);
                if !items.is_empty() {
                    self.home_hot = Some((day, items.clone()));
                    return Ok(items);
                }
            }
        }
        let transport = self
            .http
            .with_maximum_timeout(std::time::Duration::from_secs(3))
            .map_err(|error| error.to_string())?;
        let request = Request::builder(
            "https://movie.douban.com/j/new_search_subjects?sort=U&range=0,10&tags=&playable=1&start=0",
        )
        .map_err(|error| error.to_string())?
        .header("User-Agent", "Mozilla/5.0")
        .map_err(|error| error.to_string())?
        .header("Referer", "https://www.douban.com/")
        .map_err(|error| error.to_string())?
        .max_response_body_bytes(512 * 1024)
        .cancellation_token(network_token(token))
        .build()
        .map_err(|error| error.to_string())?;
        let response = NetworkClient::new(transport)
            .execute(request)
            .map_err(|error| error.to_string())?;
        if !(200..=299).contains(&response.status()) {
            return Err(format!("热播请求返回 HTTP {}", response.status()));
        }
        let document: Value =
            serde_json::from_slice(response.body()).map_err(|error| error.to_string())?;
        let items = ui::douban_items(&document);
        if items.is_empty() {
            return Err("热播接口没有可用内容".into());
        }
        let _ = self.user.set_settings(vec![
            ("home_hot_day".into(), Value::from(day)),
            ("home_hot".into(), document),
        ]);
        self.home_hot = Some((day, items.clone()));
        Ok(items)
    }

    fn purify_m3u8_result(
        &mut self,
        result: Value,
        token: &CancellationToken,
    ) -> Result<Value, String> {
        let url = result
            .get("url")
            .and_then(Value::as_str)
            .ok_or("播放结果缺少 URL")?;
        if !url.to_ascii_lowercase().contains(".m3u8") {
            return Ok(result);
        }
        let mut request = Request::builder(url)
            .map_err(|error| error.to_string())?
            .max_response_body_bytes(8 * 1024 * 1024)
            .cancellation_token(network_token(token));
        if let Some(headers) = result
            .get("headers")
            .or_else(|| result.get("header"))
            .and_then(Value::as_object)
        {
            for (key, value) in headers {
                if let Some(value) = value.as_str() {
                    request = request
                        .header(key, value)
                        .map_err(|error| error.to_string())?;
                }
            }
        }
        let response = NetworkClient::new(self.http.clone())
            .execute(request.build().map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
        if !(200..=299).contains(&response.status()) {
            return Err(format!("M3U8 清单返回 HTTP {}", response.status()));
        }
        let body = Arc::new(crate::play_resolver::purify_m3u8(url, response.body())?);
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        body.hash(&mut hasher);
        let source = format!("m3u8-{:#x}", hasher.finish());
        let content = Arc::clone(&body);
        if let Some(previous) = self.m3u8_source.replace(source.clone()) {
            self.proxy.remove(&previous);
        }
        self.proxy.register(
            source.clone(),
            Arc::new(move |_params, _token| {
                Ok(LocalResponse {
                    status: 200,
                    reason: "M3U8",
                    headers: vec![(
                        "Content-Type".into(),
                        "application/vnd.apple.mpegurl".into(),
                    )],
                    body: content.as_ref().clone(),
                })
            }),
        )?;
        let proxy_url = self.proxy.access().url(&source)?;
        let mut output = result.as_object().cloned().ok_or("播放信息无效")?;
        output.insert("url".into(), Value::String(proxy_url));
        output.insert("parse".into(), Value::from(0));
        Ok(Value::Object(output))
    }

    fn dav(
        &self,
        token: &CancellationToken,
    ) -> Result<(crate::webdav::WebDavClient, Option<String>), String> {
        let settings = self
            .user
            .setting("webdav")
            .map_err(|error| error.to_string())?
            .ok_or("请先配置 WebDAV")?;
        let base = settings
            .get("base")
            .and_then(Value::as_str)
            .ok_or("WebDAV 地址无效")?;
        let authorization = dav_authorization(&settings, token)?;
        Ok((
            crate::webdav::WebDavClient::with_transport(
                base,
                authorization.clone(),
                self.http.clone(),
            )
            .map_err(|error| error.to_string())?,
            authorization,
        ))
    }

    fn discover_remote_tvbox(&self, token: &CancellationToken) -> Result<Vec<String>, String> {
        use std::net::{IpAddr, Ipv4Addr, UdpSocket};
        let socket = UdpSocket::bind("0.0.0.0:0").map_err(|error| error.to_string())?;
        socket
            .connect("192.0.2.1:9")
            .map_err(|error| error.to_string())?;
        let IpAddr::V4(local) = socket.local_addr().map_err(|error| error.to_string())?.ip() else {
            return Ok(Vec::new());
        };
        let octets = local.octets();
        if octets[0] == 0 || octets[0] >= 224 {
            return Ok(Vec::new());
        }
        let next = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let (found_tx, found_rx) = std::sync::mpsc::channel();
        let network_token = tvbox_network::CancellationToken::with_observer({
            let token = token.clone();
            move || token.is_cancelled()
        });
        let mut workers = Vec::new();
        for _ in 0..16 {
            let next = Arc::clone(&next);
            let found_tx = found_tx.clone();
            let mut transport = self
                .http
                .with_maximum_timeout(std::time::Duration::from_millis(700))
                .map_err(|error| error.to_string())?;
            let cancellation = network_token.clone();
            workers.push(thread::spawn(move || {
                while !cancellation.is_cancelled() {
                    let host = next.fetch_add(1, Ordering::Relaxed);
                    if host > 254 {
                        break;
                    }
                    if host == usize::from(octets[3]) {
                        continue;
                    }
                    let address = Ipv4Addr::new(octets[0], octets[1], octets[2], host as u8);
                    let url = format!("http://{address}:9978/action");
                    let Ok(request) = Request::builder(&url).and_then(|builder| {
                        builder
                            .method(HttpMethod::Post)
                            .cancellation_token(cancellation.clone())
                            .max_response_body_bytes(64)
                            .build()
                    }) else {
                        continue;
                    };
                    let Ok(response) = transport.send(&request) else {
                        continue;
                    };
                    if response.status() != 200 {
                        continue;
                    }
                    let mut body = Vec::new();
                    if response.into_reader().read_to_end(&mut body).is_ok()
                        && body.len() <= 64
                        && String::from_utf8_lossy(&body).trim() == "ok"
                    {
                        let _ = found_tx.send(format!("{address}:9978"));
                    }
                }
            }));
        }
        drop(found_tx);
        let mut found = Vec::new();
        while let Ok(host) = found_rx.recv_timeout(std::time::Duration::from_millis(800)) {
            if !found.contains(&host) {
                found.push(host);
            }
            if found.len() >= 16 {
                break;
            }
        }
        network_token.cancel();
        for worker in workers {
            let _ = worker.join();
        }
        found.sort();
        Ok(found)
    }

    fn remote_push(
        &self,
        host: &str,
        url: &str,
        headers: &Value,
        token: &CancellationToken,
    ) -> Result<(), String> {
        if host.len() > 255
            || host.is_empty()
            || host.contains('/')
            || host.chars().any(char::is_whitespace)
        {
            return Err("远程 TVBox 地址无效".into());
        }
        let mut payload = url.to_owned();
        if let Some(values) = headers.as_object() {
            let mut pairs = Vec::new();
            for (name, value) in values {
                if name.len() > 128 || value.as_str().is_none_or(|value| value.len() > 4096) {
                    return Err("远程播放请求头无效".into());
                }
                pairs.push(format!(
                    "{}={}",
                    url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>(),
                    url::form_urlencoded::byte_serialize(
                        value.as_str().unwrap_or_default().as_bytes()
                    )
                    .collect::<String>()
                ));
            }
            if !pairs.is_empty() {
                payload.push('|');
                payload.push_str(&pairs.join("&"));
            }
        }
        let body = format!(
            "do=push&url={}",
            url::form_urlencoded::byte_serialize(payload.as_bytes()).collect::<String>()
        )
        .into_bytes();
        let request = Request::builder(format!("http://{host}/action"))
            .map_err(|error| error.to_string())?
            .method(HttpMethod::Post)
            .header("content-type", "application/x-www-form-urlencoded")
            .map_err(|error| error.to_string())?
            .body(body)
            .map_err(|error| error.to_string())?
            .cancellation_token(network_token(token))
            .max_response_body_bytes(64)
            .build()
            .map_err(|error| error.to_string())?;
        let response = self
            .http
            .clone()
            .send(&request)
            .map_err(|error| error.to_string())?;
        let mut response_body = Vec::new();
        response
            .into_reader()
            .read_to_end(&mut response_body)
            .map_err(|error| error.to_string())?;
        if response_body.len() > 64 || String::from_utf8_lossy(&response_body).trim() != "ok" {
            return Err("远程 TVBox 拒绝了推送请求".into());
        }
        Ok(())
    }

    fn run(
        &mut self,
        generation: u64,
        command: Command,
        token: &CancellationToken,
    ) -> Result<Event, String> {
        if token.is_cancelled() {
            return Err("请求已取消".into());
        }
        if let Command::RemoteDiscover = &command {
            let hosts = self.discover_remote_tvbox(token)?;
            return Ok(Event::Items {
                generation,
                page: Page::Settings,
                source: None,
                title: "附近 TVBox".into(),
                items: hosts
                    .iter()
                    .map(|host| {
                        item(
                            host.clone(),
                            "点击后保存并用于远程播放",
                            ui::Action::Setting {
                                key: "remote_tvbox_host".into(),
                                value: Value::String(host.clone()),
                            },
                        )
                    })
                    .collect(),
                message: if hosts.is_empty() {
                    "未找到附近 TVBox".into()
                } else {
                    format!("找到 {} 个附近 TVBox", hosts.len())
                },
                wallpaper: self.wallpaper_url()?,
                live_options: None,
            });
        }
        if let Command::RemotePush { host, url, headers } = command {
            self.remote_push(&host, &url, &headers, token)?;
            return Ok(Event::Notice {
                generation,
                message: "已推送到附近 TVBox".into(),
            });
        }
        let mut source = None;
        let page;
        let title;
        let mut items: Vec<Item> = Vec::new();
        let mut message = String::new();
        match command {
            Command::LiveGroupIndex(index) => {
                self.user
                    .set_setting("live_group_index", Value::from(index))
                    .map_err(|error| error.to_string())?;
                return Ok(Event::Notice {
                    generation,
                    message: "直播分组已保存".into(),
                });
            }
            Command::LiveSetting { key, value } => {
                match key.as_str() {
                    "live_channel_reverse"
                    | "live_cross_group"
                    | "live_show_time"
                    | "live_show_net_speed" => {
                        if !value.is_boolean() {
                            return Err("直播布尔设置无效".into());
                        }
                    }
                    "live_connect_timeout" => {
                        if value
                            .as_u64()
                            .filter(|seconds| (1..=120).contains(seconds))
                            .is_none()
                        {
                            return Err("直播连接超时应为 1 到 120 秒".into());
                        }
                    }
                    "live_play_type" => {
                        if value
                            .as_u64()
                            .filter(|kind| matches!(kind, 0 | 10 | 11 | 12 | 13))
                            .is_none()
                        {
                            return Err("直播播放器类型无效".into());
                        }
                    }
                    _ => return Err("直播设置项无效".into()),
                }
                self.user
                    .set_setting(&key, value)
                    .map_err(|error| error.to_string())?;
                let mut event = self.run(generation, Command::Live, token)?;
                if let Event::Items { message, .. } = &mut event {
                    let notice = "直播设置已保存";
                    *message = if message.is_empty() {
                        notice.into()
                    } else {
                        format!("{notice}\n{message}")
                    };
                }
                return Ok(event);
            }
            Command::LiveEpg {
                channel_name,
                group,
                epg_id,
            } => {
                let subscription = self.subscription.as_ref();
                let configured = self
                    .user
                    .setting("epg_url")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| {
                        value
                            .as_str()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_owned)
                    });
                let custom_live = self.configured_live_url()?.is_some();
                let group_url = (!custom_live)
                    .then(|| {
                        subscription
                            .and_then(|subscription| subscription.live_config())
                            .and_then(Value::as_array)
                            .and_then(|groups| {
                                groups.iter().find_map(|value| {
                                    let same_group = value
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .is_some_and(|name| name == group);
                                    if !same_group {
                                        return None;
                                    }
                                    value
                                        .get("epg")
                                        .or_else(|| value.get("epg_url"))
                                        .or_else(|| value.get("epgUrl"))
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                })
                            })
                    })
                    .flatten();
                let template = group_url
                    .or(configured)
                    .unwrap_or_else(|| crate::live::DEFAULT_EPG_ADDRESS.to_owned());
                let epg_url = if template.contains("{name}") || template.contains("{date}") {
                    crate::live::expand_epg_url(
                        &template,
                        &crate::live::normalize_epg_name(&channel_name),
                        &crate::live::current_epg_date(),
                    )
                } else {
                    template
                };
                let timeout = self
                    .user
                    .setting("live_connect_timeout")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|seconds| (1..=120).contains(seconds))
                    .unwrap_or(10);
                let http = self
                    .http
                    .with_maximum_timeout(std::time::Duration::from_secs(timeout))
                    .map_err(|error| error.to_string())?;
                let Ok(request) = Request::builder(&epg_url).and_then(|builder| {
                    builder
                        .max_response_body_bytes(crate::live::MAX_EPG_BYTES)
                        .cancellation_token(network_token(token))
                        .build()
                }) else {
                    return Ok(Event::LiveEpg {
                        generation,
                        channel_name,
                        title: None,
                    });
                };
                let title = match NetworkClient::new(http).execute(request) {
                    Ok(response) if (200..=299).contains(&response.status()) => {
                        let programmes =
                            crate::live::parse_epg(response.body()).unwrap_or_default();
                        let normalized_name = crate::live::normalize_epg_name(&channel_name);
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .and_then(|duration| i64::try_from(duration.as_millis()).ok())
                            .unwrap_or(0);
                        epg_id
                            .as_deref()
                            .into_iter()
                            .chain(std::iter::once(channel_name.as_str()))
                            .chain(std::iter::once(normalized_name.as_str()))
                            .find_map(|id| crate::live::current_epg_title(&programmes, id, now_ms))
                            .or_else(|| crate::live::current_epg_title_any(&programmes, now_ms))
                            .map(str::to_owned)
                    }
                    _ => None,
                };
                return Ok(Event::LiveEpg {
                    generation,
                    channel_name,
                    title,
                });
            }
            Command::AddressHistory { kind } => {
                let config = self.address_history(kind)?;
                if token.is_cancelled() {
                    return Err("请求已取消".into());
                }
                return Ok(Event::AddressHistory { generation, config });
            }
            Command::RemoveAddressHistory {
                kind,
                value,
                protected,
            } => {
                let mut config = self.address_history(kind)?;
                if value.len() > 8192
                    || protected.len() > 8192
                    || value == protected
                    || config.values[config.selected] == value
                {
                    return Err("当前选中的地址不能删除".into());
                }
                let index = config
                    .values
                    .iter()
                    .position(|entry| entry == &value)
                    .ok_or("地址历史已变化")?;
                config.values.remove(index);
                if index < config.selected {
                    config.selected -= 1;
                }
                let key = if kind == ui::InputKind::Subscription {
                    "api_history"
                } else {
                    "live_api_history"
                };
                if token.is_cancelled() {
                    return Err("请求已取消".into());
                }
                self.user
                    .set_setting(key, serde_json::json!(config.values))
                    .map_err(|error| error.to_string())?;
                return Ok(Event::AddressHistory { generation, config });
            }
            Command::ApplyLiveHistory(value) => {
                let config = self.address_history(ui::InputKind::LiveUrl)?;
                if !config.values.contains(&value)
                    || tvbox_network::ValidatedUrl::new(&value).is_err()
                {
                    return Err("直播历史地址无效".into());
                }
                if token.is_cancelled() {
                    return Err("请求已取消".into());
                }
                // Explicit history selection updates both aliases, without
                // launching playback or changing history order.
                self.user
                    .set_settings(vec![
                        ("live_url".into(), Value::String(value.clone())),
                        ("live_api_url".into(), Value::String(value.clone())),
                    ])
                    .map_err(|error| error.to_string())?;
                return Ok(Event::LiveHistoryApplied { generation, value });
            }
            Command::Form {
                kind,
                active,
                value,
            } => {
                let config = self.form_config(kind, active, value)?;
                if token.is_cancelled() {
                    return Err("请求已取消".into());
                }
                return Ok(Event::Form { generation, config });
            }
            Command::WebDavConfigure {
                base,
                username,
                password,
            } => {
                self.save_webdav(base, username, password, token)?;
                return Ok(Event::WebDavSaved { generation });
            }
            Command::Startup => {
                if self.subscription.is_none() {
                    let stored = self
                        .configuration
                        .read()
                        .map_err(|error| error.to_string())?;
                    let explicit_empty = stored.as_ref().is_some_and(|value| {
                        value
                            .get("url")
                            .and_then(Value::as_str)
                            .is_some_and(|url| url.trim().is_empty())
                    });
                    let stored_url = stored.as_ref().and_then(|value| {
                        value
                            .get("url")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|url| {
                                !url.is_empty() && tvbox_network::ValidatedUrl::new(url).is_ok()
                            })
                            .map(str::to_owned)
                    });
                    let configured = if stored.is_none() {
                        self.user
                            .setting("api_url")
                            .map_err(|error| error.to_string())?
                            .and_then(|value| value.as_str().map(str::trim).map(str::to_owned))
                            .filter(|value| {
                                !value.is_empty() && tvbox_network::ValidatedUrl::new(value).is_ok()
                            })
                    } else {
                        None
                    };
                    let url = stored_url
                        .or(configured)
                        .or_else(|| (!explicit_empty).then(|| DEFAULT_SUBSCRIPTION_URL.to_owned()));
                    let Some(url) = url else {
                        // An explicit empty configuration is a user choice. Keep
                        // the sources page empty until the user supplies a URL.
                        return Ok(Event::Home {
                            generation,
                            data: ui::HomeData {
                                source: String::new(),
                                name: "影视仓".into(),
                                wallpaper: self.wallpaper_url()?,
                                categories: Vec::new(),
                                recommendations: Vec::new(),
                                recommendation_grid: false,
                                recommendation_history: false,
                            },
                            message: "请点击左上角来源名称，设置订阅与首页来源".into(),
                        });
                    };
                    match self.run(generation, Command::Subscription { url }, token) {
                        Ok(event) => return Ok(event),
                        Err(error) => {
                            runtime_android_log(&format!("startup subscription failed: {error}"));
                            return Ok(Event::Home {
                                generation,
                                data: ui::HomeData {
                                    source: String::new(),
                                    name: "影视仓".into(),
                                    wallpaper: self.wallpaper_url()?,
                                    categories: Vec::new(),
                                    recommendations: Vec::new(),
                                    recommendation_grid: false,
                                    recommendation_history: false,
                                },
                                // Keep the user facing status in the selected UI language.
                                // Raw transport errors contain English platform text and made
                                // the home screen mix languages when DNS was unavailable.
                                message: "默认订阅加载失败，请在设置中更换地址".to_owned(),
                            });
                        }
                    }
                }
                let default_live = self
                    .user
                    .setting("DEFAULT_LOAD_LIVE")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let configured_live = self.configured_live_url()?.is_some()
                    || self
                        .subscription
                        .as_ref()
                        .and_then(|subscription| subscription.live_config())
                        .is_some();
                if default_live && configured_live {
                    return self.run(generation, Command::Live, token);
                }
                let selected = self
                    .user
                    .active_source()
                    .map_err(|e| e.to_string())?
                    .filter(|id| {
                        self.subscription
                            .as_ref()
                            .is_some_and(|s| s.source(id).is_some_and(|source| source.selectable()))
                    })
                    .or_else(|| {
                        self.subscription.as_ref().and_then(|s| {
                            s.sources()
                                .find(|source| source.selectable())
                                .map(|source| source.key().to_owned())
                        })
                    });
                if let Some(source) = selected {
                    return self.run(generation, Command::Home { source }, token);
                }
                return Ok(Event::Home {
                    generation,
                    data: ui::HomeData {
                        source: String::new(),
                        name: "影视仓".into(),
                        wallpaper: self
                            .user
                            .setting("wallpaper")
                            .map_err(|error| error.to_string())?
                            .and_then(|value| value.as_str().map(str::to_owned)),
                        categories: Vec::new(),
                        recommendations: Vec::new(),
                        recommendation_grid: false,
                        recommendation_history: false,
                    },
                    message: "请点击左上角来源名称，设置订阅与首页来源".into(),
                });
            }
            Command::SearchSources => {
                let subscription = self.subscription.as_ref().ok_or("请先设置订阅")?;
                let selected = self
                    .user
                    .setting("search_sources")
                    .map_err(|e| e.to_string())?;
                let sources = subscription
                    .sources()
                    .filter(|source| source.searchable())
                    .collect::<Vec<_>>();
                let all_checked = sources.iter().all(|source| {
                    selected
                        .as_ref()
                        .and_then(Value::as_object)
                        .and_then(|fields| fields.get(source.key()))
                        .and_then(Value::as_bool)
                        .unwrap_or(true)
                });
                items.push(item(
                    if all_checked {
                        "取消全选"
                    } else {
                        "全选搜索源"
                    },
                    "",
                    ui::Action::ToggleSearchSource("__all__".into()),
                ));
                items.extend(sources.into_iter().map(|source| {
                    let checked = selected
                        .as_ref()
                        .and_then(Value::as_object)
                        .and_then(|fields| fields.get(source.key()))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    item(
                        format!("{} {}", if checked { "✓" } else { "□" }, source.name()),
                        "",
                        ui::Action::ToggleSearchSource(source.key().into()),
                    )
                }));
                page = Page::SearchSources;
                title = "指定搜索源".into();
            }
            Command::ToggleSearchSource(source) => {
                if source != "__all__"
                    && !self
                        .subscription
                        .as_ref()
                        .is_some_and(|s| s.source(&source).is_some())
                {
                    return Err("搜索来源不存在".into());
                }
                let mut selected = self
                    .user
                    .setting("search_sources")
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| serde_json::json!({}));
                // Fresh installs historically stored this preference as an
                // empty array. Treat that legacy empty shape as an unset
                // selection map so the first source toggle works instead of
                // failing before the user can open search.
                if !selected.is_object() {
                    selected = serde_json::json!({});
                }
                let fields = selected.as_object_mut().ok_or("搜索源设置无效")?;
                if source == "__all__" {
                    let sources = self
                        .subscription
                        .as_ref()
                        .ok_or("请先设置订阅")?
                        .sources()
                        .filter(|entry| entry.searchable())
                        .map(|entry| entry.key().to_owned())
                        .collect::<Vec<_>>();
                    let all_checked = sources
                        .iter()
                        .all(|key| fields.get(key).and_then(Value::as_bool).unwrap_or(true));
                    for key in sources {
                        fields.insert(key, Value::Bool(!all_checked));
                    }
                    self.user
                        .set_setting("search_sources", selected)
                        .map_err(|e| e.to_string())?;
                    return self.run(generation, Command::SearchSources, token);
                }
                let old = fields.get(&source).and_then(Value::as_bool).unwrap_or(true);
                fields.insert(source, Value::Bool(!old));
                self.user
                    .set_setting("search_sources", selected)
                    .map_err(|e| e.to_string())?;
                return self.run(generation, Command::SearchSources, token);
            }
            Command::Subtitle { url, headers } => {
                let format = crate::subtitle::Format::infer(&url)
                    .ok_or("字幕扩展名不支持，请选择 SRT/VTT/ASS/SSA/SUP/TTML/SCC/STL")?;
                let mut request = Request::builder(&url)
                    .map_err(|error| error.to_string())?
                    .max_response_body_bytes(tvbox_subtitle::MAX_INPUT_BYTES)
                    .cancellation_token(network_token(token))
                    .redirect_policy(tvbox_network::RedirectPolicy {
                        max_redirects: 8,
                        allow_cross_origin: true,
                        preserve_method: false,
                    });
                if let Some(headers) = headers.as_object() {
                    for (key, value) in headers {
                        let value = value.as_str().ok_or("字幕请求头必须是字符串")?;
                        request = request
                            .header(key, value)
                            .map_err(|error| error.to_string())?;
                    }
                }
                let response = NetworkClient::new(self.http.clone())
                    .execute(request.build().map_err(|error| error.to_string())?)
                    .map_err(|error| error.to_string())?;
                if !(200..=299).contains(&response.status()) {
                    return Err(format!("字幕返回 HTTP {}", response.status()));
                }
                let _permit = tvbox_compat::resources::CpuGovernor::global()
                    .acquire(
                        token,
                        std::time::Instant::now() + std::time::Duration::from_secs(5),
                    )
                    .map_err(|_| "字幕解析任务取消或过期")?;
                let track = crate::subtitle::SubtitleHandle::new(crate::subtitle::Track::load(
                    response.body(),
                    format,
                )?);
                return Ok(Event::Subtitle { generation, track });
            }
            Command::SubtitleSearch { query, page } => {
                let url = crate::subtitle_search::search_url(&query, page)
                    .map_err(|error| format!("字幕搜索地址无效: {error:?}"))?;
                let request = Request::builder(&url)
                    .map_err(|error| error.to_string())?
                    .max_response_body_bytes(crate::subtitle_search::MAX_HTML_BYTES)
                    .cancellation_token(network_token(token))
                    .redirect_policy(tvbox_network::RedirectPolicy {
                        max_redirects: 4,
                        allow_cross_origin: false,
                        preserve_method: false,
                    })
                    .build()
                    .map_err(|error| error.to_string())?;
                let response = NetworkClient::new(self.http.clone())
                    .execute(request)
                    .map_err(|error| error.to_string())?;
                if !(200..=299).contains(&response.status()) {
                    return Err(format!("字幕搜索返回 HTTP {}", response.status()));
                }
                let html = std::str::from_utf8(response.body())
                    .map_err(|_| "字幕搜索响应不是 UTF-8".to_owned())?;
                let page_data = crate::subtitle_search::parse_search_html(html, page)
                    .map_err(|error| format!("字幕搜索解析失败: {error:?}"))?;
                let items = page_data
                    .items
                    .into_iter()
                    .map(|entry| Item {
                        card: UiCard::glass(entry.name, "点击打开字幕文件列表")
                            .styled(crate::ui_scene::CardStyle::PlayerControl),
                        action: if entry.is_zip {
                            ui::Action::SubtitleSearchDetail(entry.url)
                        } else {
                            ui::Action::SubtitleUrl(entry.url)
                        },
                    })
                    .collect();
                return Ok(Event::Items {
                    generation,
                    page: Page::Description,
                    source: None,
                    title: format!("字幕搜索 第{}页", page_data.page),
                    items,
                    message: page_data
                        .total_pages
                        .map_or_else(String::new, |total| format!("共 {total} 页")),
                    wallpaper: None,
                    live_options: None,
                });
            }
            Command::SubtitleSearchDetail { url } => {
                let parsed = url::Url::parse(&url).map_err(|_| "字幕详情地址无效".to_owned())?;
                if parsed.scheme() != "https" || parsed.host_str() != Some("assrt.net") {
                    return Err("字幕详情地址来源不受信任".into());
                }
                let request = Request::builder(&url)
                    .map_err(|error| error.to_string())?
                    .max_response_body_bytes(crate::subtitle_search::MAX_HTML_BYTES)
                    .cancellation_token(network_token(token))
                    .redirect_policy(tvbox_network::RedirectPolicy {
                        max_redirects: 4,
                        allow_cross_origin: false,
                        preserve_method: false,
                    })
                    .build()
                    .map_err(|error| error.to_string())?;
                let response = NetworkClient::new(self.http.clone())
                    .execute(request)
                    .map_err(|error| error.to_string())?;
                if !(200..=299).contains(&response.status()) {
                    return Err(format!("字幕详情返回 HTTP {}", response.status()));
                }
                let html = std::str::from_utf8(response.body())
                    .map_err(|_| "字幕详情响应不是 UTF-8".to_owned())?;
                let entries = crate::subtitle_search::parse_detail_html(html)
                    .map_err(|error| format!("字幕详情解析失败: {error:?}"))?;
                let items = entries
                    .into_iter()
                    .map(|entry| Item {
                        card: UiCard::glass(entry.name, "点击加载字幕")
                            .styled(crate::ui_scene::CardStyle::PlayerControl),
                        action: ui::Action::SubtitleUrl(entry.url),
                    })
                    .collect();
                return Ok(Event::Items {
                    generation,
                    page: Page::Description,
                    source: None,
                    title: "选择字幕文件".into(),
                    items,
                    message: String::new(),
                    wallpaper: None,
                    live_options: None,
                });
            }
            Command::Configure {
                subscription_url,
                live_url,
            } => {
                if subscription_url.is_none() && live_url.is_none() {
                    return Err("没有配置变更".into());
                }
                for value in [&subscription_url, &live_url].into_iter().flatten() {
                    let value = value.trim();
                    if value.len() > 8192
                        || (!value.is_empty() && tvbox_network::ValidatedUrl::new(value).is_err())
                    {
                        return Err("配置地址无效".into());
                    }
                }
                // The legacy endpoint changes these independently. Keep the
                // live change even if fetching a subscription later fails; one
                // job/generation owns both changes and reports partial failure.
                let live_changed = live_url.is_some();
                if let Some(url) = live_url {
                    self.save_live_url(url.trim())?;
                }
                let result = match subscription_url {
                    Some(url) => self.run(generation, Command::Subscription { url }, token),
                    None => self.run(generation, Command::Settings, token),
                };
                match result {
                    Ok(mut event) => {
                        if live_changed {
                            let message = match &mut event {
                                Event::Items { message, .. } | Event::Home { message, .. } => {
                                    Some(message)
                                }
                                _ => None,
                            };
                            if let Some(message) = message {
                                let prefix = "直播地址已保存";
                                *message = if message.is_empty() {
                                    prefix.into()
                                } else {
                                    format!("{prefix}；{message}")
                                };
                            }
                        }
                        return Ok(event);
                    }
                    Err(error) if live_changed => {
                        return Err(format!("直播地址已保存；订阅未应用: {error}"));
                    }
                    Err(error) => return Err(error),
                }
            }
            Command::LiveUrl(url) => {
                let url = url.trim().to_owned();
                if url.len() > 8192
                    || (!url.is_empty() && tvbox_network::ValidatedUrl::new(&url).is_err())
                {
                    return Err("直播 URL 无效".into());
                }
                self.save_live_url(&url)?;
                return self.run(generation, Command::Live, token);
            }
            Command::Live => {
                let subscription = self.subscription.as_ref().cloned();
                let override_url = self.configured_live_url()?;
                let use_builtin_live = self.live_url_is_unconfigured()?;
                let builtin_sources = override_url.is_none() && use_builtin_live;
                let external = override_url
                    .map(|url| serde_json::json!([{"name":"自定义直播","url":url}]))
                    .or_else(|| {
                        use_builtin_live.then(
                            || serde_json::json!([{"name":"默认直播","url":DEFAULT_LIVE_URL}]),
                        )
                    });
                let lives = external
                    .as_ref()
                    .or_else(|| {
                        subscription
                            .as_ref()
                            .and_then(|subscription| subscription.live_config())
                    })
                    .ok_or("没有直播配置")?;
                let live_timeout = self
                    .user
                    .setting("live_connect_timeout")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| (1..=120).contains(value))
                    .unwrap_or(10);
                let live_http = self
                    .http
                    .with_maximum_timeout(std::time::Duration::from_secs(live_timeout))
                    .map_err(|error| error.to_string())?;
                let reverse_channels = self
                    .user
                    .setting("live_channel_reverse")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let base = subscription
                    .as_ref()
                    .map(|subscription| subscription.base());
                let mut channels =
                    crate::live::inline_json(lives, base).map_err(|error| error.to_string())?;
                for group in lives.as_array().ok_or("直播配置不是数组")? {
                    let Some(mut url) =
                        group.get("url").and_then(Value::as_str).map(str::to_string)
                    else {
                        continue;
                    };
                    url = legacy_live_source_url(&url, token)?;
                    let (request_url, config_key) = match legacy_config_url(&url) {
                        Ok(value) => value,
                        Err(_) => {
                            // One malformed group in a subscription must not
                            // hide every valid channel from the remaining
                            // groups. Older configs commonly contain a bare
                            // placeholder or an empty URL here.
                            continue;
                        }
                    };
                    let request = match Request::builder(&request_url).and_then(|builder| {
                        builder
                            .redirect_policy(tvbox_network::RedirectPolicy {
                                max_redirects: 5,
                                allow_cross_origin: true,
                                preserve_method: false,
                            })
                            .max_response_body_bytes(crate::live::MAX_LIVE_BYTES)
                            .cancellation_token(network_token(token))
                            .build()
                    }) {
                        Ok(request) => request,
                        Err(_) => continue,
                    };
                    runtime_android_log("live fetch start");
                    let response = match NetworkClient::new(live_http.clone()).execute(request) {
                        Ok(response) => response,
                        Err(error) if builtin_sources => {
                            runtime_android_log(&format!("live fetch failed builtin: {error}"));
                            continue;
                        }
                        Err(error) => return Err(error.to_string()),
                    };
                    runtime_android_log(&format!(
                        "live fetch response status={}",
                        response.status()
                    ));
                    if !(200..=299).contains(&response.status()) {
                        if builtin_sources {
                            continue;
                        }
                        return Err(format!("直播配置返回 HTTP {}", response.status()));
                    }
                    let effective_url = response.url().as_str().to_owned();
                    let base = url::Url::parse(&effective_url).map_err(|_| "直播 URL 无效")?;
                    let body =
                        legacy_config_content(response.body(), config_key.as_deref(), token)?;
                    runtime_android_log(&format!("live fetch body bytes={}", body.len()));
                    match crate::live::parse(&body, Some(&base)) {
                        Ok(mut loaded) => {
                            runtime_android_log(&format!("live parse channels={}", loaded.len()));
                            channels.append(&mut loaded)
                        }
                        Err(crate::live::LiveError::HlsPlaylist) => {
                            channels.push(crate::live::Channel {
                                name: group
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("直播")
                                    .into(),
                                group: String::new(),
                                urls: vec![effective_url],
                                source_names: vec![String::new()],
                                logo: None,
                                epg_id: None,
                                epg_now: None,
                                password: None,
                            })
                        }
                        Err(error) if builtin_sources => {
                            runtime_android_log(&format!("live parse failed builtin: {error}"));
                            continue;
                        }
                        Err(error) => return Err(error.to_string()),
                    }
                    if channels.len() > crate::live::MAX_CHANNELS {
                        return Err("直播频道数量超过上限".into());
                    }
                }
                if channels.is_empty() {
                    return Err(if builtin_sources {
                        "默认直播源暂时不可用，请在设置中更换直播地址"
                    } else {
                        "直播源没有可用频道"
                    }
                    .into());
                }
                if reverse_channels {
                    channels.reverse();
                }
                items = ui::live_items(channels);
                page = Page::Live;
                title = "直播频道".into();
            }
            Command::Subscription { url } => {
                let url = url.trim().to_owned();
                if url.len() > 8192 {
                    runtime_android_log("subscription URL exceeds length limit");
                    return Err("订阅 URL 无效".into());
                }
                if !url.is_empty() {
                    if let Err(error) = tvbox_network::ValidatedUrl::new(&url) {
                        runtime_android_log(&format!(
                            "subscription command URL invalid {url}: {error}"
                        ));
                        return Err("订阅 URL 无效".into());
                    }
                }
                if url.is_empty() {
                    self.reset_sources(token)?;
                    self.configuration
                        .write(&serde_json::json!({"url":""}))
                        .map_err(|error| error.to_string())?;
                    self.user
                        .set_setting("wallpaper", Value::String(String::new()))
                        .map_err(|error| error.to_string())?;
                    self.subscription = None;
                    return Ok(Event::Items {
                        generation,
                        page: Page::Sources,
                        source: None,
                        title: "订阅与来源".into(),
                        items: self.sources()?,
                        message: "订阅地址已清除，历史与收藏未删除".into(),
                        wallpaper: self.wallpaper_url()?,
                        live_options: None,
                    });
                }
                self.remember_history("api_history", &url, 30)?;
                let (_, subscription) = fetch_subscription(&url, &self.http, token)?;
                if token.is_cancelled() {
                    return Err("请求已取消".into());
                }
                self.reset_sources(token)?;
                self.configuration
                    .write(&serde_json::json!({"url":url,"subscription":subscription.document()}))
                    .map_err(|error| error.to_string())?;
                if let Some(wallpaper) = subscription.wallpaper() {
                    self.user
                        .set_setting("wallpaper", Value::String(wallpaper.to_owned()))
                        .map_err(|error| error.to_string())?;
                }
                self.subscription = Some(Arc::new(subscription));
                page = Page::Sources;
                title = "订阅与来源".into();
                items = self.sources()?;
                // HomeActivity reloads the selected source immediately after a
                // subscription is accepted. Keep the same flow so a successful
                // subscription lands on the real home rail with its source
                // header, category tabs and recommendations instead of leaving
                // the user on a configuration-only page. A source whose home
                // endpoint is temporarily unavailable is skipped so the next
                // usable source can still open the real home rail. If every
                // source fails, fall back to the source list with a bounded
                // status message.
                let home_sources = self
                    .subscription
                    .as_ref()
                    .map(|subscription| {
                        subscription
                            .sources()
                            .filter(|source| source.selectable())
                            .map(|source| source.key().to_owned())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                for source in home_sources {
                    match self.run(generation, Command::Home { source }, token) {
                        Ok(Event::Home {
                            generation,
                            data,
                            message,
                        }) => {
                            return Ok(Event::Home {
                                generation,
                                data,
                                message: if message.is_empty() {
                                    "订阅已更新".into()
                                } else {
                                    format!("订阅已更新\n{message}")
                                },
                            });
                        }
                        Ok(event) => return Ok(event),
                        Err(error) => {
                            message = format!(
                                "订阅已更新，首页暂不可用: {}",
                                error.chars().take(192).collect::<String>()
                            );
                        }
                    }
                }
            }
            Command::Sources => {
                page = Page::Sources;
                title = "订阅与来源".into();
                items = self.sources()?;
                if items.is_empty() {
                    message = "未设置订阅。可通过原生输入或本地管理设置 URL。".into();
                }
            }
            Command::Home { source: id } => {
                self.user
                    .activate_source(&id)
                    .map_err(|error| error.to_string())?;
                let result = self.fetch(&id, ApiOperation::Home, token)?;
                let category_order = self
                    .subscription
                    .as_ref()
                    .and_then(|subscription| subscription.source(&id))
                    .and_then(|source| source.fields().get("categories"))
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .take(127)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let categories =
                    ui::order_category_items(ui::category_items(&id, &result), &category_order);
                let name = self
                    .subscription
                    .as_ref()
                    .and_then(|s| s.source(&id))
                    .map(|s| s.name().to_owned())
                    .unwrap_or_else(|| id.clone());
                let home_rec = self
                    .user
                    .setting("home_rec")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value < 3)
                    .unwrap_or(0);
                let recommendation_grid = self
                    .user
                    .setting("home_rec_style")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let mut recommendations = match home_rec {
                    2 => self
                        .user
                        .history_page(0, 30)
                        .map_err(|error| error.to_string())?
                        .into_iter()
                        .map(|record| {
                            let mut entry = item(
                                record.title,
                                format!(
                                    "{} · 第 {} 集",
                                    record.play_flag,
                                    record.play_index.saturating_add(1)
                                ),
                                ui::Action::Detail {
                                    source: record.source,
                                    id: record.id,
                                },
                            );
                            entry.card.style = crate::ui_scene::CardStyle::Poster;
                            entry.card.poster_url =
                                (!record.poster.is_empty()).then_some(record.poster);
                            entry
                        })
                        .collect::<Vec<_>>(),
                    0 => match self.remote_home_recommendations(token) {
                        Ok(items) => items,
                        Err(error) => {
                            message = format!(
                                "豆瓣热播暂不可用: {}",
                                error.chars().take(256).collect::<String>()
                            );
                            ui::catalog_items(&id, &result)
                        }
                    },
                    _ => ui::catalog_items(&id, &result),
                };
                if home_rec == 1 || (recommendations.is_empty() && !token.is_cancelled()) {
                    match self.fetch(&id, ApiOperation::HomeVideos, token) {
                        Ok(result) => recommendations = ui::catalog_items(&id, &result),
                        Err(error) => {
                            message = format!(
                                "推荐暂不可用: {}",
                                error.chars().take(256).collect::<String>()
                            )
                        }
                    }
                }
                // Keep the home rail responsive when a provider returns an
                // unexpectedly large recommendation list. The original home
                // screen shows a bounded first window and category paging is
                // still available for the complete catalogue.
                recommendations.truncate(30);
                // `item_user_hot_vod.xml` is the single recommendation item
                // used by the legacy home screen. `HOME_REC_STYLE` changes
                // its list/grid orientation and span count, while the card
                // itself always remains a poster with its footer, cover and
                // focus treatment. Keep the model as Poster here so the Rust
                // renderer cannot replace the original poster rail with a
                // text-only glass button when the list mode is selected.
                for entry in &mut recommendations {
                    entry.card.style = crate::ui_scene::CardStyle::Poster;
                }
                return Ok(Event::Home {
                    generation,
                    data: ui::HomeData {
                        source: id,
                        name,
                        wallpaper: self
                            .user
                            .setting("wallpaper")
                            .map_err(|error| error.to_string())?
                            .and_then(|value| value.as_str().map(str::to_owned)),
                        categories,
                        recommendations,
                        recommendation_grid,
                        recommendation_history: home_rec == 2,
                    },
                    message,
                });
            }
            Command::Catalog {
                source: id,
                id: category,
                page: position,
                filters,
            } => {
                let result = self.fetch(
                    &id,
                    ApiOperation::Category {
                        id: category.clone(),
                        page: position,
                        filters: filters.clone(),
                    },
                    token,
                )?;
                page = Page::Catalog;
                title = format!("影视目录 · 第 {position} 页");
                let catalog = ui::catalog_items(&id, &result);
                let has_results = !catalog.is_empty();
                items = ui::category_filter_items(&id, &category, &result, &filters);
                items.extend(catalog);
                if position > 1 {
                    items.insert(
                        0,
                        item(
                            "上一页",
                            "",
                            ui::Action::Category {
                                source: id.clone(),
                                id: category.clone(),
                                page: position - 1,
                                filters: filters.clone(),
                            },
                        ),
                    );
                }
                if has_results {
                    items.push(item(
                        "下一页",
                        "",
                        ui::Action::Category {
                            source: id.clone(),
                            id: category,
                            page: position.saturating_add(1),
                            filters,
                        },
                    ));
                }
                source = Some(id);
            }
            Command::Detail {
                source: id,
                id: video,
            } => {
                let result = self.fetch(&id, ApiOperation::Detail { ids: vec![video] }, token)?;
                let name = self
                    .subscription
                    .as_ref()
                    .and_then(|s| s.source(&id))
                    .map(|s| s.name().to_owned())
                    .unwrap_or_else(|| id.clone());
                let mut model = ui::DetailModel::from_document(&id, &name, &result)?;
                let multi_line = self
                    .user
                    .setting("multi_line")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                if !multi_line {
                    model.groups.truncate(1);
                }
                if let Some(record) = self
                    .user
                    .history(&id, &model.id)
                    .map_err(|error| error.to_string())?
                {
                    if !record.play_flag.is_empty() {
                        if let Some(index) = model
                            .groups
                            .iter()
                            .position(|group| group.flag == record.play_flag)
                        {
                            model.header.active_flag = index;
                        }
                    }
                    model.header.reversed = record.reverse_sort;
                    model.header.resume_episode = Some(record.play_index as usize);
                }
                model.header.preview_enabled = self
                    .user
                    .setting("show_preview")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                model.header.favorited = self
                    .user
                    .favorite(&id, &model.id)
                    .map_err(|e| e.to_string())?
                    .is_some();
                return Ok(Event::Detail { generation, model });
            }
            Command::SearchHistory => {
                let history = self
                    .user
                    .setting("search_history")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_array().cloned())
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect::<Vec<_>>();
                let hot = match self.remote_hot_words(token) {
                    Ok(words) if !words.is_empty() => {
                        let _ = self.user.set_setting(
                            "search_hot_words",
                            Value::Array(words.iter().cloned().map(Value::String).collect()),
                        );
                        words
                    }
                    _ => self
                        .user
                        .setting("search_hot_words")
                        .ok()
                        .flatten()
                        .and_then(|value| value.as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|value| value.as_str().map(str::to_owned))
                        .take(20)
                        .collect(),
                };
                return Ok(Event::Items {
                    generation,
                    page: Page::Search,
                    source: None,
                    title: "搜索".into(),
                    items: ui::search_items_with_history_and_hot(&history, &hot),
                    message: String::new(),
                    wallpaper: self.wallpaper_url()?,
                    live_options: None,
                });
            }
            Command::SearchAll { keyword } => return self.search_all(generation, keyword, token),
            Command::Search {
                source: id,
                keyword,
            } => {
                self.remember_history("search_history", &keyword, 30)?;
                let result = self.fetch(
                    &id,
                    ApiOperation::Search {
                        keyword: keyword.clone(),
                        quick: self
                            .user
                            .setting("fast_search")
                            .map_err(|error| error.to_string())?
                            .and_then(|value| value.as_bool())
                            .unwrap_or(false),
                    },
                    token,
                )?;
                page = Page::Search;
                title = format!("搜索 · {keyword}");
                items = ui::catalog_items(&id, &result);
                let thumbnail = self
                    .user
                    .setting("search_view")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0)
                    == 1;
                if !thumbnail {
                    for entry in &mut items {
                        entry.card.style = crate::ui_scene::CardStyle::GlassButton;
                    }
                }
                let history = self
                    .user
                    .setting("search_history")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_array().cloned())
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect::<Vec<_>>();
                let mut history_items = ui::search_history_items(&history);
                history_items.append(&mut items);
                items = history_items;
                source = Some(id);
            }
            Command::Play {
                source: id,
                flag,
                id: episode,
                video_id,
                title,
                play_index,
                previous_id,
                next_id,
            } => {
                if id == "__live" {
                    let mut live_url = episode;
                    let scheme = crate::play_resolver::classify_playback_url(&live_url);
                    if matches!(
                        scheme,
                        crate::play_resolver::PlaybackScheme::Thunder
                            | crate::play_resolver::PlaybackScheme::Magnet
                            | crate::play_resolver::PlaybackScheme::Torrent
                            | crate::play_resolver::PlaybackScheme::Ed2k
                    ) {
                        let resolved = crate::special_download::resolve_special(
                            &live_url,
                            &self.directory.join("special-downloads"),
                            &self.http,
                            network_token(token),
                        )
                        .map_err(|error| format!("特殊下载失败: {error}"))?;
                        live_url = url::Url::from_file_path(&resolved.local_path)
                            .map_err(|_| "特殊下载路径无效".to_string())?
                            .to_string();
                    }
                    return Ok(Event::Player {
                        generation,
                        source: id,
                        result: serde_json::json!({
                            "url": live_url,
                            "parse": 0,
                            "flag": flag,
                            "downmix": self.user.setting("downmix")
                                .map_err(|error| error.to_string())?
                                .and_then(|value| value.as_bool())
                                .unwrap_or(true),
                            "audio_passthrough": self.user.setting("audio_passthrough")
                                .map_err(|error| error.to_string())?
                                .and_then(|value| value.as_bool())
                                .unwrap_or(false),
                            "play_render": self.user.setting("play_render")
                                .map_err(|error| error.to_string())?
                                .and_then(|value| value.as_u64())
                                .filter(|value| *value == 1)
                                .unwrap_or(1),
                            "screen_display": self.user.setting("screen_display")
                                .map_err(|error| error.to_string())?
                                .and_then(|value| value.as_u64())
                                .filter(|value| matches!(*value, 0 | 8))
                                .unwrap_or(8),
                        }),
                    });
                }
                let playback_flag = flag.clone();
                let result = self.fetch(&id, ApiOperation::Play { flag, id: episode }, token)?;
                let parsers = self
                    .subscription
                    .as_ref()
                    .and_then(|subscription| subscription.parser_config());
                let parse_webview = self
                    .user
                    .setting("parse_webview")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let parse_requested = result
                    .get("parse")
                    .and_then(|value| {
                        value
                            .as_i64()
                            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
                    })
                    .unwrap_or(0)
                    != 0;
                let mut result = result;
                if parse_requested
                    && result
                        .get("playUrl")
                        .and_then(|value| value.as_str())
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .is_none()
                {
                    let default_parse = self
                        .user
                        .setting("default_parse")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .filter(|value| !value.trim().is_empty());
                    if let Some(name) = default_parse {
                        if parsers
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|entries| {
                                entries.iter().any(|parser| {
                                    parser.get("name").and_then(serde_json::Value::as_str)
                                        == Some(name.as_str())
                                })
                            })
                        {
                            if let Some(object) = result.as_object_mut() {
                                object.insert(
                                    "playUrl".into(),
                                    serde_json::Value::String(format!("parse:{name}")),
                                );
                            }
                        }
                    }
                }
                let mut result = if parse_webview || parse_requested {
                    crate::play_resolver::resolve_with_rules(
                        result,
                        parsers,
                        self.subscription
                            .as_ref()
                            .and_then(|subscription| subscription.document().get("rules")),
                        &self.http,
                        network_token(token),
                    )?
                } else {
                    // Keep direct API results usable while honoring the user's
                    // choice to disable player page parsing. A non direct
                    // result is rejected later with the normal clear error.
                    result
                };
                let purify = self
                    .user
                    .setting("m3u8_pure")
                    .map_err(|error| error.to_string())?
                    .or_else(|| self.user.setting("m3u8_purify").ok().flatten())
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                if purify {
                    result = self.purify_m3u8_result(result, token)?;
                }
                if let Some(url) = result.get("url").and_then(Value::as_str).map(str::to_owned) {
                    let scheme = crate::play_resolver::classify_playback_url(&url);
                    if matches!(
                        scheme,
                        crate::play_resolver::PlaybackScheme::Thunder
                            | crate::play_resolver::PlaybackScheme::Magnet
                            | crate::play_resolver::PlaybackScheme::Torrent
                            | crate::play_resolver::PlaybackScheme::Ed2k
                    ) {
                        let cache = self.directory.join("special-downloads");
                        let resolved = crate::special_download::resolve_special(
                            &url,
                            &cache,
                            &self.http,
                            network_token(token),
                        )
                        .map_err(|error| format!("特殊下载失败: {error}"))?;
                        let local = url::Url::from_file_path(&resolved.local_path)
                            .map_err(|_| "特殊下载路径无效".to_string())?;
                        if let Some(object) = result.as_object_mut() {
                            object.insert("url".into(), Value::String(local.to_string()));
                            object.insert("parse".into(), Value::from(0));
                        }
                    }
                }
                let history_record = self
                    .user
                    .history(&id, &video_id)
                    .map_err(|error| error.to_string())?;
                let history_player_cfg = history_record
                    .as_ref()
                    .and_then(|record| serde_json::from_str::<Value>(&record.player_cfg).ok())
                    .filter(|value| value.is_object());
                let resume = history_record
                    .as_ref()
                    .map(|record| record.position_ms)
                    .unwrap_or(0);
                let global_play_scale = self
                    .user
                    .setting("play_scale")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value < 6);
                let global_play_render = self
                    .user
                    .setting("play_render")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value == 1);
                let fields = result.as_object_mut().ok_or("播放信息无效")?;
                fields.insert("video_id".into(), Value::String(video_id));
                fields.insert("title".into(), Value::String(title));
                fields.insert("flag".into(), Value::String(playback_flag));
                fields.insert("play_index".into(), Value::from(play_index));
                fields.insert("resume_ms".into(), Value::from(resume));
                if let Some(track) = history_player_cfg
                    .as_ref()
                    .and_then(|value| value.get("at"))
                    .and_then(Value::as_u64)
                {
                    fields.entry("audio_track").or_insert(Value::from(track));
                }
                if let Some(track) = history_player_cfg
                    .as_ref()
                    .and_then(|value| value.get("st"))
                    .and_then(Value::as_u64)
                {
                    fields.entry("subtitle_track").or_insert(Value::from(track));
                }
                if let Some(speed) = history_player_cfg
                    .as_ref()
                    .and_then(|value| value.get("sp"))
                    .and_then(Value::as_u64)
                    .filter(|value| (250..=4000).contains(value))
                {
                    fields.entry("speed_milli").or_insert(Value::from(speed));
                }
                fields.insert(
                    "previous_id".into(),
                    previous_id.map_or(Value::Null, Value::String),
                );
                fields.insert("next_id".into(), next_id.map_or(Value::Null, Value::String));
                fields.insert(
                    "play_scale".into(),
                    history_player_cfg
                        .as_ref()
                        .and_then(|value| value.get("sc"))
                        .and_then(Value::as_u64)
                        .filter(|value| *value < 6)
                        .or(global_play_scale)
                        .map_or_else(|| Value::from(0), Value::from),
                );
                fields.insert(
                    "play_render".into(),
                    history_player_cfg
                        .as_ref()
                        .and_then(|value| value.get("pr"))
                        .and_then(Value::as_u64)
                        .filter(|value| *value == 1)
                        .or(global_play_render)
                        .map_or_else(|| Value::from(1), Value::from),
                );
                fields.insert(
                    "screen_display".into(),
                    self.user
                        .setting("screen_display")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_u64())
                        .filter(|value| matches!(*value, 0 | 8))
                        .map_or_else(|| Value::from(8), Value::from),
                );
                fields.insert(
                    "play_time_step".into(),
                    self.user
                        .setting("play_time_step")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_u64())
                        .filter(|value| (5..=600).contains(value))
                        .map_or_else(|| Value::from(30), Value::from),
                );
                fields.insert(
                    "subtitle_text_size".into(),
                    self.user
                        .setting("subtitle_text_size")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_u64())
                        .filter(|value| (10..=64).contains(value))
                        .map_or_else(|| Value::from(22), Value::from),
                );
                fields.insert(
                    "subtitle_time_delay".into(),
                    self.user
                        .setting("subtitle_time_delay")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_i64())
                        .filter(|value| (-120_000..=120_000).contains(value))
                        .map_or_else(|| Value::from(0), Value::from),
                );
                fields.insert(
                    "play_type".into(),
                    self.user
                        .setting("play_type")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_u64())
                        .map_or_else(|| Value::from(0), Value::from),
                );
                fields.insert(
                    "remote_tvbox_host".into(),
                    self.user
                        .setting("remote_tvbox_host")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_str().map(str::to_owned))
                        .map_or_else(|| Value::String(String::new()), Value::String),
                );
                fields.insert(
                    "downmix".into(),
                    self.user
                        .setting("downmix")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_bool())
                        .map_or_else(|| Value::Bool(true), Value::Bool),
                );
                fields.insert(
                    "audio_passthrough".into(),
                    self.user
                        .setting("audio_passthrough")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_bool())
                        .map_or_else(|| Value::Bool(false), Value::Bool),
                );
                return Ok(Event::Player {
                    generation,
                    source: id,
                    result,
                });
            }
            Command::SpecialPlayback { source, url, title } => {
                let scheme = crate::play_resolver::classify_playback_url(&url);
                if !matches!(
                    scheme,
                    crate::play_resolver::PlaybackScheme::Thunder
                        | crate::play_resolver::PlaybackScheme::Magnet
                        | crate::play_resolver::PlaybackScheme::Torrent
                        | crate::play_resolver::PlaybackScheme::Ed2k
                ) {
                    return Err("不是特殊下载地址".into());
                }
                let resolved = crate::special_download::resolve_special(
                    &url,
                    &self.directory.join("special-downloads"),
                    &self.http,
                    network_token(token),
                )
                .map_err(|error| format!("特殊下载失败: {error}"))?;
                let local = url::Url::from_file_path(&resolved.local_path)
                    .map_err(|_| "特殊下载路径无效".to_string())?;
                return Ok(Event::Player {
                    generation,
                    source,
                    result: serde_json::json!({
                        "url": local.to_string(),
                        "title": title,
                        "parse": 0,
                    }),
                });
            }
            Command::History(record) => {
                self.user
                    .record_history_with_limit(record, self.history_limit()?)
                    .map_err(|error| error.to_string())?;
                return Ok(Event::Notice {
                    generation,
                    message: String::new(),
                });
            }
            Command::Library { favorites } => {
                let records = if favorites {
                    self.user.favorites_page(0, 100)
                } else {
                    self.user.history_page(0, 100)
                }
                .map_err(|error| error.to_string())?;
                items = records
                    .into_iter()
                    .map(|record| {
                        let subtitle = if favorites {
                            "收藏".to_string()
                        } else if record.play_flag.is_empty() {
                            format!(
                                "{} ms · 第 {} 集",
                                record.position_ms,
                                record.play_index.saturating_add(1)
                            )
                        } else {
                            format!(
                                "{} · {} ms · 第 {} 集",
                                record.play_flag,
                                record.position_ms,
                                record.play_index.saturating_add(1)
                            )
                        };
                        let mut entry = item(
                            record.title,
                            subtitle,
                            ui::Action::Detail {
                                source: record.source,
                                id: record.id,
                            },
                        );
                        entry.card.style = crate::ui_scene::CardStyle::Poster;
                        entry.card.poster_url =
                            (!record.poster.is_empty()).then_some(record.poster);
                        entry
                    })
                    .collect();
                // Keep the clear-all control in the same bounded list scene so
                // it participates in normal focus navigation and remains
                // available when the collection is non-empty.
                items.push(item(
                    "删除模式",
                    "选择条目后删除观看记录",
                    ui::Action::ToggleLibraryDelete { favorites },
                ));
                items.push(item(
                    if favorites {
                        "清空收藏"
                    } else {
                        "清空观看历史"
                    },
                    "删除当前列表中的全部记录",
                    ui::Action::ClearLibrary { favorites },
                ));
                page = if favorites {
                    Page::Favorites
                } else {
                    Page::History
                };
                title = if favorites { "收藏" } else { "观看历史" }.into();
            }
            Command::Setting { key, value } => {
                let mut notice = None;
                if key == "history_num" {
                    let index = value.as_u64().ok_or("历史保留设置无效")?;
                    self.user
                        .set_history_retention(index)
                        .map_err(|error| error.to_string())?;
                } else if key == "backup_now" {
                    let backup_dir = self.directory.join("backups");
                    std::fs::create_dir_all(&backup_dir).map_err(|error| error.to_string())?;
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(|error| error.to_string())?
                        .as_secs();
                    let path = backup_dir.join(format!("tvbox-rust-{stamp}"));
                    std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
                    self.user
                        .export_backup(path.join("state.json"))
                        .map_err(|error| error.to_string())?;
                    let runtime_state = self
                        .configuration
                        .read()
                        .map_err(|error| error.to_string())?
                        .unwrap_or_else(|| serde_json::json!({"url":""}));
                    std::fs::write(
                        path.join("runtime.json"),
                        serde_json::to_vec(&runtime_state).map_err(|error| error.to_string())?,
                    )
                    .map_err(|error| error.to_string())?;
                    // Keep a bounded rolling history so repeated manual backups cannot
                    // consume the application's storage indefinitely. Only complete
                    // bundles are eligible for pruning.
                    let mut completed = std::fs::read_dir(&backup_dir)
                        .map_err(|error| error.to_string())?
                        .filter_map(Result::ok)
                        .filter(|entry| {
                            entry.path().is_dir()
                                && entry.path().join("state.json").is_file()
                                && entry.path().join("runtime.json").is_file()
                        })
                        .collect::<Vec<_>>();
                    completed.sort_by_key(|entry| {
                        entry
                            .metadata()
                            .and_then(|metadata| metadata.modified())
                            .ok()
                    });
                    while completed.len() > MAX_BACKUP_BUNDLES {
                        if let Some(oldest) = completed.first() {
                            std::fs::remove_dir_all(oldest.path())
                                .map_err(|error| error.to_string())?;
                        }
                        completed.remove(0);
                    }
                    notice = Some(format!("备份已保存: {}", path.display()));
                } else if key == "migrate_legacy" {
                    let report = self
                        .user
                        .import_legacy_directory(&self.directory)
                        .map_err(|error| error.to_string())?;
                    notice = Some(format!(
                        "迁移完成: 历史 {} · 收藏 {} · 设置 {}",
                        report.history_imported,
                        report.favorites_imported,
                        report.settings_imported
                    ));
                } else if key == "restore_backup" {
                    let backup_dir = self.directory.join("backups");
                    if !backup_dir.is_dir() {
                        return Err("没有可恢复的备份".into());
                    }
                    let mut bundles = std::fs::read_dir(&backup_dir)
                        .map_err(|error| error.to_string())?
                        .filter_map(Result::ok)
                        .filter(|entry| {
                            entry.path().is_dir() && entry.path().join("state.json").is_file()
                        })
                        .collect::<Vec<_>>();
                    bundles.sort_by_key(|entry| {
                        entry
                            .metadata()
                            .and_then(|metadata| metadata.modified())
                            .ok()
                    });
                    let bundle = bundles.last().map(|entry| entry.path());
                    let (path, runtime_path) = if let Some(bundle) = bundle {
                        (bundle.join("state.json"), Some(bundle.join("runtime.json")))
                    } else {
                        let legacy = std::fs::read_dir(&backup_dir)
                            .map_err(|error| error.to_string())?
                            .filter_map(Result::ok)
                            .filter(|entry| {
                                entry.path().extension().and_then(|ext| ext.to_str())
                                    == Some("json")
                            })
                            .max_by_key(|entry| {
                                entry
                                    .metadata()
                                    .and_then(|metadata| metadata.modified())
                                    .ok()
                            })
                            .map(|entry| entry.path())
                            .ok_or("没有可恢复的备份")?;
                        (legacy, None)
                    };
                    // Validate the optional runtime document before replacing user state so a
                    // corrupt companion file cannot leave a half-restored backup.
                    let runtime_state =
                        if let Some(runtime_path) = runtime_path.filter(|path| path.is_file()) {
                            let file = std::fs::File::open(runtime_path)
                                .map_err(|error| error.to_string())?;
                            let mut bytes = Vec::new();
                            std::io::Read::by_ref(
                                &mut file.take((MAX_RUNTIME_BACKUP_BYTES + 1) as u64),
                            )
                            .read_to_end(&mut bytes)
                            .map_err(|error| error.to_string())?;
                            if bytes.len() > MAX_RUNTIME_BACKUP_BYTES {
                                return Err("runtime 备份超过大小限制".into());
                            }
                            let runtime_state: Value = serde_json::from_slice(&bytes)
                                .map_err(|error| error.to_string())?;
                            if !runtime_state.is_object() {
                                return Err("runtime 备份格式无效".into());
                            }
                            Some(runtime_state)
                        } else {
                            None
                        };
                    let report = self
                        .user
                        .restore_backup(&path)
                        .map_err(|error| error.to_string())?;
                    if let Some(runtime_state) = runtime_state {
                        self.configuration
                            .write(&runtime_state)
                            .map_err(|error| error.to_string())?;
                    }
                    notice = Some(format!(
                        "已恢复备份: 历史 {} · 收藏 {} · 设置 {}",
                        report.history_imported,
                        report.favorites_imported,
                        report.settings_imported
                    ));
                } else if key == "restore_backup_named" || key == "delete_backup_named" {
                    let name = value.as_str().ok_or("备份名称无效")?;
                    if name.is_empty()
                        || name.len() > 128
                        || name
                            .chars()
                            .any(|character| character == '/' || character == '\\')
                        || name == "."
                        || name == ".."
                    {
                        return Err("备份名称无效".into());
                    }
                    let bundle = self.directory.join("backups").join(name);
                    let canonical_root = self
                        .directory
                        .join("backups")
                        .canonicalize()
                        .map_err(|error| error.to_string())?;
                    let canonical_bundle =
                        bundle.canonicalize().map_err(|error| error.to_string())?;
                    if !canonical_bundle.starts_with(&canonical_root) || !canonical_bundle.is_dir()
                    {
                        return Err("备份路径无效".into());
                    }
                    if key == "delete_backup_named" {
                        std::fs::remove_dir_all(&canonical_bundle)
                            .map_err(|error| error.to_string())?;
                        notice = Some(format!("已删除备份: {name}"));
                    } else {
                        let state_path = canonical_bundle.join("state.json");
                        if !state_path.is_file() {
                            return Err("备份文件不存在".into());
                        }
                        let runtime_path = canonical_bundle.join("runtime.json");
                        let runtime_state = if runtime_path.is_file() {
                            let bytes =
                                std::fs::read(&runtime_path).map_err(|error| error.to_string())?;
                            if bytes.len() > MAX_RUNTIME_BACKUP_BYTES {
                                return Err("runtime 备份超过大小限制".into());
                            }
                            let state: Value = serde_json::from_slice(&bytes)
                                .map_err(|error| error.to_string())?;
                            if !state.is_object() {
                                return Err("runtime 备份格式无效".into());
                            }
                            Some(state)
                        } else {
                            None
                        };
                        let report = self
                            .user
                            .restore_backup(&state_path)
                            .map_err(|error| error.to_string())?;
                        if let Some(runtime_state) = runtime_state {
                            self.configuration
                                .write(&runtime_state)
                                .map_err(|error| error.to_string())?;
                        }
                        notice = Some(format!(
                            "已恢复备份: {} · 历史 {} · 收藏 {} · 设置 {}",
                            name,
                            report.history_imported,
                            report.favorites_imported,
                            report.settings_imported
                        ));
                    }
                } else if key == "clear_history" {
                    self.user
                        .clear_history()
                        .map_err(|error| error.to_string())?;
                    notice = Some("观看历史已清空".into());
                } else if key == "clear_favorites" {
                    self.user
                        .clear_favorites()
                        .map_err(|error| error.to_string())?;
                    notice = Some("收藏已清空".into());
                } else if key == "clear_caches" {
                    for name in ["rust-jar-cache", "rust-dex-cache", "rust-python"] {
                        let path = self.directory.join(name);
                        if path.is_dir() {
                            std::fs::remove_dir_all(&path).map_err(|error| error.to_string())?;
                        }
                    }
                    // Drop owners of deleted runtime files before the next
                    // source call. A live Python worker or JAR binding keeps
                    // stale paths and would otherwise fail after the cache
                    // clear until the process restarted.
                    self.python.take();
                    self.python_sources.clear();
                    self.jars.take();
                    self.jar_sources.clear();
                    self.jar_artifacts.clear();
                    // QuickJS workers retain compiled modules and native
                    // handles outside `modules`. Drop the owner as part of a
                    // cache clear so deleted artifacts cannot stay reachable
                    // and so the next request starts with a clean pool.
                    self.scripts.take();
                    self.modules.clear();
                    self.loaded.clear();
                    self.apis.clear();
                    notice = Some("播放与脚本缓存已清理".into());
                } else if key == "doh_url" {
                    let url = value.as_str().ok_or("DoH 地址必须是字符串")?.trim();
                    if url.is_empty() {
                        self.user
                            .set_setting(&key, Value::String(String::new()))
                            .map_err(|error| error.to_string())?;
                        notice = Some("DoH 已恢复系统解析".into());
                    } else {
                        let parsed = url::Url::parse(url).map_err(|_| "DoH 地址无效")?;
                        if parsed.scheme() != "https"
                            || parsed.host_str().is_none()
                            || parsed.username() != ""
                            || parsed.password().is_some()
                        {
                            return Err("DoH 必须使用无凭据 HTTPS 地址".into());
                        }
                        self.user
                            .set_setting(&key, Value::String(parsed.to_string()))
                            .map_err(|error| error.to_string())?;
                        notice = Some("DoH 地址已保存".into());
                    }
                } else if key == "remote_tvbox_host" {
                    let host = value.as_str().ok_or("远程 TVBox 地址必须是字符串")?.trim();
                    if host.len() > 255
                        || host.contains('/')
                        || host.contains(' ')
                        || host.is_empty()
                    {
                        return Err("远程 TVBox 地址应为 host:port".into());
                    }
                    self.user
                        .set_setting(&key, Value::String(host.to_owned()))
                        .map_err(|error| error.to_string())?;
                    notice = Some("远程 TVBox 地址已保存".into());
                } else if key == "play_render" {
                    let render = value.as_u64().ok_or("播放渲染设置无效")?;
                    if render != 1 {
                        return Err("当前原生播放器只支持硬件渲染".into());
                    }
                    self.user
                        .set_setting(&key, Value::from(render))
                        .map_err(|error| error.to_string())?;
                } else if key == "screen_display" {
                    let display = value.as_u64().ok_or("屏幕显示设置无效")?;
                    if !matches!(display, 0 | 8) {
                        return Err("屏幕显示设置无效".into());
                    }
                    self.user
                        .set_setting(&key, Value::from(display))
                        .map_err(|error| error.to_string())?;
                } else if key == "play_type" || key == "live_play_type" {
                    let kind = value.as_u64().ok_or("播放器类型无效")?;
                    if (key == "play_type" || key == "live_play_type")
                        && !matches!(kind, 0 | 10 | 11 | 12 | 13)
                    {
                        return Err("播放器类型无效".into());
                    }
                    self.user
                        .set_setting(&key, Value::from(kind))
                        .map_err(|error| error.to_string())?;
                } else if key == "wallpaper" {
                    let wallpaper = value.as_str().ok_or("壁纸地址必须是字符串")?.trim();
                    if wallpaper.len() > 8192 {
                        return Err("壁纸地址过长".into());
                    }
                    if !wallpaper.is_empty() {
                        let parsed = url::Url::parse(wallpaper).map_err(|_| "壁纸地址无效")?;
                        if !matches!(parsed.scheme(), "http" | "https")
                            || parsed.username() != ""
                            || parsed.password().is_some()
                        {
                            return Err("壁纸必须使用无凭据 HTTP(S) 地址".into());
                        }
                    }
                    self.user
                        .set_setting(&key, Value::String(wallpaper.to_owned()))
                        .map_err(|error| error.to_string())?;
                    notice = Some(if wallpaper.is_empty() {
                        "壁纸已重置".into()
                    } else {
                        "壁纸地址已保存".into()
                    });
                } else {
                    self.user
                        .set_setting(&key, value)
                        .map_err(|error| error.to_string())?;
                }
                let mut event = self.run(generation, Command::Settings, token)?;
                if let Some(notice) = notice {
                    if let Event::Items { message, .. } = &mut event {
                        *message = if message.is_empty() {
                            notice
                        } else {
                            format!("{notice}\n{message}")
                        };
                    }
                }
                return Ok(event);
            }
            Command::Settings => {
                page = Page::Settings;
                title = "设置".into();
                let enabled = self
                    .user
                    .setting("downmix")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let passthrough = self
                    .user
                    .setting("audio_passthrough")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let history_index = self
                    .user
                    .setting("history_num")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value <= 2)
                    .unwrap_or(0);
                let history_label = match history_index {
                    1 => "50 条",
                    2 => "100 条",
                    _ => "30 条",
                };
                let default_live = self
                    .user
                    .setting("DEFAULT_LOAD_LIVE")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let live_url = self.configured_live_url()?;
                let live_summary = live_url
                    .as_deref()
                    .map(|value| value.chars().take(160).collect::<String>())
                    .unwrap_or_else(|| "未配置".into());
                let play_scale = self
                    .user
                    .setting("play_scale")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value < 6)
                    .unwrap_or(0);
                let play_scale_labels = ["默认", "16:9", "4:3", "填充", "原始", "裁剪"];
                let play_render = self
                    .user
                    .setting("play_render")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value == 1)
                    .unwrap_or(1);
                let screen_display = self
                    .user
                    .setting("screen_display")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| matches!(*value, 0 | 8))
                    .unwrap_or(8);
                let play_type = self
                    .user
                    .setting("play_type")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let live_play_type = self
                    .user
                    .setting("live_play_type")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| matches!(value, 0 | 10 | 11 | 12 | 13))
                    .unwrap_or(0);
                let remote_host = self
                    .user
                    .setting("remote_tvbox_host")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let wallpaper = self
                    .user
                    .setting("wallpaper")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let subtitle_text_size = self
                    .user
                    .setting("subtitle_text_size")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| (10..=64).contains(value))
                    .unwrap_or(22);
                let subtitle_time_delay = self
                    .user
                    .setting("subtitle_time_delay")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_i64())
                    .filter(|value| (-120_000..=120_000).contains(value))
                    .unwrap_or(0);
                let show_preview = self
                    .user
                    .setting("show_preview")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let m3u8_pure = self
                    .user
                    .setting("m3u8_pure")
                    .map_err(|error| error.to_string())?
                    .or_else(|| self.user.setting("m3u8_purify").ok().flatten())
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let fast_search = self
                    .user
                    .setting("fast_search")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let multi_line = self
                    .user
                    .setting("multi_line")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let debug = self
                    .user
                    .setting("debug")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let parse_webview = self
                    .user
                    .setting("parse_webview")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let home_rec = self
                    .user
                    .setting("home_rec")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value < 3)
                    .unwrap_or(0);
                let home_rec_style = self
                    .user
                    .setting("home_rec_style")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let search_view = self
                    .user
                    .setting("search_view")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| *value < 2)
                    .unwrap_or(0);
                let live_reverse = self
                    .user
                    .setting("live_channel_reverse")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let live_cross_group = self
                    .user
                    .setting("live_cross_group")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let live_show_time = self
                    .user
                    .setting("live_show_time")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let live_show_net_speed = self
                    .user
                    .setting("live_show_net_speed")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let live_timeout = self
                    .user
                    .setting("live_connect_timeout")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_u64())
                    .filter(|value| (1..=120).contains(value))
                    .unwrap_or(10);
                let doh_url = self
                    .user
                    .setting("doh_url")
                    .map_err(|error| error.to_string())?
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let doh_label = if doh_url.is_empty() {
                    "系统 DNS"
                } else if doh_url.contains("cloudflare") {
                    "Cloudflare DNS"
                } else if doh_url.contains("google") {
                    "Google DNS"
                } else {
                    "自定义 DoH"
                };
                items = {
                    let mut items = vec![
                        item(
                            "立体声下混",
                            if enabled { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "downmix".into(),
                                value: Value::Bool(!enabled),
                            },
                        ),
                        item(
                            "音频直通",
                            if passthrough {
                                "开启（无硬件时回退 PCM）"
                            } else {
                                "关闭"
                            },
                            ui::Action::Setting {
                                key: "audio_passthrough".into(),
                                value: Value::Bool(!passthrough),
                            },
                        ),
                        item(
                            "网页解析回退",
                            if parse_webview { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "parse_webview".into(),
                                value: Value::Bool(!parse_webview),
                            },
                        ),
                        item(
                            "安全 DNS",
                            doh_label,
                            ui::Action::Setting {
                                key: "doh_url".into(),
                                value: Value::String(if doh_url.is_empty() {
                                    "https://cloudflare-dns.com/dns-query".into()
                                } else if doh_url.contains("cloudflare") {
                                    "https://dns.google/dns-query".into()
                                } else {
                                    String::new()
                                }),
                            },
                        ),
                        item(
                            "首页推荐",
                            ["豆瓣热播", "站点推荐", "观看历史"][home_rec as usize],
                            ui::Action::Setting {
                                key: "home_rec".into(),
                                value: Value::from((home_rec + 1) % 3),
                            },
                        ),
                        item(
                            "推荐卡片样式",
                            if home_rec_style { "海报" } else { "列表" },
                            ui::Action::Setting {
                                key: "home_rec_style".into(),
                                value: Value::Bool(!home_rec_style),
                            },
                        ),
                        item(
                            "搜索视图",
                            if search_view == 0 {
                                "文字列表"
                            } else {
                                "缩略图"
                            },
                            ui::Action::Setting {
                                key: "search_view".into(),
                                value: Value::from((search_view + 1) % 2),
                            },
                        ),
                        item(
                            "直播频道反序",
                            if live_reverse { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "live_channel_reverse".into(),
                                value: Value::Bool(!live_reverse),
                            },
                        ),
                        item(
                            "直播跨组换台",
                            if live_cross_group { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "live_cross_group".into(),
                                value: Value::Bool(!live_cross_group),
                            },
                        ),
                        item(
                            "直播显示时间",
                            if live_show_time { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "live_show_time".into(),
                                value: Value::Bool(!live_show_time),
                            },
                        ),
                        item(
                            "直播显示网速",
                            if live_show_net_speed {
                                "开启"
                            } else {
                                "关闭"
                            },
                            ui::Action::Setting {
                                key: "live_show_net_speed".into(),
                                value: Value::Bool(!live_show_net_speed),
                            },
                        ),
                        item(
                            "直播连接超时",
                            format!("{} 秒", live_timeout),
                            ui::Action::Setting {
                                key: "live_connect_timeout".into(),
                                value: Value::from(if live_timeout >= 30 {
                                    5
                                } else if live_timeout >= 20 {
                                    30
                                } else if live_timeout >= 10 {
                                    20
                                } else {
                                    10
                                }),
                            },
                        ),
                        item(
                            "历史保留",
                            history_label,
                            ui::Action::Setting {
                                key: "history_num".into(),
                                value: Value::from((history_index + 1) % 3),
                            },
                        ),
                        item("来源列表", "更换订阅来源", ui::Action::Open(Page::Sources)),
                        item(
                            "订阅 URL",
                            "添加或切换订阅",
                            ui::Action::LoadForm {
                                kind: crate::ui_form::FormKind::Subscription,
                                active: 0,
                                value: None,
                            },
                        ),
                        item(
                            "历史配置列表",
                            "选择或删除历史地址",
                            ui::Action::AddressHistory(ui::InputKind::Subscription),
                        ),
                        item(
                            "直播 URL",
                            live_summary,
                            ui::Action::LoadForm {
                                kind: crate::ui_form::FormKind::Subscription,
                                active: 1,
                                value: None,
                            },
                        ),
                        item(
                            "下次启动页面",
                            if default_live { "直播" } else { "点播" },
                            ui::Action::Setting {
                                key: "DEFAULT_LOAD_LIVE".into(),
                                value: Value::Bool(!default_live),
                            },
                        ),
                        item(
                            "WebDAV 设置",
                            "地址、用户名与密码统一保存",
                            ui::Action::LoadForm {
                                kind: crate::ui_form::FormKind::WebDav,
                                active: 0,
                                value: None,
                            },
                        ),
                        item(
                            "播放比例",
                            play_scale_labels[play_scale as usize],
                            ui::Action::Setting {
                                key: "play_scale".into(),
                                value: Value::from((play_scale + 1) % 6),
                            },
                        ),
                        item(
                            "播放渲染",
                            if play_render == 1 { "硬件渲染" } else { "兼容渲染" },
                            ui::Action::Setting {
                                key: "play_render".into(),
                                // The legacy selector exposes one supported
                                // producer mode. Keep older values readable,
                                // but never advertise a mode the backend does
                                // not implement.
                                value: Value::from(1),
                            },
                        ),
                        item(
                            "屏幕显示",
                            if screen_display == 0 { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "screen_display".into(),
                                value: Value::from(if screen_display == 0 { 8 } else { 0 }),
                            },
                        ),
                        item(
                            "播放器",
                            match play_type {
                                10 => "MX 播放器",
                                11 => "Reex 播放器",
                                12 => "Just 播放器",
                                13 => "附近 TVBox",
                                _ => "内置播放器",
                            },
                            ui::Action::Setting {
                                key: "play_type".into(),
                                value: Value::from(match play_type {
                                    0 => 10,
                                    10 => 11,
                                    11 => 12,
                                    12 => 13,
                                    _ => 0,
                                }),
                            },
                        ),
                        item(
                            "直播播放器",
                            match live_play_type {
                                10 => "MX 播放器",
                                11 => "Reex 播放器",
                                12 => "Just 播放器",
                                13 => "附近 TVBox",
                                _ => "内置播放器",
                            },
                            ui::Action::Setting {
                                key: "live_play_type".into(),
                                value: Value::from(match live_play_type {
                                    0 => 10,
                                    10 => 11,
                                    11 => 12,
                                    12 => 13,
                                    _ => 0,
                                }),
                            },
                        ),
                        item(
                            "附近 TVBox",
                            if remote_host.is_empty() {
                                "搜索局域网设备".into()
                            } else {
                                remote_host.clone()
                            },
                            ui::Action::RemoteSearch,
                        ),
                        item(
                            if wallpaper.is_empty() { "壁纸" } else { "换张壁纸" },
                            if wallpaper.is_empty() {
                                "订阅壁纸未设置"
                            } else {
                                "重新下载当前订阅壁纸"
                            },
                            ui::Action::Setting {
                                key: if wallpaper.is_empty() {
                                    "wallpaper".into()
                                } else {
                                    "wallpaper_refresh".into()
                                },
                                value: Value::String(if wallpaper.is_empty() {
                                    String::new()
                                } else {
                                    wallpaper.clone()
                                }),
                            },
                        ),
                        item(
                            "详情预览",
                            if show_preview { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "show_preview".into(),
                                value: Value::Bool(!show_preview),
                            },
                        ),
                        item(
                            "字幕字号",
                            format!("{} px", subtitle_text_size),
                            ui::Action::Setting {
                                key: "subtitle_text_size".into(),
                                value: Value::from(match subtitle_text_size {
                                    16 => 22,
                                    22 => 26,
                                    26 => 32,
                                    _ => 16,
                                }),
                            },
                        ),
                        item(
                            "字幕延时",
                            format!("{} ms", subtitle_time_delay),
                            ui::Action::Setting {
                                key: "subtitle_time_delay".into(),
                                value: Value::from(if subtitle_time_delay >= 120_000 {
                                    -120_000
                                } else {
                                    subtitle_time_delay + 500
                                }),
                            },
                        ),
                        item(
                            "M3U8 净化",
                            if m3u8_pure { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "m3u8_pure".into(),
                                value: Value::Bool(!m3u8_pure),
                            },
                        ),
                        item(
                            "快速搜索",
                            if fast_search { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "fast_search".into(),
                                value: Value::Bool(!fast_search),
                            },
                        ),
                        item(
                            "多线路显示",
                            if multi_line { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "multi_line".into(),
                                value: Value::Bool(!multi_line),
                            },
                        ),
                        item(
                            "调试日志",
                            if debug { "开启" } else { "关闭" },
                            ui::Action::Setting {
                                key: "debug".into(),
                                value: Value::Bool(!debug),
                            },
                        ),
                        item(
                            "立即备份",
                            "保存设置、历史和收藏",
                            ui::Action::Setting {
                                key: "backup_now".into(),
                                value: Value::Bool(true),
                            },
                        ),
                        item(
                            "迁移旧数据",
                            "导入目录中的 TVBox JSON 导出",
                            ui::Action::Setting {
                                key: "migrate_legacy".into(),
                                value: Value::Bool(true),
                            },
                        ),
                        item(
                            "恢复最近备份",
                                "恢复备份目录中的最新快照",
                            ui::Action::Setting {
                                key: "restore_backup".into(),
                                value: Value::Bool(true),
                            },
                        ),
                        item(
                            "清空观看历史",
                            "删除所有已保存的播放记录",
                            ui::Action::Setting {
                                key: "clear_history".into(),
                                value: Value::Bool(true),
                            },
                        ),
                        item(
                            "清空收藏",
                            "删除所有收藏项目",
                            ui::Action::Setting {
                                key: "clear_favorites".into(),
                                value: Value::Bool(true),
                            },
                        ),
                        item(
                            "清理播放缓存",
                            "删除 Rust 播放、脚本和 Python 缓存",
                            ui::Action::Setting {
                                key: "clear_caches".into(),
                                value: Value::Bool(true),
                            },
                        ),
                        item(
                            "关于",
                            format!("Rust 全功能迁移 · v{}", env!("CARGO_PKG_VERSION")),
                            ui::Action::Description(format!(
                                "TVBox Rust\nv{}\n\n原生播放、直播、WebDAV、字幕、订阅兼容和旧数据迁移由 Rust 服务统一调度。\n主机与 ARM32/ARM64 编译检查使用 E:\\tools 工具链。",
                                env!("CARGO_PKG_VERSION")
                            )),
                        ),
                    ];
                    if !wallpaper.is_empty() {
                        items.push(item(
                            "重置壁纸",
                            "恢复默认背景样式",
                            ui::Action::Setting {
                                key: "wallpaper".into(),
                                value: Value::String(String::new()),
                            },
                        ));
                    }
                    // Expose each bounded backup bundle so the legacy backup dialog's
                    // restore and delete actions remain available without a separate
                    // Android view. Names are treated as opaque directory components.
                    if let Ok(entries) = std::fs::read_dir(self.directory.join("backups")) {
                        let mut bundles = entries
                            .filter_map(Result::ok)
                            .filter(|entry| {
                                entry.path().is_dir() && entry.path().join("state.json").is_file()
                            })
                            .collect::<Vec<_>>();
                        bundles.sort_by_key(|entry| {
                            entry
                                .metadata()
                                .and_then(|metadata| metadata.modified())
                                .ok()
                        });
                        for entry in bundles.into_iter().rev().take(MAX_BACKUP_BUNDLES) {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            items.push(item(
                                format!("恢复备份 · {name}"),
                                "点击恢复此快照",
                                ui::Action::Setting {
                                    key: "restore_backup_named".into(),
                                    value: Value::String(name.clone()),
                                },
                            ));
                            items.push(item(
                                format!("删除备份 · {name}"),
                                "删除此快照",
                                ui::Action::Setting {
                                    key: "delete_backup_named".into(),
                                    value: Value::String(name),
                                },
                            ));
                        }
                    }
                    items
                };
            }
            Command::WebDavSetting { field, value } => {
                if !matches!(field.as_str(), "base" | "username" | "password") || value.len() > 8192
                {
                    return Err("WebDAV 设置无效".into());
                }
                let value = match field.as_str() {
                    "base" => crate::webdav::WebDavClient::normalize_address(&value)
                        .map_err(|error| error.to_string())?,
                    "username" => {
                        let value = value.trim().to_owned();
                        if value.contains(':') {
                            return Err("WebDAV Basic 用户名不能含冒号".into());
                        }
                        value
                    }
                    "password" => value,
                    _ => return Err("WebDAV 设置字段无效".into()),
                };
                let mut settings = self
                    .user
                    .setting("webdav")
                    .map_err(|error| error.to_string())?
                    .unwrap_or_else(|| serde_json::json!({}));
                settings
                    .as_object_mut()
                    .ok_or("WebDAV 设置无效")?
                    .insert(field, Value::String(value));
                self.user
                    .set_setting("webdav", settings)
                    .map_err(|error| error.to_string())?;
                return Ok(Event::Notice {
                    generation,
                    message: "WebDAV 设置已保存".into(),
                });
            }
            Command::Favorite {
                source,
                id,
                title,
                poster,
            } => {
                let updated_at_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
                    .unwrap_or(0);
                let added = self
                    .user
                    .toggle_favorite(tvbox_config::user_state::LibraryRecord {
                        source: source.clone(),
                        id: id.clone(),
                        title,
                        poster,
                        position_ms: 0,
                        play_index: 0,
                        duration_ms: 0,
                        updated_at_ms,
                        play_flag: String::new(),
                        play_note: String::new(),
                        player_cfg: String::new(),
                        reverse_sort: false,
                    })
                    .map_err(|error| error.to_string())?;
                return Ok(Event::Favorite {
                    generation,
                    source,
                    id,
                    added,
                });
            }
            Command::RemoveLibrary {
                favorites,
                source,
                id,
            } => {
                let removed = if favorites {
                    self.user
                        .remove_favorite(&source, &id)
                        .map_err(|error| error.to_string())?
                } else {
                    self.user
                        .remove_history(&source, &id)
                        .map_err(|error| error.to_string())?
                };
                if !removed {
                    return Err("记录已不存在".into());
                }
                return Ok(Event::Notice {
                    generation,
                    message: if favorites {
                        "已删除收藏".into()
                    } else {
                        "已删除观看记录".into()
                    },
                });
            }
            Command::ClearLibrary { favorites } => {
                if favorites {
                    self.user
                        .clear_favorites()
                        .map_err(|error| error.to_string())?;
                } else {
                    self.user
                        .clear_history()
                        .map_err(|error| error.to_string())?;
                }
                return Ok(Event::Notice {
                    generation,
                    message: if favorites {
                        "已清空收藏".into()
                    } else {
                        "已清空观看历史".into()
                    },
                });
            }
            Command::DavMedia { url, title } => {
                let (client, authorization) = self.dav(token)?;
                let target = client.resolve(&url).map_err(|error| error.to_string())?;
                let mut headers = serde_json::Map::new();
                if let Some(authorization) = authorization {
                    headers.insert("Authorization".into(), Value::String(authorization));
                }
                return Ok(Event::Player {
                    generation,
                    source: "__webdav".into(),
                    result: serde_json::json!({"url":target.as_str(),"title":title,"headers":headers,"parse":0}),
                });
            }
            Command::WebDav { directory, mode } => {
                return self.load_dav(generation, directory, mode, token);
            }
            Command::DavSelect { listing, index } => {
                return self.select_dav(generation, listing, index, token);
            }
            Command::RemotePush { .. } | Command::RemoteDiscover => {
                return Err("远程命令不能在页面调度器中执行".into());
            }
        }
        Ok(Event::Items {
            generation,
            page: page.clone(),
            source,
            title,
            items,
            message,
            wallpaper: self.wallpaper_url()?,
            live_options: if page == Page::Live {
                Some(LiveOptions {
                    cross_group: self
                        .user
                        .setting("live_cross_group")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
                    channel_reverse: self
                        .user
                        .setting("live_channel_reverse")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
                    group_index: self
                        .user
                        .setting("live_group_index")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_u64())
                        .and_then(|value| usize::try_from(value).ok())
                        .unwrap_or(0),
                    show_time: self
                        .user
                        .setting("live_show_time")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_bool())
                        .unwrap_or(true),
                    show_net_speed: self
                        .user
                        .setting("live_show_net_speed")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
                    connect_timeout: self
                        .user
                        .setting("live_connect_timeout")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_u64())
                        .filter(|value| (1..=120).contains(value))
                        .unwrap_or(10),
                    player_type: self
                        .user
                        .setting("live_play_type")
                        .map_err(|error| error.to_string())?
                        .and_then(|value| value.as_u64())
                        .filter(|value| matches!(value, 0 | 10 | 11 | 12 | 13))
                        .unwrap_or(0),
                })
            } else {
                None
            },
        })
    }
}

#[path = "runtime_webdav.rs"]
mod webdav_browser;

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;

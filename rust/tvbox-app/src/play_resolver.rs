//! Obtain parser results entirely through Rust HTTP/JSON. This supports explicit
//! JSON parse endpoints; WebView sniffer and arbitrary Java parser plug-ins are
//! separate compatibility inputs, never approximated by guessing media URLs.

use regex::Regex;
use serde_json::Value;
use std::fmt;

pub const MAX_SPECIAL_PLAYBACK_URL_BYTES: usize = 8 * 1024 * 1024;

/// Schemes accepted by the native playback dispatcher.  Download protocols
/// that require a network downloader remain classified explicitly so callers
/// can route them to the bounded Rust resolver instead of treating them as
/// ordinary HTTP URLs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackScheme {
    Http,
    Https,
    File,
    Ftp,
    Data,
    Rtsp,
    Rtsps,
    Rtmp,
    Rtmps,
    Srt,
    Udp,
    Tcp,
    Rtp,
    Magnet,
    Thunder,
    Torrent,
    Ed2k,
    Unsupported,
}

impl fmt::Display for PlaybackScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::File => "file",
            Self::Ftp => "ftp",
            Self::Data => "data",
            Self::Rtsp => "rtsp",
            Self::Rtsps => "rtsps",
            Self::Rtmp => "rtmp",
            Self::Rtmps => "rtmps",
            Self::Srt => "srt",
            Self::Udp => "udp",
            Self::Tcp => "tcp",
            Self::Rtp => "rtp",
            Self::Magnet => "magnet",
            Self::Thunder => "thunder",
            Self::Torrent => "torrent",
            Self::Ed2k => "ed2k",
            Self::Unsupported => "unsupported",
        })
    }
}

pub fn classify_playback_url(value: &str) -> PlaybackScheme {
    if value.is_empty() || value.len() > MAX_SPECIAL_PLAYBACK_URL_BYTES {
        return PlaybackScheme::Unsupported;
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return PlaybackScheme::Data;
    }
    if lower.ends_with(".torrent") || lower.contains(".torrent?") {
        return PlaybackScheme::Torrent;
    }
    let scheme = lower
        .split_once("://")
        .or_else(|| lower.split_once(':'))
        .map(|(scheme, _)| scheme)
        .unwrap_or("");
    match scheme {
        "http" => PlaybackScheme::Http,
        "https" => PlaybackScheme::Https,
        "file" => PlaybackScheme::File,
        "ftp" => PlaybackScheme::Ftp,
        "rtsp" => PlaybackScheme::Rtsp,
        "rtsps" => PlaybackScheme::Rtsps,
        "rtmp" => PlaybackScheme::Rtmp,
        "rtmps" => PlaybackScheme::Rtmps,
        "srt" => PlaybackScheme::Srt,
        "udp" => PlaybackScheme::Udp,
        "tcp" => PlaybackScheme::Tcp,
        "rtp" => PlaybackScheme::Rtp,
        "magnet" => PlaybackScheme::Magnet,
        "thunder" | "thunderx" => PlaybackScheme::Thunder,
        "ed2k" => PlaybackScheme::Ed2k,
        _ => PlaybackScheme::Unsupported,
    }
}

pub fn validate_special_playback_url(value: &str) -> Result<PlaybackScheme, &'static str> {
    let scheme = classify_playback_url(value);
    match scheme {
        PlaybackScheme::Http
        | PlaybackScheme::Https
        | PlaybackScheme::Rtsp
        | PlaybackScheme::Rtsps
        | PlaybackScheme::Rtmp
        | PlaybackScheme::Rtmps
        | PlaybackScheme::Srt
        | PlaybackScheme::Udp
        | PlaybackScheme::Tcp
        | PlaybackScheme::Rtp => Ok(scheme),
        PlaybackScheme::File => {
            let parsed = url::Url::parse(value).map_err(|_| "invalid file URL")?;
            if parsed.host_str().is_some_and(|host| !host.is_empty()) || parsed.path().is_empty() {
                return Err("file URL must be a local path");
            }
            Ok(scheme)
        }
        PlaybackScheme::Ftp => {
            let parsed = url::Url::parse(value).map_err(|_| "invalid ftp URL")?;
            let authority = value
                .strip_prefix("ftp://")
                .or_else(|| value.strip_prefix("FTP://"))
                .and_then(|rest| rest.split('/').next())
                .unwrap_or("");
            if authority.is_empty()
                || parsed.host_str().map_or(true, str::is_empty)
                || parsed.fragment().is_some()
            {
                return Err("ftp URL must contain a host and no fragment");
            }
            Ok(scheme)
        }
        PlaybackScheme::Data => {
            let (_, payload) = value.split_once(',').ok_or("data URL has no payload")?;
            if payload.is_empty() || payload.len() > MAX_SPECIAL_PLAYBACK_URL_BYTES {
                return Err("data URL payload is empty or oversized");
            }
            if value[..value.find(',').unwrap_or(0)]
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
            {
                return Err("data URL metadata contains whitespace");
            }
            Ok(scheme)
        }
        PlaybackScheme::Magnet | PlaybackScheme::Thunder | PlaybackScheme::Torrent => {
            Err("download scheme requires a reachable Rust downloader source")
        }
        PlaybackScheme::Ed2k => Err("ed2k download requires a reachable eDonkey source"),
        PlaybackScheme::Unsupported => Err("unsupported playback scheme"),
    }
}
use std::collections::HashSet;
use tvbox_network::{CancellationToken, NetworkClient, RedirectPolicy, Request, ReqwestTransport};

fn parser_header(parser: &Value) -> Value {
    let Some(ext) = parser.get("ext") else {
        return Value::Null;
    };
    let ext = if let Some(text) = ext.as_str() {
        serde_json::from_str::<Value>(text).unwrap_or(Value::Null)
    } else {
        ext.clone()
    };
    ext.get("header").cloned().unwrap_or(Value::Null)
}

/// Normalize a bounded HLS playlist before it reaches the native decoder.
/// Relative media and key URLs are resolved against the effective playlist
/// URL. Ad cue blocks are removed only when they carry an explicit cue or ad
/// marker, so ordinary discontinuities remain valid HLS.
pub fn purify_m3u8(base_url: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    const MAX_PLAYLIST_BYTES: usize = 8 * 1024 * 1024;
    if body.len() > MAX_PLAYLIST_BYTES {
        return Err("M3U8 清单超过大小限制".into());
    }
    let text = std::str::from_utf8(body).map_err(|_| "M3U8 清单不是 UTF-8")?;
    if !text.trim_start_matches('\u{feff}').starts_with("#EXTM3U") {
        return Err("M3U8 清单缺少 EXTM3U 标记".into());
    }
    let base = url::Url::parse(base_url).map_err(|_| "M3U8 基准 URL 无效")?;
    let mut output = String::with_capacity(body.len().min(MAX_PLAYLIST_BYTES));
    let mut skip_ad = false;
    for line in text.lines().take(131_072) {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("#EXT-X-CUE-OUT")
            || upper.starts_with("#EXT-X-AD")
            || (upper.starts_with("#EXT-X-DATERANGE") && upper.contains("CLASS=\"AD"))
        {
            skip_ad = true;
            continue;
        }
        if upper.starts_with("#EXT-X-CUE-IN") {
            skip_ad = false;
            continue;
        }
        if skip_ad {
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        let mut normalized = line.to_owned();
        if trimmed.starts_with('#') {
            for (attribute, quote) in [("URI=\"", '"'), ("URI='", '\'')] {
                if let Some(start) = normalized.find(attribute) {
                    let value_start = start + attribute.len();
                    if let Some(end_rel) = normalized[value_start..].find(quote) {
                        let end = value_start + end_rel;
                        if let Ok(url) = base.join(&normalized[value_start..end]) {
                            normalized.replace_range(value_start..end, url.as_str());
                        }
                    }
                }
            }
        } else if let Ok(url) = base.join(trimmed) {
            normalized = url.to_string();
        }
        output.push_str(&normalized);
        output.push('\n');
        if output.len() > MAX_PLAYLIST_BYTES {
            return Err("净化后的 M3U8 清单超过大小限制".into());
        }
    }
    if output.is_empty() {
        return Err("M3U8 清单为空".into());
    }
    Ok(output.into_bytes())
}

pub fn resolve(
    result: Value,
    parsers: Option<&Value>,
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<Value, String> {
    resolve_with_rules(result, parsers, None, http, token)
}

/// Resolve a parser result while applying the subscription's host sniff rules.
/// The four argument `resolve` entry point remains available for callers that
/// do not have the full subscription document.
pub fn resolve_with_rules(
    mut result: Value,
    parsers: Option<&Value>,
    rules: Option<&Value>,
    http: &ReqwestTransport,
    token: CancellationToken,
) -> Result<Value, String> {
    let url = result
        .get("url")
        .and_then(Value::as_str)
        .ok_or("播放结果缺少 URL")?
        .to_string();
    let parse = result
        .get("parse")
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(0);
    if parse == 0 {
        return Ok(result);
    }
    let flag = result.get("flag").and_then(Value::as_str).unwrap_or("");
    let mut endpoints = Vec::new();
    if let Some(endpoint) = result
        .get("playUrl")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        if let Some(name) = endpoint.strip_prefix("parse:") {
            if let Some(parser) = parsers.and_then(Value::as_array).and_then(|entries| {
                entries
                    .iter()
                    .find(|parser| parser.get("name").and_then(Value::as_str) == Some(name))
            }) {
                if let Some(url) = parser.get("url").and_then(Value::as_str) {
                    endpoints.push((url.to_owned(), parser_header(parser)));
                }
            }
        } else {
            let endpoint = endpoint.strip_prefix("json:").unwrap_or(endpoint);
            endpoints.push((endpoint.to_string(), Value::Null));
        }
    }
    if let Some(parsers) = parsers.and_then(Value::as_array) {
        for parser in parsers.iter().take(128) {
            let kind = parser.get("type").and_then(Value::as_i64).unwrap_or(0);
            if !matches!(kind, 0 | 1 | 2 | 4) {
                continue;
            }
            if let Some(flags) = parser
                .get("ext")
                .and_then(|ext| ext.get("flag"))
                .and_then(Value::as_array)
            {
                if !flags.iter().any(|value| value.as_str() == Some(flag)) {
                    continue;
                }
            }
            if let Some(endpoint) = parser.get("url").and_then(Value::as_str) {
                endpoints.push((endpoint.to_string(), parser_header(parser)));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut errors = Vec::new();
    for (endpoint, headers) in endpoints {
        if !seen.insert(endpoint.clone()) {
            continue;
        }
        token.check().map_err(|error| error.to_string())?;
        let encoded = url::form_urlencoded::byte_serialize(url.as_bytes()).collect::<String>();
        let target = if endpoint.contains("{url}") {
            endpoint.replace("{url}", &encoded)
        } else if endpoint.contains('?')
            && !endpoint.ends_with('?')
            && !endpoint.ends_with('&')
            && !endpoint.ends_with('=')
        {
            format!("{endpoint}&url={encoded}")
        } else {
            format!("{endpoint}{encoded}")
        };
        if target.len() > tvbox_network::MAX_URL_LENGTH {
            errors.push("解析 URL 超出长度上限".to_string());
            continue;
        }
        let operation = (|| -> Result<Value, String> {
            let mut request = Request::builder(&target)
                .map_err(|error| error.to_string())?
                .max_response_body_bytes(1024 * 1024)
                .redirect_policy(RedirectPolicy {
                    max_redirects: 8,
                    allow_cross_origin: true,
                    preserve_method: false,
                })
                .cancellation_token(token.clone());
            if let Some(headers) = headers.as_object() {
                for (key, value) in headers {
                    if let Some(value) = value.as_str() {
                        request = request
                            .header(key, value)
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
            let response = NetworkClient::new(http.clone())
                .execute(request.build().map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
            if !(200..=299).contains(&response.status()) {
                return Err(format!("解析返回 HTTP {}", response.status()));
            }
            let decoded = decode_parser_response_with_rules(response.body(), &target, rules, &url)?;
            let decoded = decoded
                .get("data")
                .filter(|value| value.is_object())
                .unwrap_or(&decoded);
            let parsed = decoded
                .get("url")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or("解析结果缺少 URL")?;
            tvbox_network::ValidatedUrl::new(parsed).map_err(|error| error.to_string())?;
            let mut output = result.as_object().cloned().ok_or("播放信息无效")?;
            for (key, value) in decoded.as_object().ok_or("解析结果无效")? {
                output.insert(key.clone(), value.clone());
            }
            output.insert("parse".into(), Value::from(0));
            output.insert("url".into(), Value::String(parsed.into()));
            Ok(Value::Object(output))
        })();
        match operation {
            Ok(output) => {
                result = output;
                return Ok(result);
            }
            Err(error) => errors.push(error),
        }
    }
    Err(if errors.is_empty() {
        "该播放结果需要尚未配置的 Rust JSON 解析器".into()
    } else {
        format!(
            "所有解析器失败: {}",
            errors.into_iter().take(3).collect::<Vec<_>>().join("; ")
        )
    })
}

/// Accept the JSON shapes emitted by common TVBox parsers and a bounded HTML
/// fallback for parser endpoints that return a player page. The fallback only
/// returns explicit media attributes or absolute URLs with a media extension,
/// which avoids treating arbitrary page links as playable streams.
#[cfg(test)]
fn decode_parser_response(body: &[u8], base_url: &str) -> Result<Value, String> {
    decode_parser_response_with_rules(body, base_url, None, base_url)
}

fn decode_parser_response_with_rules(
    body: &[u8],
    base_url: &str,
    rules: Option<&Value>,
    page_url: &str,
) -> Result<Value, String> {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        if let Some(url) = value.as_str().filter(|url| !url.is_empty()) {
            return Ok(serde_json::json!({ "url": url }));
        }
        if value.get("url").is_some()
            || value.get("data").and_then(|data| data.get("url")).is_some()
        {
            return Ok(value);
        }
        return Err("解析 JSON 缺少 URL".into());
    }
    let html = std::str::from_utf8(body).map_err(|_| "解析返回既不是 JSON 也不是 UTF-8 HTML")?;
    let document = scraper::Html::parse_document(html);
    for (selector, attr) in [
        ("video[src]", "src"),
        ("source[src]", "src"),
        ("audio[src]", "src"),
        ("meta[property='og:video'][content]", "content"),
        ("meta[name='twitter:player:stream'][content]", "content"),
        ("iframe[src]", "src"),
    ] {
        let selector = scraper::Selector::parse(selector).map_err(|_| "解析选择器无效")?;
        for element in document.select(&selector) {
            if let Some(value) = element.value().attr(attr) {
                if let Some(url) = resolve_media_url_with_rules(value, base_url, rules, page_url) {
                    return Ok(serde_json::json!({ "url": url }));
                }
            }
        }
    }
    // A few lightweight parser pages assign the stream to a JavaScript string
    // without a media element. Scan only absolute URLs and cap the work.
    let mut offset = 0usize;
    while offset < html.len() && offset < 256 * 1024 {
        let rest = &html[offset..];
        let Some((start, _prefix_len)) = ["https://", "http://"]
            .iter()
            .filter_map(|prefix| rest.find(prefix).map(|index| (index, prefix.len())))
            .min_by_key(|(index, _)| *index)
        else {
            break;
        };
        let begin = offset + start;
        let tail = &html[begin..];
        let end = tail
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '\"' | '\'' | '<' | '>')
            })
            .unwrap_or(tail.len());
        let candidate = tail[..end].trim_end_matches([';', ',', ')']);
        if let Some(url) = resolve_media_url_with_rules(candidate, base_url, rules, page_url) {
            return Ok(serde_json::json!({ "url": url }));
        }
        offset = begin.saturating_add(end.max(1));
    }
    Err("解析 HTML 未找到媒体 URL".into())
}

fn resolve_media_url_with_rules(
    value: &str,
    base_url: &str,
    rules: Option<&Value>,
    page_url: &str,
) -> Option<String> {
    let url = match url::Url::parse(value) {
        Ok(url) => url,
        Err(_) => url::Url::parse(base_url).ok()?.join(value).ok()?,
    };
    if !matches!(url.scheme(), "http" | "https") || url.username() != "" || url.password().is_some()
    {
        return None;
    }
    let value = url.as_str();
    let lower = value.to_ascii_lowercase();
    let media = [
        ".m3u8", ".mp4", ".mkv", ".webm", ".mov", ".flv", ".ts", ".mpd", ".m4s",
    ]
    .iter()
    .any(|suffix| lower.contains(suffix))
        || value.contains("stream")
        || value.contains("playurl");
    if media || host_rule_matches(value, base_url, page_url, rules) {
        Some(value.to_owned())
    } else {
        None
    }
}

fn host_rule_matches(
    candidate: &str,
    base_url: &str,
    page_url: &str,
    rules: Option<&Value>,
) -> bool {
    let Some(rules) = rules.and_then(Value::as_array) else {
        return false;
    };
    let candidate_host = url::Url::parse(candidate)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    let page_host = url::Url::parse(page_url)
        .or_else(|_| url::Url::parse(base_url))
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    for rule in rules.iter().take(128) {
        let hosts = rule.get("hosts").and_then(Value::as_array).map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_ascii_lowercase)
                .collect::<Vec<_>>()
        });
        let host = rule
            .get("host")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let matches_host = hosts.as_ref().is_some_and(|values| {
            values.iter().any(|value| {
                value == "*"
                    || page_host.as_deref() == Some(value.as_str())
                    || candidate_host.as_deref() == Some(value.as_str())
            })
        }) || host.as_deref().is_some_and(|value| {
            value == "*"
                || page_host.as_deref() == Some(value)
                || candidate_host.as_deref() == Some(value)
        });
        if !matches_host {
            continue;
        }
        if matches_all_patterns(rule.get("filter"), candidate)
            || matches_any_pattern(rule.get("regex"), candidate)
        {
            continue;
        }
        if let Some(groups) = rule.get("rule").and_then(Value::as_array) {
            if groups.is_empty() {
                continue;
            }
            if groups.iter().any(|group| {
                group.as_array().is_some_and(|patterns| {
                    !patterns.is_empty()
                        && patterns.iter().all(|pattern| {
                            pattern
                                .as_str()
                                .is_some_and(|pattern| pattern_matches(pattern, candidate))
                        })
                })
            }) || groups.iter().filter_map(Value::as_str).count() == groups.len()
                && groups
                    .iter()
                    .filter_map(Value::as_str)
                    .all(|pattern| pattern_matches(pattern, candidate))
            {
                return true;
            }
        }
    }
    false
}

fn matches_any_pattern(value: Option<&Value>, candidate: &str) -> bool {
    value.and_then(Value::as_array).is_some_and(|patterns| {
        patterns
            .iter()
            .filter_map(Value::as_str)
            .any(|pattern| pattern_matches(pattern, candidate))
    })
}

fn matches_all_patterns(value: Option<&Value>, candidate: &str) -> bool {
    let Some(patterns) = value.and_then(Value::as_array) else {
        return false;
    };
    !patterns.is_empty()
        && patterns.iter().filter_map(Value::as_str).count() == patterns.len()
        && patterns
            .iter()
            .filter_map(Value::as_str)
            .all(|pattern| pattern_matches(pattern, candidate))
}

fn pattern_matches(pattern: &str, candidate: &str) -> bool {
    Regex::new(pattern)
        .map(|regex| regex.is_match(candidate))
        .unwrap_or_else(|_| candidate.contains(pattern))
}

#[cfg(test)]
mod tests {
    use super::{
        classify_playback_url, decode_parser_response, purify_m3u8, validate_special_playback_url,
        PlaybackScheme,
    };

    #[test]
    fn special_playback_schemes_are_classified_without_faking_download_support() {
        assert_eq!(
            classify_playback_url("ftp://media.example/movie.mkv"),
            PlaybackScheme::Ftp
        );
        assert_eq!(
            classify_playback_url("data:video/mp4;base64,AAAA"),
            PlaybackScheme::Data
        );
        assert_eq!(
            classify_playback_url("magnet:?xt=urn:btih:abc"),
            PlaybackScheme::Magnet
        );
        assert_eq!(
            classify_playback_url("https://media.example/movie.mp4"),
            PlaybackScheme::Https
        );
        assert_eq!(
            classify_playback_url("file:///tmp/movie.mkv"),
            PlaybackScheme::File
        );
        assert!(validate_special_playback_url("ftp://media.example/movie.mkv").is_ok());
        assert!(validate_special_playback_url("file:///tmp/movie.mkv").is_ok());
        assert!(validate_special_playback_url("file://remote/movie.mkv").is_err());
        assert_eq!(
            validate_special_playback_url("magnet:?xt=urn:btih:abc"),
            Err("download scheme requires a reachable Rust downloader source")
        );
    }

    #[test]
    fn special_playback_validation_rejects_unsafe_data_and_ftp_urls() {
        assert!(validate_special_playback_url("data:video/mp4,hello world").is_ok());
        assert!(validate_special_playback_url("data:video/mp4;base64,").is_err());
        assert!(validate_special_playback_url("ftp:///missing-host").is_err());
        assert!(validate_special_playback_url("ftp://media.example/movie#fragment").is_err());
    }

    #[test]
    fn parser_response_accepts_json_string_and_html_video() {
        assert_eq!(
            decode_parser_response(
                br#""https://media.example/a.m3u8""#,
                "https://parser.example/"
            )
            .unwrap()["url"],
            "https://media.example/a.m3u8"
        );
        assert_eq!(
            decode_parser_response(
                br#"<html><video src="https://media.example/movie.mp4"></video></html>"#,
                "https://parser.example/"
            )
            .unwrap()["url"],
            "https://media.example/movie.mp4"
        );
    }

    #[test]
    fn parser_response_resolves_safe_relative_media_urls() {
        assert_eq!(
            decode_parser_response(
                br#"<html><source src="./media/movie.m3u8"></html>"#,
                "https://parser.example/player/page",
            )
            .unwrap()["url"],
            "https://parser.example/player/media/movie.m3u8"
        );
        assert!(decode_parser_response(
            br#"<html><video src="javascript:alert(1)"></video></html>"#,
            "https://parser.example/player",
        )
        .is_err());
    }

    #[test]
    fn m3u8_purifier_resolves_segments_and_removes_explicit_ad_cues() {
        let body = br#"#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-CUE-OUT:10
#EXTINF:5,
ad.ts
#EXT-X-CUE-IN
#EXTINF:5,
episode/001.ts
#EXT-X-KEY:METHOD=AES-128,URI="keys/key.bin"
"#;
        let output =
            String::from_utf8(purify_m3u8("https://media.example/live/index.m3u8", body).unwrap())
                .unwrap();
        assert!(!output.contains("ad.ts"));
        assert!(output.contains("https://media.example/live/episode/001.ts"));
        assert!(output.contains("https://media.example/live/keys/key.bin"));
    }
}

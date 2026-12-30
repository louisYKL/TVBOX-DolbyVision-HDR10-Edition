//! Obtain parser results entirely through Rust HTTP/JSON. This supports explicit
//! JSON parse endpoints; WebView sniffer and arbitrary Java parser plug-ins are
//! separate compatibility inputs, never approximated by guessing media URLs.

use serde_json::Value;
use std::collections::HashSet;
use tvbox_network::{CancellationToken, NetworkClient, RedirectPolicy, Request, ReqwestTransport};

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
    mut result: Value,
    parsers: Option<&Value>,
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
        endpoints.push((endpoint.to_string(), Value::Null));
    }
    if let Some(parsers) = parsers.and_then(Value::as_array) {
        for parser in parsers.iter().take(128) {
            let kind = parser.get("type").and_then(Value::as_i64).unwrap_or(0);
            if kind != 1 {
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
                endpoints.push((
                    endpoint.to_string(),
                    parser
                        .get("ext")
                        .and_then(|ext| ext.get("header"))
                        .cloned()
                        .unwrap_or(Value::Null),
                ));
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
            let decoded = decode_parser_response(response.body())?;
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
fn decode_parser_response(body: &[u8]) -> Result<Value, String> {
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
            if let Some(url) = element.value().attr(attr).filter(|url| is_media_url(url)) {
                return Ok(serde_json::json!({ "url": url }));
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
        if is_media_url(candidate) {
            return Ok(serde_json::json!({ "url": candidate }));
        }
        offset = begin.saturating_add(end.max(1));
    }
    Err("解析 HTML 未找到媒体 URL".into())
}

fn is_media_url(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    [
        ".m3u8", ".mp4", ".mkv", ".webm", ".mov", ".flv", ".ts", ".mpd", ".m4s",
    ]
    .iter()
    .any(|suffix| lower.contains(suffix))
        || value.contains("stream")
        || value.contains("playurl")
}

#[cfg(test)]
mod tests {
    use super::{decode_parser_response, purify_m3u8};

    #[test]
    fn parser_response_accepts_json_string_and_html_video() {
        assert_eq!(
            decode_parser_response(br#""https://media.example/a.m3u8""#).unwrap()["url"],
            "https://media.example/a.m3u8"
        );
        assert_eq!(
            decode_parser_response(
                br#"<html><video src="https://media.example/movie.mp4"></video></html>"#
            )
            .unwrap()["url"],
            "https://media.example/movie.mp4"
        );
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

//! Bounded native live-source parsing (M3U/TXT and subscription JSON groups).
//! Channel URLs and metadata are retained; unsupported playlist/proxy execution
//! is a runtime error, never silently substituted with a fake playable channel.
use serde_json::Value;
use std::fmt;
use url::Url;

pub const MAX_LIVE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CHANNELS: usize = 4096;
pub const MAX_CHANNEL_URLS: usize = 16;
#[derive(Clone, Debug)]
pub struct Channel {
    pub name: String,
    pub group: String,
    pub urls: Vec<String>,
    pub logo: Option<String>,
    pub epg_id: Option<String>,
}
#[derive(Debug)]
pub enum LiveError {
    TooLarge,
    InvalidUtf8,
    InvalidChannel,
    HlsPlaylist,
    InvalidUrl,
}
impl fmt::Display for LiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "live source error: {self:?}")
    }
}
impl std::error::Error for LiveError {}
fn absolute(base: Option<&Url>, value: &str) -> Result<String, LiveError> {
    if value.is_empty() || value.len() > 8192 {
        return Err(LiveError::InvalidUrl);
    }
    if value.contains("://") {
        return Ok(value.to_string());
    }
    base.ok_or(LiveError::InvalidUrl)?
        .join(value)
        .map(|url| url.to_string())
        .map_err(|_| LiveError::InvalidUrl)
}
fn push(channels: &mut Vec<Channel>, channel: Channel) -> Result<(), LiveError> {
    if channels.len() >= MAX_CHANNELS {
        return Err(LiveError::TooLarge);
    }
    if channel.name.is_empty()
        || channel.name.len() > 4096
        || channel.group.len() > 4096
        || channel.urls.is_empty()
        || channel.urls.len() > MAX_CHANNEL_URLS
    {
        return Err(LiveError::InvalidChannel);
    }
    channels.push(channel);
    Ok(())
}
pub fn parse(bytes: &[u8], base: Option<&Url>) -> Result<Vec<Channel>, LiveError> {
    if bytes.len() > MAX_LIVE_BYTES {
        return Err(LiveError::TooLarge);
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| LiveError::InvalidUtf8)?;
    if text
        .lines()
        .any(|line| line.trim_start().starts_with("#EXT-X-"))
    {
        return Err(LiveError::HlsPlaylist);
    }
    if text.trim_start().starts_with("#EXTM3U") {
        m3u(text, base)
    } else {
        txt(text, base)
    }
}
fn attrs(line: &str) -> Vec<(String, String)> {
    let bytes = line.as_bytes();
    let mut at = 0;
    let mut values = Vec::new();
    while at < bytes.len() {
        while at < bytes.len() && !bytes[at].is_ascii_alphabetic() {
            at += 1;
        }
        let start = at;
        while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'-') {
            at += 1;
        }
        let key = &line[start..at];
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if at == bytes.len() || bytes[at] != b'=' {
            continue;
        }
        at += 1;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let quoted = bytes
            .get(at)
            .copied()
            .filter(|byte| matches!(byte, b'\'' | b'"'));
        if quoted.is_some() {
            at += 1;
        }
        let start = at;
        while at < bytes.len()
            && quoted
                .map(|quote| bytes[at] != quote)
                .unwrap_or(!bytes[at].is_ascii_whitespace())
        {
            at += 1;
        }
        values.push((key.to_ascii_lowercase(), line[start..at].to_string()));
        if quoted.is_some() && at < bytes.len() {
            at += 1;
        }
    }
    values
}
fn m3u(text: &str, base: Option<&Url>) -> Result<Vec<Channel>, LiveError> {
    let mut channels = Vec::new();
    let mut pending = None::<Channel>;
    let mut group = String::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            if pending.is_some() {
                return Err(LiveError::InvalidChannel);
            }
            let mut quote = None;
            let mut comma = None;
            for (index, character) in info.char_indices() {
                match character {
                    '\'' | '"' if quote == Some(character) => quote = None,
                    '\'' | '"' if quote.is_none() => quote = Some(character),
                    ',' if quote.is_none() => {
                        comma = Some(index);
                        break;
                    }
                    _ => {}
                }
            }
            let split = comma.ok_or(LiveError::InvalidChannel)?;
            let mut channel = Channel {
                name: info[split + 1..].trim().to_string(),
                group: group.clone(),
                urls: Vec::new(),
                logo: None,
                epg_id: None,
            };
            for (key, value) in attrs(&info[..split]) {
                match key.as_str() {
                    "group-title" => channel.group = value,
                    "tvg-logo" => channel.logo = Some(absolute(base, &value)?),
                    "tvg-id" => channel.epg_id = Some(value),
                    "tvg-name" if channel.name.is_empty() => channel.name = value,
                    _ => {}
                }
            }
            pending = Some(channel);
        } else if let Some(value) = line.strip_prefix("#EXTGRP:") {
            group = value.trim().to_string();
            if let Some(channel) = &mut pending {
                channel.group = group.clone();
            }
        } else if !line.starts_with('#') {
            let mut channel = pending.take().ok_or(LiveError::InvalidChannel)?;
            channel.urls.push(absolute(base, line)?);
            push(&mut channels, channel)?;
        }
    }
    if pending.is_some() {
        return Err(LiveError::InvalidChannel);
    }
    Ok(channels)
}
fn txt(text: &str, base: Option<&Url>) -> Result<Vec<Channel>, LiveError> {
    let mut channels = Vec::new();
    let mut group = String::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (name, urls) = line.split_once(',').ok_or(LiveError::InvalidChannel)?;
        if urls.trim() == "#genre#" {
            group = name.trim().to_string();
            continue;
        }
        let mut alternatives = Vec::new();
        let mut remainder = urls.trim();
        // Split only a '#' that begins another absolute URL; keep ordinary URI
        // fragments intact instead of corrupting signed/proxy channel addresses.
        while let Some(index) = remainder.char_indices().find_map(|(index, ch)| {
            if ch == '#'
                && remainder[index + 1..]
                    .split('#')
                    .next()
                    .is_some_and(|part| part.contains("://"))
            {
                Some(index)
            } else {
                None
            }
        }) {
            alternatives.push(absolute(base, remainder[..index].trim())?);
            remainder = &remainder[index + 1..];
            if alternatives.len() >= MAX_CHANNEL_URLS {
                return Err(LiveError::TooLarge);
            }
        }
        alternatives.push(absolute(base, remainder)?);
        push(
            &mut channels,
            Channel {
                name: name.trim().to_string(),
                group: group.clone(),
                urls: alternatives,
                logo: None,
                epg_id: None,
            },
        )?;
    }
    Ok(channels)
}
pub fn inline_json(value: &Value, base: Option<&Url>) -> Result<Vec<Channel>, LiveError> {
    let groups = value.as_array().ok_or(LiveError::InvalidChannel)?;
    let mut channels = Vec::new();
    for group in groups {
        let group_name = group
            .get("group")
            .or_else(|| group.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(items) = group.get("channels").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .ok_or(LiveError::InvalidChannel)?;
            let mut urls = Vec::new();
            if let Some(values) = item.get("urls").and_then(Value::as_array) {
                for value in values {
                    if urls.len() == MAX_CHANNEL_URLS {
                        return Err(LiveError::TooLarge);
                    }
                    urls.push(absolute(
                        base,
                        value.as_str().ok_or(LiveError::InvalidUrl)?,
                    )?);
                }
            } else if let Some(value) = item.get("url").and_then(Value::as_str) {
                urls.push(absolute(base, value)?);
            }
            let logo = item
                .get("logo")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(|value| absolute(base, value))
                .transpose()?;
            push(
                &mut channels,
                Channel {
                    name: name.into(),
                    group: group_name.into(),
                    urls,
                    logo,
                    epg_id: item
                        .get("tvg-id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
            )?;
        }
    }
    Ok(channels)
}

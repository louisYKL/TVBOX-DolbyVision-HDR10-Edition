//! Bounded native live-source parsing (M3U/TXT and subscription JSON groups).
//! Channel URLs and metadata are retained; unsupported playlist/proxy execution
//! is a runtime error, never silently substituted with a fake playable channel.
use serde_json::Value;
use std::fmt;
use url::Url;

pub const MAX_LIVE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CHANNELS: usize = 4096;
pub const MAX_CHANNEL_URLS: usize = 16;
pub const MAX_EPG_BYTES: usize = 4 * 1024 * 1024;
/// Default DIYP-compatible EPG endpoint used by the legacy TVBox client.
/// The endpoint accepts a channel name and date in the URL template.
pub const DEFAULT_EPG_ADDRESS: &str = "http://epg.51zmt.top:8000/api/diyp/?ch={name}&date={date}";

/// Expand the placeholders accepted by the legacy EPG setting. Channel names
/// are percent encoded so Chinese names and punctuation remain valid query
/// values. Unknown placeholders are preserved for provider-specific URLs.
pub fn expand_epg_url(template: &str, channel_name: &str, date: &str) -> String {
    let encoded_name: String =
        url::form_urlencoded::byte_serialize(channel_name.as_bytes()).collect();
    template
        .replace("{name}", &encoded_name)
        .replace("{date}", date)
}

/// Match the legacy EPG query cleanup. Providers commonly append quality or
/// stream labels to the visible channel name, while DIYP keys use the first
/// plain token.
pub fn normalize_epg_name(value: &str) -> String {
    let mut name = value.split_whitespace().next().unwrap_or(value).trim();
    for suffix in ["超高清", "高清", "标清", "HD", "SD"] {
        if let Some(stripped) = name.strip_suffix(suffix) {
            name = stripped.trim();
        }
    }
    name.to_owned()
}

/// Return the current China Standard Time date in the format expected by DIYP
/// EPG services. The legacy client formats EPG requests in GMT+8 regardless of
/// the device's local timezone.
pub fn current_epg_date() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    // The legacy EPG endpoint formats dates in China Standard Time.
    let days = seconds.saturating_add(8 * 3_600) / 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

// Howard Hinnant's public-domain civil calendar conversion, using a day count
// relative to 1970-01-01. It avoids pulling a date/time crate into the APK.
fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}
pub const MAX_EPG_PROGRAMS: usize = 16_384;
pub const MAX_TIMESHIFT_SECONDS: u64 = 7 * 24 * 60 * 60;
#[derive(Clone, Debug)]
pub struct Channel {
    pub name: String,
    pub group: String,
    pub urls: Vec<String>,
    /// Optional `$线路名` labels aligned with `urls`.
    pub source_names: Vec<String>,
    pub logo: Option<String>,
    pub epg_id: Option<String>,
    pub epg_now: Option<String>,
    pub password: Option<String>,
}
/// A bounded XMLTV programme entry. Timestamps retain the source text so the
/// caller can apply the device timezone and clock policy at display time.
fn split_source(value: &str) -> (&str, &str) {
    value
        .split_once('$')
        .map_or((value.trim(), ""), |(url, name)| (url.trim(), name.trim()))
}

/// The maintained iptv-org China stream list intentionally leaves
/// `group-title` empty. Derive stable Chinese groups from the channel name so
/// the live drawer remains organized while the upstream playlist keeps its
/// broad HTTP/HLS coverage.
fn inferred_group(name: &str) -> String {
    let compact = name.to_ascii_lowercase();
    if compact.contains("cctv") || name.contains("中央") {
        return "央视".into();
    }
    if name.contains("卫视") {
        return "卫视".into();
    }
    for (needle, group) in [
        ("北京", "北京"),
        ("上海", "上海"),
        ("广东", "广东"),
        ("湖南", "湖南"),
        ("浙江", "浙江"),
        ("江苏", "江苏"),
        ("安徽", "安徽"),
        ("山东", "山东"),
        ("河南", "河南"),
        ("湖北", "湖北"),
        ("四川", "四川"),
        ("福建", "福建"),
        ("江西", "江西"),
        ("广西", "广西"),
        ("云南", "云南"),
        ("贵州", "贵州"),
        ("陕西", "陕西"),
        ("辽宁", "辽宁"),
        ("吉林", "吉林"),
        ("黑龙江", "黑龙江"),
        ("天津", "天津"),
        ("重庆", "重庆"),
        ("河北", "河北"),
        ("山西", "山西"),
        ("内蒙古", "内蒙古"),
        ("新疆", "新疆"),
        ("西藏", "西藏"),
        ("甘肃", "甘肃"),
        ("宁夏", "宁夏"),
        ("青海", "青海"),
        ("海南", "海南"),
    ] {
        if name.contains(needle) {
            return group.into();
        }
    }
    for (needle, group) in [
        ("新闻", "新闻"),
        ("体育", "体育"),
        ("少儿", "少儿"),
        ("儿童", "少儿"),
        ("财经", "财经"),
        ("电影", "电影"),
        ("音乐", "音乐"),
        ("纪录", "纪录片"),
    ] {
        if name.contains(needle) {
            return group.into();
        }
    }
    "其他".into()
}

/// A bounded XMLTV programme entry. Timestamps retain the source text so the
/// caller can apply the device timezone and clock policy at display time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpgProgram {
    pub channel_id: String,
    pub start: String,
    pub stop: String,
    pub title: String,
}

/// Rolling byte rate used by the live HUD. Samples are monotonic and bounded
/// so a stalled stream reports zero instead of retaining unbounded history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ByteRate {
    bytes: u64,
    window_ms: u64,
}
impl ByteRate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self, bytes: u64, elapsed_ms: u64) -> u64 {
        // Keep the accumulator bounded to the most recent minute. The old
        // implementation clamped only `window_ms`, so a long lived stream
        // kept adding bytes while dividing by 60 seconds and eventually
        // reported an ever increasing rate.
        if self.window_ms.saturating_add(elapsed_ms) > 60_000 {
            self.bytes = bytes;
            self.window_ms = elapsed_ms.min(60_000);
        } else {
            self.bytes = self.bytes.saturating_add(bytes);
            self.window_ms = self.window_ms.saturating_add(elapsed_ms);
        }
        if self.window_ms == 0 {
            0
        } else {
            self.bytes.saturating_mul(1000) / self.window_ms
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn format(bytes_per_second: u64) -> String {
        if bytes_per_second >= 1_000_000 {
            format!("{:.1} MB/s", bytes_per_second as f64 / 1_000_000.0)
        } else if bytes_per_second >= 1_000 {
            format!("{:.1} KB/s", bytes_per_second as f64 / 1_000.0)
        } else {
            format!("{} B/s", bytes_per_second)
        }
    }
}

/// Add a bounded timeshift offset to a live URL. Providers commonly accept
/// either `start` or `timeshift` in seconds. Existing query parameters are
/// preserved and fragments remain untouched.
pub fn with_timeshift(url: &str, offset_seconds: i64) -> Result<String, LiveError> {
    if offset_seconds.unsigned_abs() > MAX_TIMESHIFT_SECONDS {
        return Err(LiveError::InvalidUrl);
    }
    let mut parsed = Url::parse(url).map_err(|_| LiveError::InvalidUrl)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(LiveError::InvalidUrl);
    }
    // Replace a previous offset instead of accumulating duplicate query keys
    // when the user presses the live seek control repeatedly.
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| key != "timeshift")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    parsed.query_pairs_mut().clear().extend_pairs(pairs);
    parsed
        .query_pairs_mut()
        .append_pair("timeshift", &offset_seconds.to_string());
    Ok(parsed.to_string())
}

/// Convert the XMLTV timestamp form (`YYYYMMDDhhmmss +/-HHMM`) to Unix
/// milliseconds. XMLTV permits a fractional suffix, which is ignored because
/// programme windows are selected at second precision.
pub fn epg_timestamp_ms(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() < 14 || !bytes[..14].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = |start: usize, end: usize| -> Option<i64> { value.get(start..end)?.parse().ok() };
    let year = number(0, 4)? as i32;
    let month = number(4, 6)? as i32;
    let day = number(6, 8)? as i32;
    let hour = number(8, 10)? as i64;
    let minute = number(10, 12)? as i64;
    let second = number(12, 14)? as i64;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Howard Hinnant's civil date conversion, with the Unix epoch as origin.
    let adjusted_year = year - i32::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let month_index = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146097 + day_of_era - 719468;
    let mut timestamp = (days as i64)
        .saturating_mul(86_400)
        .saturating_add(hour * 3_600 + minute * 60 + second);
    let rest = value[14..].trim_start();
    if let Some(offset) = rest
        .as_bytes()
        .get(..5)
        .and_then(|part| std::str::from_utf8(part).ok())
    {
        if (offset.starts_with('+') || offset.starts_with('-'))
            && offset.as_bytes()[1..].iter().all(u8::is_ascii_digit)
        {
            let hours: i64 = offset[1..3].parse().ok()?;
            let minutes: i64 = offset[3..5].parse().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let delta = hours * 3_600 + minutes * 60;
            timestamp = if offset.starts_with('+') {
                timestamp.saturating_sub(delta)
            } else {
                timestamp.saturating_add(delta)
            };
        }
    }
    timestamp.checked_mul(1000)
}

/// Select the programme active at `now_ms`, preferring the narrowest window
/// when malformed feeds overlap entries for the same channel.
pub fn current_epg_title<'a>(
    programmes: &'a [EpgProgram],
    channel_id: &str,
    now_ms: i64,
) -> Option<&'a str> {
    programmes
        .iter()
        .filter(|programme| programme.channel_id == channel_id)
        .filter_map(|programme| {
            let start = epg_timestamp_ms(&programme.start)?;
            let stop = epg_timestamp_ms(&programme.stop)?;
            (start <= now_ms && now_ms < stop)
                .then_some((stop.saturating_sub(start), programme.title.as_str()))
        })
        .min_by_key(|(duration, _)| *duration)
        .map(|(_, title)| title)
}

/// Select an active programme when a single channel request omits a usable
/// channel ID. DIYP endpoints commonly return the queried channel name as a
/// display alias and leave each item without a channel field.
pub fn current_epg_title_any<'a>(programmes: &'a [EpgProgram], now_ms: i64) -> Option<&'a str> {
    programmes
        .iter()
        .filter_map(|programme| {
            let start = epg_timestamp_ms(&programme.start)?;
            let stop = epg_timestamp_ms(&programme.stop)?;
            (start <= now_ms && now_ms < stop)
                .then_some((stop.saturating_sub(start), programme.title.as_str()))
        })
        .min_by_key(|(duration, _)| *duration)
        .map(|(_, title)| title)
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
        let message = match self {
            Self::TooLarge => "直播源内容超过大小限制",
            Self::InvalidUtf8 => "直播源不是有效文本",
            Self::InvalidChannel => "直播源格式无效",
            Self::HlsPlaylist => "直播地址是 HLS 播放列表",
            Self::InvalidUrl => "直播源地址无效",
        };
        f.write_str(message)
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
        || (!channel.source_names.is_empty() && channel.source_names.len() != channel.urls.len())
        || channel
            .source_names
            .iter()
            .any(|name| name.len() > 512 || name.chars().any(char::is_control))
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
            // Some maintained playlists contain a second EXTINF before the
            // previous entry's URL. The original TVBox importer discards the
            // incomplete entry and keeps scanning, so one malformed row does
            // not hide the remaining channels.
            pending.take();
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
                source_names: Vec::new(),
                logo: None,
                epg_id: None,
                epg_now: None,
                password: None,
            };
            for (key, value) in attrs(&info[..split]) {
                match key.as_str() {
                    "group-title" => channel.group = value,
                    "tvg-logo" => channel.logo = Some(absolute(base, &value)?),
                    "tvg-id" => channel.epg_id = Some(value),
                    "tvg-name" if channel.name.is_empty() => channel.name = value,
                    // Several IPTV exporters put the channel gate directly
                    // on EXTINF. Preserve it so the UI can validate before
                    // opening the media URL, matching the JSON source path.
                    "password" | "pwd" | "channel-password"
                        if !value.is_empty() && value.len() <= 128 =>
                    {
                        channel.password = Some(value)
                    }
                    _ => {}
                }
            }
            if channel.group.is_empty() {
                channel.group = inferred_group(&channel.name);
            }
            pending = Some(channel);
        } else if let Some(value) = line.strip_prefix("#EXTGRP:") {
            group = value.trim().to_string();
            if let Some(channel) = &mut pending {
                channel.group = group.clone();
            }
        } else if !line.starts_with('#') {
            let mut channel = pending.take().ok_or(LiveError::InvalidChannel)?;
            // IPTV M3U exporters use the same `$source name` suffix as the
            // JSON/TXT formats. The suffix is display metadata and must not
            // become part of the URL sent to the player.
            let (source_url, source_name) = split_source(line);
            channel.urls.push(absolute(base, source_url)?);
            channel.source_names.push(source_name.to_owned());
            push(&mut channels, channel)?;
        }
    }
    Ok(channels)
}
fn txt(text: &str, base: Option<&Url>) -> Result<Vec<Channel>, LiveError> {
    let mut channels = Vec::new();
    let mut group = String::new();
    let mut pending = None::<Channel>;
    let finish = |pending: &mut Option<Channel>, channels: &mut Vec<Channel>| {
        let Some(channel) = pending.take() else {
            return Ok::<(), LiveError>(());
        };
        if channel.urls.is_empty() {
            return Ok(());
        }
        match push(channels, channel) {
            Ok(()) | Err(LiveError::InvalidChannel) => Ok(()),
            Err(error) => Err(error),
        }
    };
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        // Public TXT lists frequently contain a wrapped URL continuation or a
        // stray status line. The legacy importer keeps the valid channels and
        // ignores those rows, so one malformed line must not discard the list.
        let Some((name, urls)) = line.split_once(',') else {
            if let Some(channel) = pending.as_mut() {
                let (source_url, source_name) = split_source(line);
                if let Ok(url) = absolute(base, source_url) {
                    channel.urls.push(url);
                    channel.source_names.push(source_name.to_owned());
                }
            }
            continue;
        };
        finish(&mut pending, &mut channels)?;
        if urls.trim() == "#genre#" {
            group = name.trim().to_string();
            continue;
        }
        if name.trim().is_empty() || urls.trim().is_empty() {
            if !name.trim().is_empty() && urls.trim().is_empty() {
                pending = Some(Channel {
                    name: name.trim().to_owned(),
                    group: group.clone(),
                    urls: Vec::new(),
                    source_names: Vec::new(),
                    logo: None,
                    epg_id: None,
                    epg_now: None,
                    password: None,
                });
            }
            continue;
        }
        let mut alternatives = Vec::new();
        let mut source_names = Vec::new();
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
            let (source_url, source_name) = split_source(&remainder[..index]);
            let Ok(url) = absolute(base, source_url) else {
                alternatives.clear();
                break;
            };
            alternatives.push(url);
            source_names.push(source_name.to_owned());
            remainder = &remainder[index + 1..];
            if alternatives.len() >= MAX_CHANNEL_URLS {
                return Err(LiveError::TooLarge);
            }
        }
        let (source_url, source_name) = split_source(remainder);
        let Ok(url) = absolute(base, source_url) else {
            continue;
        };
        alternatives.push(url);
        source_names.push(source_name.to_owned());
        pending = Some(Channel {
            name: name.trim().to_string(),
            group: group.clone(),
            urls: alternatives,
            source_names,
            logo: None,
            epg_id: None,
            epg_now: None,
            password: None,
        });
        finish(&mut pending, &mut channels)?;
    }
    finish(&mut pending, &mut channels)?;
    if channels.is_empty() {
        return Err(LiveError::InvalidChannel);
    }
    Ok(channels)
}
pub fn inline_json(value: &Value, base: Option<&Url>) -> Result<Vec<Channel>, LiveError> {
    let groups = value.as_array().ok_or(LiveError::InvalidChannel)?;
    let mut channels = Vec::new();
    for group in groups {
        let raw_group_name = group
            .get("group")
            .or_else(|| group.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        // Legacy TVBox encodes a protected group as `name_password`.
        // Preserve explicit JSON password fields when present, otherwise
        // decode the suffix before exposing the group label.
        let (group_name, suffix_password) = raw_group_name
            .split_once('_')
            .map(|(name, password)| (name.trim(), Some(password.trim())))
            .unwrap_or((raw_group_name.trim(), None));
        let group_password = group
            .get("password")
            .or_else(|| group.get("pwd"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 128)
            .or_else(|| suffix_password.filter(|value| !value.is_empty() && value.len() <= 128));
        let Some(items) = group.get("channels").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .ok_or(LiveError::InvalidChannel)?;
            let mut urls = Vec::new();
            let mut source_names = Vec::new();
            if let Some(values) = item.get("urls") {
                let mut append = |value: &str| -> Result<(), LiveError> {
                    if urls.len() == MAX_CHANNEL_URLS {
                        return Err(LiveError::TooLarge);
                    }
                    let (source_url, source_name) = split_source(value);
                    urls.push(absolute(base, source_url)?);
                    source_names.push(source_name.to_owned());
                    Ok(())
                };
                match values {
                    Value::Array(values) => {
                        for value in values {
                            append(value.as_str().ok_or(LiveError::InvalidUrl)?)?;
                        }
                    }
                    // A few legacy feeds emit one URL as a scalar instead of
                    // the array accepted by the original safeJsonStringList.
                    Value::String(value) => append(value)?,
                    _ => return Err(LiveError::InvalidUrl),
                }
            } else if let Some(value) = item.get("url").and_then(Value::as_str) {
                let (source_url, source_name) = split_source(value);
                urls.push(absolute(base, source_url)?);
                source_names.push(source_name.to_owned());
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
                    source_names,
                    logo,
                    epg_id: item
                        .get("tvg-id")
                        .or_else(|| item.get("tvg_id"))
                        .or_else(|| item.get("epg_id"))
                        .or_else(|| item.get("epgId"))
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| Some(name.to_owned())),
                    epg_now: None,
                    password: group_password.map(str::to_owned),
                },
            )?;
        }
    }
    Ok(channels)
}

/// Parse the XMLTV subset used by TVBox live sources. Unknown tags and
/// malformed optional fields are skipped, while channel, programme and title
/// limits remain bounded to protect the service worker.
pub fn parse_xmltv(bytes: &[u8]) -> Result<Vec<EpgProgram>, LiveError> {
    if bytes.len() > MAX_EPG_BYTES {
        return Err(LiveError::TooLarge);
    }
    let mut reader = quick_xml::Reader::from_reader(bytes);
    reader.config_mut().trim_text(true);
    let mut buffer = Vec::new();
    let mut current: Option<EpgProgram> = None;
    let mut in_title = false;
    let mut output = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(quick_xml::events::Event::Start(event)) => match event.name().as_ref() {
                b"programme" => {
                    if current.is_some() {
                        return Err(LiveError::InvalidChannel);
                    }
                    let mut channel_id = String::new();
                    let mut start = String::new();
                    let mut stop = String::new();
                    for attribute in event.attributes().flatten() {
                        let value = attribute
                            .decode_and_unescape_value(reader.decoder())
                            .map_err(|_| LiveError::InvalidChannel)?;
                        match attribute.key.as_ref() {
                            b"channel" => channel_id = value.into_owned(),
                            b"start" => start = value.into_owned(),
                            b"stop" => stop = value.into_owned(),
                            _ => {}
                        }
                    }
                    if channel_id.is_empty() || start.is_empty() || stop.is_empty() {
                        return Err(LiveError::InvalidChannel);
                    }
                    current = Some(EpgProgram {
                        channel_id,
                        start,
                        stop,
                        title: String::new(),
                    });
                }
                b"title" if current.is_some() => in_title = true,
                _ => {}
            },
            Ok(quick_xml::events::Event::Text(text)) if in_title => {
                let title = text.unescape().map_err(|_| LiveError::InvalidChannel)?;
                let Some(programme) = current.as_mut() else {
                    return Err(LiveError::InvalidChannel);
                };
                if programme.title.len() + title.len() > 4096 {
                    return Err(LiveError::TooLarge);
                }
                programme.title.push_str(&title);
            }
            Ok(quick_xml::events::Event::End(event)) => match event.name().as_ref() {
                b"title" => in_title = false,
                b"programme" => {
                    let programme = current.take().ok_or(LiveError::InvalidChannel)?;
                    if programme.title.is_empty() {
                        continue;
                    }
                    if output.len() >= MAX_EPG_PROGRAMS {
                        return Err(LiveError::TooLarge);
                    }
                    output.push(programme);
                }
                _ => {}
            },
            Ok(quick_xml::events::Event::Eof) => break,
            Err(_) => return Err(LiveError::InvalidChannel),
            _ => {}
        }
        buffer.clear();
    }
    if current.is_some() {
        return Err(LiveError::InvalidChannel);
    }
    Ok(output)
}

/// Parse either XMLTV or the JSON EPG shape used by the legacy DIYP endpoint.
/// JSON entries accept `epg_data`, `data`, or `list` arrays and the common
/// `start`/`end` and `*_time` field spellings.
pub fn parse_epg(bytes: &[u8]) -> Result<Vec<EpgProgram>, LiveError> {
    if let Ok(programmes) = parse_xmltv(bytes) {
        if !programmes.is_empty() {
            return Ok(programmes);
        }
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| LiveError::InvalidChannel)?;
    let root = value.as_object();
    let channel = root
        .and_then(|root| root.get("channel_name").or_else(|| root.get("channel")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let array = root
        .and_then(|root| {
            [root.get("epg_data"), root.get("data"), root.get("list")]
                .into_iter()
                .flatten()
                .find_map(Value::as_array)
        })
        .or_else(|| value.as_array())
        .or_else(|| {
            root.and_then(|root| {
                root.get("data")
                    .and_then(Value::as_object)
                    .and_then(|data| {
                        [data.get("epg_data"), data.get("list")]
                            .into_iter()
                            .flatten()
                            .find_map(Value::as_array)
                    })
            })
        })
        .ok_or(LiveError::InvalidChannel)?;
    let mut output = Vec::new();
    for item in array.iter().take(MAX_EPG_PROGRAMS) {
        let object = item.as_object().ok_or(LiveError::InvalidChannel)?;
        let title = object
            .get("title")
            .or_else(|| object.get("name"))
            .or_else(|| object.get("program"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let title = title
            .trim_end_matches(" --免费使用")
            .trim_end_matches("--免费使用")
            .trim();
        if title.is_empty() || title.contains("未提供") || title.contains("暂无") {
            continue;
        }
        let start = object
            .get("start")
            .or_else(|| object.get("start_time"))
            .or_else(|| object.get("starttime"))
            .and_then(epg_value_timestamp);
        let stop = object
            .get("end")
            .or_else(|| object.get("end_time"))
            .or_else(|| object.get("endtime"))
            .and_then(epg_value_timestamp);
        if title.is_empty() || start.is_none() || stop.is_none() {
            continue;
        }
        let start = start.unwrap_or_default();
        let mut stop = stop.unwrap_or_default();
        if let (Some(start_ms), Some(stop_ms)) = (epg_timestamp_ms(&start), epg_timestamp_ms(&stop))
        {
            if stop_ms <= start_ms {
                stop = format_epg_timestamp_ms(stop_ms.saturating_add(86_400_000));
            }
        }
        output.push(EpgProgram {
            channel_id: object
                .get("channel")
                .or_else(|| object.get("channel_id"))
                .and_then(Value::as_str)
                .unwrap_or(channel)
                .to_owned(),
            start,
            stop,
            title: title.to_owned(),
        });
    }
    Ok(output)
}

fn format_epg_timestamp_ms(value: i64) -> String {
    let seconds = value.div_euclid(1_000);
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
        day_seconds / 3_600,
        (day_seconds / 60) % 60,
        day_seconds % 60
    )
}

fn normalize_epg_timestamp(value: &str) -> Option<String> {
    let value = value.trim();
    if value.len() >= 14 && value.as_bytes()[..14].iter().all(u8::is_ascii_digit) {
        return Some(value[..14].to_owned());
    }
    let digits: String = value.chars().filter(char::is_ascii_digit).collect();
    if digits.len() == 12 {
        return Some(format!("{digits}00"));
    }
    if digits.len() == 4 && value.contains(':') {
        let date = current_epg_date().replace('-', "");
        return Some(format!("{date}{digits}00"));
    }
    if digits.len() == 6 && value.contains(':') {
        let date = current_epg_date().replace('-', "");
        return Some(format!("{date}{digits}"));
    }
    if digits.len() < 14 {
        return None;
    }
    Some(digits[..14].to_owned())
}

fn epg_value_timestamp(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return normalize_epg_timestamp(text);
    }
    let number = value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|number| i64::try_from(number).ok()))?;
    if number <= 0 {
        return None;
    }
    // DIYP providers sometimes return Unix seconds or milliseconds instead
    // of an XMLTV timestamp. Convert those values to the same bounded form.
    if number >= 1_000_000_000 {
        let seconds = if number >= 1_000_000_000_000 {
            number / 1_000
        } else {
            number
        };
        let days = seconds.div_euclid(86_400);
        let day_seconds = seconds.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        return Some(format!(
            "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
            day_seconds / 3_600,
            (day_seconds / 60) % 60,
            day_seconds % 60
        ));
    }
    normalize_epg_timestamp(&number.to_string())
}

#[cfg(test)]
mod epg_tests {
    use super::*;

    #[test]
    fn xmltv_programmes_are_bounded_and_decoded() {
        let input = r#"<tv><programme channel="c1" start="20261230120000 +0000" stop="20261230130000 +0000"><title>新闻 &amp; 体育</title></programme></tv>"#.as_bytes();
        assert_eq!(
            parse_xmltv(input).unwrap(),
            vec![EpgProgram {
                channel_id: "c1".into(),
                start: "20261230120000 +0000".into(),
                stop: "20261230130000 +0000".into(),
                title: "新闻 & 体育".into(),
            }]
        );
    }

    #[test]
    fn xmltv_timestamp_applies_offset_and_selects_active_window() {
        assert_eq!(epg_timestamp_ms("19700101080000 +0800"), Some(0));
        let programmes = vec![
            EpgProgram {
                channel_id: "c1".into(),
                start: "19700101075900 +0800".into(),
                stop: "19700101080100 +0800".into(),
                title: "当前节目".into(),
            },
            EpgProgram {
                channel_id: "c1".into(),
                start: "19700101080030 +0800".into(),
                stop: "19700101080130 +0800".into(),
                title: "重叠节目".into(),
            },
        ];
        assert_eq!(
            current_epg_title(&programmes, "c1", 30_000),
            Some("重叠节目")
        );
        assert_eq!(
            current_epg_title(&programmes, "c1", 60_000),
            Some("重叠节目")
        );
        assert_eq!(current_epg_title(&programmes, "c1", 120_000), None);
    }

    #[test]
    fn m3u_channel_password_is_retained_for_masked_validation() {
        let input = b"#EXTM3U\n#EXTINF:-1 group-title=News password=secret,Locked\nhttps://example.test/live\n";
        let channels = parse(input, None).unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].password.as_deref(), Some("secret"));
    }

    #[test]
    fn m3u_without_group_title_gets_chinese_channel_group() {
        let input = "#EXTM3U\n#EXTINF:-1 tvg-id=1,CCTV-1 综合\nhttps://example.test/live.m3u8\n#EXTINF:-1 tvg-id=2,湖南卫视\nhttps://example.test/live2.m3u8\n".as_bytes();
        let channels = parse(input, None).unwrap();
        assert_eq!(
            channels
                .iter()
                .map(|c| c.group.as_str())
                .collect::<Vec<_>>(),
            ["央视", "卫视"]
        );
    }

    #[test]
    fn m3u_skips_unpaired_extinf_rows() {
        let input =
            b"#EXTM3U\n#EXTINF:-1,stale\n#EXTINF:-1,usable\nhttps://example.test/live.m3u8\n";
        let channels = parse(input, None).unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].name, "usable");
    }

    #[test]
    fn txt_keeps_single_url_channels() {
        let input = b"News,#genre#\nCCTV1,https://example.test/live\n";
        let channels = parse(input, None).unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].name, "CCTV1");
        assert_eq!(channels[0].group, "News");
        assert_eq!(channels[0].urls, ["https://example.test/live"]);
    }

    #[test]
    fn byte_rate_and_timeshift_are_bounded() {
        let mut rate = ByteRate::new();
        assert_eq!(rate.sample(1000, 1000), 1000);
        // Samples older than one minute must not keep inflating the rate.
        assert_eq!(rate.sample(60_000, 60_000), 1000);
        assert_eq!(rate.sample(1000, 1000), 1000);
        assert_eq!(ByteRate::format(1500), "1.5 KB/s");
        let shifted = with_timeshift("https://example.test/live?token=x", -30).unwrap();
        assert!(shifted.contains("token=x"));
        assert!(shifted.contains("timeshift=-30"));
        assert!(with_timeshift(
            "https://example.test/live",
            (MAX_TIMESHIFT_SECONDS + 1) as i64
        )
        .is_err());
    }
}

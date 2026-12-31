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
pub const MAX_EPG_PROGRAMS: usize = 16_384;
pub const MAX_TIMESHIFT_SECONDS: u64 = 7 * 24 * 60 * 60;
#[derive(Clone, Debug)]
pub struct Channel {
    pub name: String,
    pub group: String,
    pub urls: Vec<String>,
    pub logo: Option<String>,
    pub epg_id: Option<String>,
    pub epg_now: Option<String>,
    pub password: Option<String>,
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
                epg_now: None,
                password: None,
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
                    epg_now: None,
                    password: group
                        .get("password")
                        .or_else(|| group.get("pwd"))
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty() && value.len() <= 128)
                        .map(str::to_owned),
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

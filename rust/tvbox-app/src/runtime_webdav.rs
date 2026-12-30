//! One bounded directory result shared with the UI by Arc. Entry activation
//! uses the displayed listing identity/index, not an untrusted guessed media URL.
use super::*;
use crate::ui_webdav::{DavListing, DavMode};

impl Backend {
    pub(super) fn load_dav(
        &mut self,
        generation: u64,
        directory: String,
        mode: DavMode,
        token: &CancellationToken,
    ) -> Result<Event, String> {
        if directory.len() > 8192 {
            return Err("WebDAV 路径超过预算".into());
        }
        let settings = self
            .user
            .setting("webdav")
            .map_err(|_| "无法读取 WebDAV 配置")?;
        let configured = settings
            .as_ref()
            .and_then(|settings| settings.get("base"))
            .and_then(Value::as_str)
            .is_some_and(|base| !base.trim().is_empty());
        if !configured {
            if !directory.is_empty() {
                return Err("WebDAV 配置已变化，请返回并重新打开".into());
            }
            let listing = Arc::new(DavListing::unconfigured(mode));
            return Ok(Event::WebDav {
                generation,
                listing,
            });
        }
        let (client, _) = self
            .dav(token)
            .map_err(|_| "WebDAV 地址或凭据无效，请检查设置")?;
        let target = client
            .resolve(if directory.is_empty() {
                client.root().as_str()
            } else {
                &directory
            })
            .map_err(|_| "WebDAV 路径不在配置的服务器或目录内")?;
        if !target.path().ends_with('/') {
            return Err("WebDAV 目录路径无效".into());
        }
        let mut entries = client
            .list(target.as_str(), network_token(token))
            .map_err(|error| safe_dav_error("无法读取目录", &error))?;
        if mode == DavMode::SubtitlePicker {
            // Exact original picker behavior: siblings only, not a replacement
            // file manager that silently exposes directories or video files.
            entries.retain(|entry| !entry.directory && crate::ui_webdav::is_subtitle(&entry.name));
        }
        let listing = Arc::new(DavListing {
            root: client.root().to_string(),
            directory: target.to_string(),
            entries: entries.into(),
            mode,
        });
        if !listing.validate() {
            return Err("WebDAV 目录超过预算或包含无效路径".into());
        }
        if token.is_cancelled() {
            return Err("请求已取消".into());
        }
        Ok(Event::WebDav {
            generation,
            listing,
        })
    }
    pub(super) fn select_dav(
        &mut self,
        generation: u64,
        listing: Arc<DavListing>,
        index: usize,
        token: &CancellationToken,
    ) -> Result<Event, String> {
        if !listing.validate() || !listing.configured() {
            return Err("WebDAV 目录无效，请刷新后重试".into());
        }
        let mode = listing.mode;
        let entry = listing.entries.get(index).ok_or("WebDAV 文件已变化")?;
        if entry.directory {
            return Err("请先打开目录".into());
        }
        let (client, authorization) = self.dav(token).map_err(|_| "WebDAV 配置无效，请检查设置")?;
        if client.root().as_str() != listing.root {
            return Err("WebDAV 配置已变化，请刷新后重试".into());
        }
        let target = client
            .resolve(entry.url.as_str())
            .map_err(|_| "WebDAV 文件不在配置目录内")?;
        if mode == DavMode::SubtitlePicker {
            if !crate::ui_webdav::is_subtitle(&entry.name) {
                return Err("此文件不是支持的字幕".into());
            }
            let track = load_dav_subtitle(&client, entry, token)?;
            return Ok(Event::DavSubtitle {
                generation,
                track,
                label: crate::ui_webdav::display_value(&entry.name),
            });
        }
        if !crate::ui_webdav::is_video(&entry.name) {
            return Err("此文件不是可播放的视频".into());
        }
        let mut message = String::new();
        let subtitle =
            if let Some(subtitle) = crate::ui_webdav::sibling_subtitle(&listing.entries, entry) {
                match load_dav_subtitle(&client, subtitle, token) {
                    Ok(track) => Some(track),
                    Err(_) if token.is_cancelled() => return Err("请求已取消".into()),
                    Err(_) => {
                        message = "同名字幕读取失败，继续播放视频".into();
                        None
                    }
                }
            } else {
                None
            };
        if token.is_cancelled() {
            return Err("请求已取消".into());
        }
        let mut headers = serde_json::Map::new();
        if let Some(authorization) = authorization {
            headers.insert("Authorization".into(), Value::String(authorization));
        }
        let result = serde_json::json!({"url":target.as_str(), "title":entry.name, "headers":headers, "parse":0});
        Ok(Event::DavPlayback {
            generation,
            result,
            subtitle,
            message,
        })
    }
}

fn load_dav_subtitle(
    client: &crate::webdav::WebDavClient,
    entry: &crate::webdav::DavEntry,
    token: &CancellationToken,
) -> Result<crate::subtitle::SubtitleHandle, String> {
    let format =
        crate::subtitle::Format::infer(&entry.name).ok_or("此字幕格式尚未实现，原字幕保留")?;
    let bytes = client
        .subtitle_bytes(entry, network_token(token))
        .map_err(|error| safe_dav_error("读取字幕失败", &error))?;
    if token.is_cancelled() {
        return Err("请求已取消".into());
    }
    let _permit = tvbox_compat::resources::CpuGovernor::global()
        .acquire(
            token,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .map_err(|_| "字幕解析任务取消或过期")?;
    let track =
        crate::subtitle::Track::load(&bytes, format).map_err(|_| "字幕解析失败，原字幕保留")?;
    if token.is_cancelled() {
        return Err("请求已取消".into());
    }
    Ok(crate::subtitle::SubtitleHandle::new(track))
}
fn safe_dav_error(operation: &str, error: &crate::webdav::DavError) -> String {
    use crate::webdav::DavError;
    // Reqwest errors can include a token-bearing URL. Never forward Debug/Display
    // of a network error into the screen, logs or an HTTP status response.
    let reason = match error {
        DavError::Http(status) => return format!("{operation}：HTTP {status}"),
        DavError::InvalidMount => "配置无效",
        DavError::OutsideMount => "路径超出配置目录",
        DavError::InvalidXml => "目录响应无效",
        DavError::Limit => "响应超过允许大小",
        DavError::EmptySubtitle => "字幕为空",
        DavError::Network(_) | DavError::Transport(_) => "网络连接失败或请求取消",
    };
    format!("{operation}：{reason}")
}

#[cfg(test)]
#[path = "runtime_webdav_tests.rs"]
mod tests;

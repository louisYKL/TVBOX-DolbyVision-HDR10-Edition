//! Bounded QR rendering for the local push page.
//!
//! The result is an opaque premultiplied RGBA image that can use the existing
//! poster texture cache. It never participates in the native video surface.

use crate::poster::DecodedPoster;
use qrcodegen::{QrCode, QrCodeEcc};
use std::collections::VecDeque;
use std::sync::Arc;

pub const MAX_QR_PAYLOAD_BYTES: usize = 2 * 1024;
pub const QR_QUIET_ZONE_MODULES: usize = 4;
pub const MAX_QR_PIXELS: usize = 240;
pub const MAX_PUSH_CLIPBOARD_BYTES: usize = 8 * 1024;
pub const MAX_PUSH_CLIPBOARD_UNITS: usize = 8 * 1024;
const MAX_CACHE_ENTRIES: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QrError {
    EmptyPayload,
    PayloadTooLong,
    InvalidPayload,
    EncodingFailed,
}

/// Trim only the clipboard's surrounding whitespace and keep one bounded URL
/// candidate. Java's `String.length()` semantics are represented by UTF-16
/// units so supplementary characters cannot bypass the input budget.
pub fn bound_clipboard_text(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > MAX_PUSH_CLIPBOARD_BYTES
        || value
            .encode_utf16()
            .take(MAX_PUSH_CLIPBOARD_UNITS + 1)
            .count()
            > MAX_PUSH_CLIPBOARD_UNITS
        || value.chars().any(|character| character.is_control())
    {
        return None;
    }
    Some(value.to_owned())
}

/// Render one QR code with a four-module quiet zone and an integer module scale.
///
/// The input is deliberately capped below the QR implementation's maximum. The
/// push page only needs a short local URL; refusing oversized data keeps CPU and
/// image allocations bounded even if this helper is reused by a remote action.
pub fn encode_qr(payload: &str) -> Result<DecodedPoster, QrError> {
    if payload.is_empty() {
        return Err(QrError::EmptyPayload);
    }
    if payload.len() > MAX_QR_PAYLOAD_BYTES {
        return Err(QrError::PayloadTooLong);
    }
    if payload.chars().any(|character| character.is_control()) {
        return Err(QrError::InvalidPayload);
    }
    let qr =
        QrCode::encode_text(payload, QrCodeEcc::Medium).map_err(|_| QrError::EncodingFailed)?;
    let modules = usize::try_from(qr.size()).map_err(|_| QrError::EncodingFailed)?;
    let full_modules = modules
        .checked_add(QR_QUIET_ZONE_MODULES * 2)
        .ok_or(QrError::EncodingFailed)?;
    let scale = (MAX_QR_PIXELS / full_modules).max(1);
    let drawn_dimension = full_modules
        .checked_mul(scale)
        .filter(|dimension| *dimension <= MAX_QR_PIXELS)
        .ok_or(QrError::EncodingFailed)?;
    let dimension = MAX_QR_PIXELS;
    let offset = (dimension - drawn_dimension) / 2;
    let bytes = dimension
        .checked_mul(dimension)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(QrError::EncodingFailed)?;
    let mut rgba = vec![255u8; bytes];
    for y in 0..dimension {
        let Some(local_y) = y
            .checked_sub(offset)
            .filter(|local| *local < drawn_dimension)
        else {
            continue;
        };
        let module_y = local_y / scale;
        for x in 0..dimension {
            let Some(local_x) = x
                .checked_sub(offset)
                .filter(|local| *local < drawn_dimension)
            else {
                continue;
            };
            let module_x = local_x / scale;
            let dark = module_x >= QR_QUIET_ZONE_MODULES
                && module_x < QR_QUIET_ZONE_MODULES + modules
                && module_y >= QR_QUIET_ZONE_MODULES
                && module_y < QR_QUIET_ZONE_MODULES + modules
                && qr.get_module(
                    (module_x - QR_QUIET_ZONE_MODULES) as i32,
                    (module_y - QR_QUIET_ZONE_MODULES) as i32,
                );
            if dark {
                let offset = (y * dimension + x) * 4;
                rgba[offset] = 0;
                rgba[offset + 1] = 0;
                rgba[offset + 2] = 0;
            }
        }
    }
    Ok(DecodedPoster {
        width: dimension as u32,
        height: dimension as u32,
        rgba: Arc::from(rgba),
    })
}

/// Small LRU-like cache for repeated rendering of the same push payload.
///
/// Cloning a cached image only clones the `Arc<[u8]>`; the bounded pixel buffer
/// is shared by the UI scene and the renderer texture cache.
#[derive(Debug, Default)]
pub struct QrCache {
    entries: VecDeque<(String, DecodedPoster)>,
}
impl QrCache {
    pub fn get_or_encode(&mut self, payload: &str) -> Result<DecodedPoster, QrError> {
        if let Some(index) = self.entries.iter().position(|(key, _)| key == payload) {
            let entry = self.entries.remove(index).ok_or(QrError::EncodingFailed)?;
            let image = entry.1.clone();
            self.entries.push_back(entry);
            return Ok(image);
        }
        let image = encode_qr(payload)?;
        if self.entries.len() == MAX_CACHE_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back((payload.to_owned(), image.clone()));
        Ok(image)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(image: &DecodedPoster, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * image.width + x) * 4) as usize;
        image.rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn clipboard_text_is_trimmed_and_utf16_bounded() {
        assert_eq!(
            bound_clipboard_text("  https://example.test/video.mp4\n"),
            Some("https://example.test/video.mp4".into())
        );
        assert!(bound_clipboard_text("https://example.test/\nnext").is_none());
        assert!(bound_clipboard_text(&"x".repeat(MAX_PUSH_CLIPBOARD_BYTES + 1)).is_none());
        let supplementary = "😀".repeat(MAX_PUSH_CLIPBOARD_UNITS / 2 + 1);
        assert!(bound_clipboard_text(&supplementary).is_none());
    }

    #[test]
    fn push_qr_has_bounded_square_pixels_and_quiet_zone() {
        let image = encode_qr("http://192.0.2.10:9978/push.html").unwrap();
        assert!(image.validate());
        assert_eq!(image.width, MAX_QR_PIXELS as u32);
        assert_eq!(image.height, MAX_QR_PIXELS as u32);
        assert_eq!(pixel(&image, 0, 0), [255, 255, 255, 255]);
        assert_eq!(
            pixel(&image, image.width - 1, image.height - 1),
            [255, 255, 255, 255]
        );
        assert!(image
            .rgba
            .chunks_exact(4)
            .any(|pixel| pixel[..3] == [0, 0, 0]));
        assert!(image
            .rgba
            .chunks_exact(4)
            .any(|pixel| pixel[..3] == [255, 255, 255]));
    }

    #[test]
    fn qr_rejects_empty_control_and_oversized_payloads() {
        assert!(matches!(encode_qr(""), Err(QrError::EmptyPayload)));
        assert!(matches!(
            encode_qr("http://example.test/\n"),
            Err(QrError::InvalidPayload)
        ));
        let oversized = "x".repeat(MAX_QR_PAYLOAD_BYTES + 1);
        assert!(matches!(
            encode_qr(&oversized),
            Err(QrError::PayloadTooLong)
        ));
    }

    #[test]
    fn qr_cache_reuses_shared_pixels_and_is_bounded() {
        let mut cache = QrCache::default();
        let first = cache.get_or_encode("http://example.test/a").unwrap();
        let second = cache.get_or_encode("http://example.test/a").unwrap();
        assert_eq!(cache.len(), 1);
        assert!(Arc::ptr_eq(&first.rgba, &second.rgba));
        for index in 0..(MAX_CACHE_ENTRIES + 2) {
            cache
                .get_or_encode(&format!("http://example.test/{index}"))
                .unwrap();
        }
        assert_eq!(cache.len(), MAX_CACHE_ENTRIES);
    }
}

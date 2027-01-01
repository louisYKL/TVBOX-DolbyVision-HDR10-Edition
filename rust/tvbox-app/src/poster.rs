//! Lifecycle-owned, bounded poster loading. Idle workers wait on a condition
//! variable; activity destruction cancels requests and wakes all workers.
//! Rust owns fetching, validation, sampling, pixel conversion and the cache.
//! Android's framework BitmapFactory supplies image codecs (API 29 supported);
//! the shipped FFmpeg demux SDK does not contain JPEG/PNG/WebP image decoders.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tvbox_network::{CancellationToken, NetworkClient, Request, ReqwestTransport, RetryPolicy};

pub const MAX_POSTER_WIDTH: u32 = 240;
pub const MAX_POSTER_HEIGHT: u32 = 336;
pub const MAX_POSTER_PIXELS_BYTES: usize =
    MAX_POSTER_WIDTH as usize * MAX_POSTER_HEIGHT as usize * 4;
const MAX_POSTER_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 48;
const MAX_QUEUE: usize = 64;
const MAX_FAILED: usize = 256;
const MAX_URL_BYTES: usize = 8192;
#[cfg(any(target_os = "android", test))]
const MAX_SOURCE_PIXELS: u64 = 4 * 1024 * 1024;
type ImageDecoder = Arc<dyn Fn(&[u8]) -> Option<DecodedPoster> + Send + Sync>;

#[derive(Clone)]
pub struct DecodedPoster {
    pub width: u32,
    pub height: u32,
    /// Premultiplied RGBA8, tightly packed. Shared CPU/GPU owners keep the pixel
    /// allocation alive; a pointer by itself is NOT a safe cache identity.
    pub rgba: Arc<[u8]>,
}
impl std::fmt::Debug for DecodedPoster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedPoster")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba.len())
            .finish()
    }
}
impl DecodedPoster {
    pub fn validate(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.width <= MAX_POSTER_WIDTH
            && self.height <= MAX_POSTER_HEIGHT
            && self.rgba.len() == self.width as usize * self.height as usize * 4
    }
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<String, DecodedPoster>,
    order: VecDeque<String>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    queue: VecDeque<String>,
}
impl CacheState {
    fn cached(&mut self, url: &str) -> Option<DecodedPoster> {
        let found = self.entries.get(url)?.clone();
        self.order.retain(|key| key != url);
        self.order.push_back(url.to_owned());
        Some(found)
    }
    fn insert(&mut self, url: String, poster: DecodedPoster) {
        if !poster.validate() {
            return;
        }
        self.order.retain(|key| key != &url);
        if !self.entries.contains_key(&url) && self.entries.len() == MAX_CACHE_ENTRIES {
            if let Some(evict) = self.order.pop_front() {
                self.entries.remove(&evict);
            }
        }
        self.order.push_back(url.clone());
        self.entries.insert(url, poster);
    }
    fn enqueue(&mut self, url: &str) -> bool {
        if self.pending.contains(url) || self.failed.contains(url) {
            return false;
        }
        if self.queue.len() == MAX_QUEUE {
            if let Some(dropped) = self.queue.pop_front() {
                self.pending.remove(&dropped);
            }
        }
        self.pending.insert(url.to_owned());
        self.queue.push_back(url.to_owned());
        true
    }
}
struct Shared {
    state: Mutex<CacheState>,
    ready: Condvar,
    cancellation: CancellationToken,
    wake: Arc<dyn Fn() + Send + Sync>,
    decoder: ImageDecoder,
}
pub struct PosterCache {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}
impl PosterCache {
    #[cfg(any(not(target_os = "android"), test))]
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        // Hosts exercise cache/lifecycle code, not an Android codec substitute.
        Self::with_decoder(wake, ReqwestTransport::new().ok()?, Arc::new(|_| None))
    }
    #[cfg(target_os = "android")]
    pub fn for_android(
        wake: Arc<dyn Fn() + Send + Sync>,
        transport: ReqwestTransport,
        vm: Arc<jni::JavaVM>,
    ) -> Option<Self> {
        Self::with_decoder(
            wake,
            transport,
            Arc::new(move |bytes| android_bitmap::decode(&vm, bytes)),
        )
    }
    /// Clones share the supplied HTTP pool; tightening the timeout does not
    /// create another reqwest runtime or connection pool.
    fn with_decoder(
        wake: Arc<dyn Fn() + Send + Sync>,
        transport: ReqwestTransport,
        decoder: ImageDecoder,
    ) -> Option<Self> {
        let transport = transport
            .with_maximum_timeout(Duration::from_secs(8))
            .ok()?;
        let shared = Arc::new(Shared {
            state: Mutex::new(CacheState::default()),
            ready: Condvar::new(),
            cancellation: CancellationToken::new(),
            wake,
            decoder,
        });
        let topology = tvbox_compat::DeviceTopology::detect();
        let count = if topology.logical_cores <= 1 { 1 } else { 2 };
        let mut workers = Vec::with_capacity(count);
        for index in 0..count {
            let state = Arc::clone(&shared);
            let http = transport.clone();
            if let Ok(worker) = topology
                .thread_builder(format!("tvbox-poster-{index}"))
                .spawn(move || worker_loop(state, http))
            {
                workers.push(worker);
            }
        }
        if workers.is_empty() {
            return None;
        }
        Some(Self { shared, workers })
    }
    pub fn get_or_request(&self, url: &str) -> Option<DecodedPoster> {
        if self.shared.cancellation.is_cancelled()
            || url.len() > MAX_URL_BYTES
            || !matches!(url::Url::parse(url).ok()?.scheme(), "http" | "https")
        {
            return None;
        }
        let mut state = self.shared.state.lock().ok()?;
        if let Some(found) = state.cached(url) {
            return Some(found);
        }
        if state.enqueue(url) {
            self.shared.ready.notify_one();
        }
        None
    }
    pub fn clear_failed(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.failed.clear();
        }
    }
    /// Drop one decoded wallpaper/poster so the next redraw fetches it again.
    /// Pending work is left owned by its worker, while a queued duplicate is
    /// avoided until that worker releases the pending marker.
    pub fn invalidate(&self, url: &str) {
        let Ok(mut state) = self.shared.state.lock() else {
            return;
        };
        state.entries.remove(url);
        state.order.retain(|key| key != url);
        state.failed.remove(url);
        if !state.pending.contains(url) && state.enqueue(url) {
            self.shared.ready.notify_one();
        }
    }
    pub fn cancel(&self) {
        // The mutex closes the check/wait race: a worker cannot miss the notify
        // between observing cancellation=false and entering Condvar::wait.
        if let Ok(mut state) = self.shared.state.lock() {
            self.shared.cancellation.cancel();
            state.queue.clear();
            state.pending.clear();
            self.shared.ready.notify_all();
        } else {
            self.shared.cancellation.cancel();
            self.shared.ready.notify_all();
        }
    }
}
impl Drop for PosterCache {
    fn drop(&mut self) {
        self.cancel();
        // NativeActivity destruction must not join blocking HTTP/codec work.
        // Workers retain only bounded cache/VM/eventfd owners, no Activity or
        // raw window pointer. Cancellation suppresses completion callbacks.
        self.workers.clear();
    }
}
fn worker_loop(shared: Arc<Shared>, transport: ReqwestTransport) {
    let mut client = NetworkClient::new(transport);
    loop {
        let url = {
            let Ok(mut state) = shared.state.lock() else {
                return;
            };
            loop {
                if shared.cancellation.is_cancelled() {
                    return;
                }
                if let Some(url) = state.queue.pop_front() {
                    break url;
                }
                state = match shared.ready.wait(state) {
                    Ok(state) => state,
                    Err(_) => return,
                };
            }
        };
        let decoded = fetch_and_decode(
            &mut client,
            &url,
            shared.cancellation.clone(),
            &shared.decoder,
        );
        let notify = {
            let Ok(mut state) = shared.state.lock() else {
                return;
            };
            state.pending.remove(&url);
            if shared.cancellation.is_cancelled() {
                return;
            }
            if let Some(poster) = decoded.filter(DecodedPoster::validate) {
                state.insert(url, poster);
                true
            } else {
                if state.failed.len() == MAX_FAILED {
                    state.failed.clear();
                }
                state.failed.insert(url);
                false
            }
        };
        if notify && !shared.cancellation.is_cancelled() {
            (shared.wake)();
        }
    }
}
fn fetch_and_decode(
    client: &mut NetworkClient<ReqwestTransport>,
    url: &str,
    cancellation: CancellationToken,
    decoder: &ImageDecoder,
) -> Option<DecodedPoster> {
    let (origin, headers) = poster_url_parts(url);
    let mut builder = Request::builder(origin).ok()?;
    for (name, value) in headers {
        builder = builder.header(name, value).ok()?;
    }
    let request = builder
        .max_response_body_bytes(MAX_POSTER_BYTES)
        .retry_policy(RetryPolicy::new(0))
        .cancellation_token(cancellation.clone())
        .build()
        .ok()?;
    let response = client.execute(request).ok()?;
    if cancellation.is_cancelled() || !(200..=299).contains(&response.status()) {
        return None;
    }
    image_codec(response.body())?;
    let result = decoder(response.body())?;
    (!cancellation.is_cancelled() && result.validate()).then_some(result)
}

/// TVBox source documents append request headers to image URLs using the
/// legacy `@Name=value` syntax. Strip those suffixes before URL validation and
/// send only the two headers used by the original poster loader.
fn poster_url_parts(raw: &str) -> (&str, Vec<(&str, &str)>) {
    let mut parts = raw.split('@');
    let Some(origin) = parts.next() else {
        return (raw, Vec::new());
    };
    let mut headers = Vec::new();
    for part in parts {
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        let header = match name.trim().to_ascii_lowercase().as_str() {
            "user-agent" => "User-Agent",
            "referer" => "Referer",
            _ => continue,
        };
        let value = value.trim();
        if !value.is_empty() && value.len() <= 1024 {
            headers.push((header, value));
        }
    }
    if headers.is_empty() {
        (raw, Vec::new())
    } else {
        (origin, headers)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageCodec {
    Jpeg,
    Png,
    WebP,
}
fn image_codec(bytes: &[u8]) -> Option<ImageCodec> {
    if bytes.is_empty() || bytes.len() > MAX_POSTER_BYTES {
        None
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        // SOI plus a marker is enough to identify the codec. BitmapFactory
        // remains the authority for malformed JPEGs and dimensions.
        (bytes.len() >= 4).then_some(ImageCodec::Jpeg)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        // A PNG must at least contain the fixed IHDR chunk header and valid
        // nonzero dimensions. This rejects HTML or truncated signatures before
        // allocating a JNI byte array on the poster worker.
        if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
            return None;
        }
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        (width != 0 && height != 0).then_some(ImageCodec::Png)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        // RIFF's little-endian size excludes the first eight bytes. Accept
        // trailing transport padding, but never a body shorter than declared.
        let declared = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
        (declared >= 4 && declared.saturating_add(8) <= bytes.len()).then_some(ImageCodec::WebP)
    } else {
        None
    }
}
#[cfg(any(target_os = "android", test))]
fn scaled_size(width: u32, height: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
        return None;
    }
    let scale = (MAX_POSTER_WIDTH as f64 / width as f64)
        .min(MAX_POSTER_HEIGHT as f64 / height as f64)
        .min(1.0);
    Some((
        (width as f64 * scale)
            .round()
            .clamp(1.0, MAX_POSTER_WIDTH as f64) as u32,
        (height as f64 * scale)
            .round()
            .clamp(1.0, MAX_POSTER_HEIGHT as f64) as u32,
    ))
}
#[cfg(any(target_os = "android", test))]
fn sample_size(width: u32, height: u32, target: (u32, u32)) -> i32 {
    let mut sample = 1u32;
    while (width / sample).max(1) > target.0.saturating_mul(2)
        || (height / sample).max(1) > target.1.saturating_mul(2)
    {
        sample *= 2;
    }
    sample as i32
}
#[cfg(any(target_os = "android", test))]
fn premultiplied_rgba(argb: &[i32]) -> Arc<[u8]> {
    let mut rgba = Vec::with_capacity(argb.len() * 4);
    for &pixel in argb {
        let p = pixel as u32;
        let a = (p >> 24) as u8;
        for shift in [16, 8, 0] {
            let c = ((p >> shift) & 255) as u16;
            rgba.push(((c * u16::from(a) + 127) / 255) as u8);
        }
        rgba.push(a);
    }
    Arc::from(rgba)
}
#[cfg(target_os = "android")]
mod android_bitmap {
    use super::{image_codec, premultiplied_rgba, sample_size, scaled_size, DecodedPoster};
    use jni::{
        errors::Result as JniResult,
        objects::{JObject, JValue},
        JNIEnv, JavaVM,
    };

    pub fn decode(vm: &JavaVM, bytes: &[u8]) -> Option<DecodedPoster> {
        image_codec(bytes)?;
        // AttachGuard detaches only a thread attached here. JNI refs are local
        // to this call, including compressed bytes and both bitmap allocations.
        let mut env = vm.attach_current_thread().ok()?;
        let result = env.with_local_frame(32, |env| decode_local(env, bytes));
        // Malformed data / framework OOM must not poison a reused worker thread.
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return None;
        }
        result.ok().flatten()
    }
    fn decode_local(env: &mut JNIEnv<'_>, bytes: &[u8]) -> JniResult<Option<DecodedPoster>> {
        let data = env.byte_array_from_slice(bytes)?;
        let options = env.new_object("android/graphics/BitmapFactory$Options", "()V", &[])?;
        env.set_field(&options, "inJustDecodeBounds", "Z", JValue::Bool(1))?;
        let args = [
            JValue::Object(data.as_ref()),
            JValue::Int(0),
            JValue::Int(bytes.len() as i32),
            JValue::Object(&options),
        ];
        let signature = "([BIILandroid/graphics/BitmapFactory$Options;)Landroid/graphics/Bitmap;";
        env.call_static_method(
            "android/graphics/BitmapFactory",
            "decodeByteArray",
            signature,
            &args,
        )?;
        let width = env.get_field(&options, "outWidth", "I")?.i()?;
        let height = env.get_field(&options, "outHeight", "I")?.i()?;
        // Read bounds before pixel allocation, then cap the decoded sample. This
        // also handles very tall/narrow images without decoding their full size.
        let Some(target) = u32::try_from(width)
            .ok()
            .zip(u32::try_from(height).ok())
            .and_then(|(w, h)| scaled_size(w, h))
        else {
            return Ok(None);
        };
        env.set_field(&options, "inJustDecodeBounds", "Z", JValue::Bool(0))?;
        env.set_field(&options, "inScaled", "Z", JValue::Bool(0))?;
        env.set_field(
            &options,
            "inSampleSize",
            "I",
            JValue::Int(sample_size(width as u32, height as u32, target)),
        )?;
        let config = env
            .get_static_field(
                "android/graphics/Bitmap$Config",
                "ARGB_8888",
                "Landroid/graphics/Bitmap$Config;",
            )?
            .l()?;
        env.set_field(
            &options,
            "inPreferredConfig",
            "Landroid/graphics/Bitmap$Config;",
            JValue::Object(&config),
        )?;
        let bitmap = env
            .call_static_method(
                "android/graphics/BitmapFactory",
                "decodeByteArray",
                signature,
                &args,
            )?
            .l()?;
        if bitmap.is_null() {
            return Ok(None);
        }
        let result = read_pixels(env, &bitmap, target);
        // If a Java exception occurs, local refs still disappear on frame pop;
        // normal decoding immediately releases backing pixels as well.
        if !env.exception_check()? {
            let _ = env.call_method(&bitmap, "recycle", "()V", &[]);
        }
        result
    }
    fn read_pixels(
        env: &mut JNIEnv<'_>,
        bitmap: &JObject<'_>,
        target: (u32, u32),
    ) -> JniResult<Option<DecodedPoster>> {
        let scaled = env
            .call_static_method(
                "android/graphics/Bitmap",
                "createScaledBitmap",
                "(Landroid/graphics/Bitmap;IIZ)Landroid/graphics/Bitmap;",
                &[
                    JValue::Object(bitmap),
                    JValue::Int(target.0 as i32),
                    JValue::Int(target.1 as i32),
                    JValue::Bool(1),
                ],
            )?
            .l()?;
        if scaled.is_null() {
            return Ok(None);
        }
        let result = (|| -> JniResult<Option<DecodedPoster>> {
            let count = (target.0 * target.1) as i32;
            let pixels = env.new_int_array(count)?;
            env.call_method(
                &scaled,
                "getPixels",
                "([IIIIIII)V",
                &[
                    JValue::Object(pixels.as_ref()),
                    JValue::Int(0),
                    JValue::Int(target.0 as i32),
                    JValue::Int(0),
                    JValue::Int(0),
                    JValue::Int(target.0 as i32),
                    JValue::Int(target.1 as i32),
                ],
            )?;
            let mut argb = vec![0i32; count as usize];
            env.get_int_array_region(&pixels, 0, &mut argb)?;
            Ok(Some(DecodedPoster {
                width: target.0,
                height: target.1,
                rgba: premultiplied_rgba(&argb),
            }))
        })();
        if !env.exception_check()? && !env.is_same_object(bitmap, &scaled)? {
            let _ = env.call_method(&scaled, "recycle", "()V", &[]);
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn pixel() -> DecodedPoster {
        DecodedPoster {
            width: 1,
            height: 1,
            rgba: Arc::from([255u8; 4]),
        }
    }
    #[test]
    fn validates_dimensions_and_aspect_ratio_budget() {
        assert!(pixel().validate());
        assert!(!DecodedPoster {
            rgba: Arc::from([]),
            ..pixel()
        }
        .validate());
        assert_eq!(scaled_size(1000, 1400), Some((240, 336)));
        assert_eq!(scaled_size(1920, 1080), Some((240, 135)));
        assert_eq!(scaled_size(0, 100), None);
        assert_eq!(scaled_size(u32::MAX, u32::MAX), None);
        assert!(MAX_CACHE_ENTRIES * MAX_POSTER_PIXELS_BYTES < 15 * 1024 * 1024);
    }
    #[test]
    fn sample_and_argb_conversion_are_bounded_and_premultiplied() {
        for (w, h) in [
            (1920, 1080),
            (1000, 1400),
            (1, 4_000_000),
            (4_000_000, 1),
            (1, 1),
        ] {
            let target = scaled_size(w, h).unwrap();
            let s = sample_size(w, h, target) as u32;
            assert!(s.is_power_of_two());
            assert!((w / s).max(1) <= target.0 * 2);
            assert!((h / s).max(1) <= target.1 * 2);
        }
        assert_eq!(
            &*premultiplied_rgba(&[0x80ff8040u32 as i32, 0x00ff00ff, -1]),
            &[128, 64, 32, 128, 0, 0, 0, 0, 255, 255, 255, 255]
        );
    }
    #[test]
    fn cache_hits_refresh_lru_and_queue_is_bounded() {
        let mut state = CacheState::default();
        for index in 0..MAX_CACHE_ENTRIES {
            state.insert(index.to_string(), pixel());
        }
        state.cached("0").unwrap();
        state.insert("new".into(), pixel());
        assert!(state.entries.contains_key("0"));
        assert!(!state.entries.contains_key("1"));
        for index in 0..MAX_QUEUE + 10 {
            assert!(state.enqueue(&index.to_string()));
        }
        assert_eq!(state.queue.len(), MAX_QUEUE);
        assert_eq!(state.pending.len(), MAX_QUEUE);
        assert!(!state.pending.contains("0"));
        assert!(!state.enqueue("10"));
    }
    #[test]
    fn rejects_non_image_data_and_oversized_compressed_input() {
        assert_eq!(image_codec(b"<html>"), None);
        assert_eq!(image_codec(b"\xff\xd8\xff\xe0"), Some(ImageCodec::Jpeg));
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1]);
        assert_eq!(image_codec(&png), Some(ImageCodec::Png));
        assert_eq!(image_codec(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(
            image_codec(b"RIFF\x04\0\0\0WEBPxxxx"),
            Some(ImageCodec::WebP)
        );
        assert_eq!(image_codec(b"RIFF\xff\xff\xff\x7fWEBPxxxx"), None);
        let mut large = vec![0u8; MAX_POSTER_BYTES + 1];
        large[..3].copy_from_slice(b"\xff\xd8\xff");
        assert_eq!(image_codec(&large), None);
    }
    #[test]
    fn poster_urls_extract_legacy_request_headers() {
        let (origin, headers) = poster_url_parts(
            "https://example.test/poster.jpg@User-Agent=fixture-agent@Referer=https://example.test/",
        );
        assert_eq!(origin, "https://example.test/poster.jpg");
        assert_eq!(
            headers,
            vec![
                ("User-Agent", "fixture-agent"),
                ("Referer", "https://example.test/")
            ]
        );
        let (plain, headers) = poster_url_parts("https://example.test/poster.jpg");
        assert_eq!(plain, "https://example.test/poster.jpg");
        assert!(headers.is_empty());
    }
    #[test]
    fn cancellation_wakes_idle_workers_without_polling_or_callbacks() {
        let mut cache = PosterCache::new(Arc::new(|| panic!("cancelled cache woke UI"))).unwrap();
        cache.cancel();
        assert!(cache
            .get_or_request("https://example.com/poster.jpg")
            .is_none());
        for worker in cache.workers.drain(..) {
            worker.join().unwrap();
        }
        assert!(cache.shared.state.lock().unwrap().queue.is_empty());
    }
}

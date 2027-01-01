//! Rust NativeActivity entry and lifecycle/input ownership.
//!
//! Framework callbacks run on Android's main thread. Rendering uses one Rust
//! worker and retained ANativeWindow references. Window destruction flushes the
//! worker before returning; there is no C++ activity adapter or app JNI call.

use crate::ndk::*;
use crate::render_worker::{DrawResult, FrameTarget, RenderWorker};
use crate::ui::{Item, MediaAction};
use crate::ui_layout::{UiRect, UiViewport};
use crate::ui_scene::UiCard;
use crate::{
    play_resolver::{classify_playback_url, validate_special_playback_url},
    runtime,
    ui::{Action, Page},
};
use crate::{shell, ui::UiController, ui_scene::UiScene};
use std::ffi::CStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

use tvbox_player::session::{
    android::{PlaybackSession, VideoWindow},
    SessionCommand, SessionConfig, SessionEvent, TrackSelection,
};

#[repr(C)]
struct Timespec {
    seconds: isize,
    nanos: isize,
}
#[repr(C)]
struct TimerSpec {
    interval: Timespec,
    initial: Timespec,
}

#[link(name = "c")]
extern "C" {
    fn eventfd(value: u32, flags: i32) -> i32;
    fn timerfd_create(clock: i32, flags: i32) -> i32;
    fn timerfd_settime(fd: i32, flags: i32, value: *const TimerSpec, old: *mut TimerSpec) -> i32;
    fn read(fd: i32, data: *mut c_void, size: usize) -> isize;
    fn write(fd: i32, data: *const c_void, size: usize) -> isize;
}
use std::ffi::{c_int, c_void};

struct WindowReference {
    window: *mut c_void,
    scene: Arc<UiScene>,
    content_rect: Option<UiRect>,
    subtitle: Option<crate::subtitle::SubtitleHandle>,
    media_generation: u64,
    position_ms: u64,
    subtitle_offset: i64,
    subtitle_font_scale: f32,
    source_id: u64,
    track_id: u64,
}
#[derive(Default)]
struct GpuOwner {
    renderer: Option<crate::gpu_ui::UiRenderer>,
    window: usize,
    width: u32,
    height: u32,
    selection: Vec<usize>,
    retired: Vec<crate::gpu_ui::UiRetirement>,
}
// An ANativeWindow reference may be used by the producer/render thread. Each
// reference is acquired on the callback thread and released by its Rust owner.
unsafe impl Send for WindowReference {}

impl WindowReference {
    unsafe fn acquire(window: *mut c_void, scene: Arc<UiScene>) -> Self {
        unsafe { ANativeWindow_acquire(window) };
        Self {
            window,
            scene,
            content_rect: None,
            subtitle: None,
            media_generation: 0,
            position_ms: 0,
            subtitle_offset: 0,
            subtitle_font_scale: 1.0,
            source_id: 0,
            track_id: 0,
        }
    }
}
impl Drop for WindowReference {
    fn drop(&mut self) {
        unsafe { ANativeWindow_release(self.window) };
    }
}
impl FrameTarget for WindowReference {
    type Owner = GpuOwner;
    fn reset(owner: &mut GpuOwner) {
        owner.retired.retain(|retired| !retired.is_detached());
        if let Some(renderer) = owner.renderer.take() {
            if let Ok(retired) = renderer.retire() {
                owner.retired.push(retired);
            }
        }
        owner.window = 0;
    }
    fn render(&mut self, snapshot: &shell::TvboxShellSnapshot, owner: &mut GpuOwner) -> DrawResult {
        let (width, height) = (
            snapshot.surface_width.max(1) as u32,
            snapshot.surface_height.max(1) as u32,
        );
        crate::ndk::android_log(&format!(
            "frame render window={:p} size={}x{} scene_items={}",
            self.window,
            width,
            height,
            self.scene.items.len()
        ));
        let cpu_fallback = || {
            // The primary window belongs to MediaCodec while the player is
            // visible. Never lock and post a CPU shell frame over video just
            // because the optional SDR child renderer failed.
            if self.scene.overlay {
                false
            } else {
                unsafe { crate::renderer::android::render_window_snapshot(self.window, snapshot) }
            }
        };
        if owner.window != self.window as usize || owner.width != width || owner.height != height {
            Self::reset(owner);
            owner.retired.retain(|retired| !retired.is_detached());
            if owner.retired.len() >= 2 {
                return DrawResult::Retry;
            }
            match unsafe { crate::gpu_ui::UiRenderer::new(self.window, width, height) } {
                Ok(renderer) => {
                    owner.renderer = Some(renderer);
                    owner.window = self.window as usize;
                    owner.width = width;
                    owner.height = height;
                }
                Err(error) => {
                    crate::ndk::android_log(&format!("renderer new failed: {error}"));
                    return if cpu_fallback() {
                        crate::ndk::android_log(
                            "CPU fallback submitted after renderer init failure",
                        );
                        DrawResult::Complete
                    } else {
                        DrawResult::Failed
                    };
                }
            }
        }
        let Some(renderer) = owner.renderer.as_mut() else {
            return if cpu_fallback() {
                DrawResult::Complete
            } else {
                DrawResult::Failed
            };
        };
        if renderer.set_content_rect(self.content_rect).is_err() {
            // A driver may accept the EGL setup and still reject the first
            // content rectangle. Detach the child surface before posting the
            // CPU frame, otherwise the stale child can remain above the
            // primary window and present as a black screen.
            if let Some(renderer) = owner.renderer.take() {
                if let Ok(retired) = renderer.retire() {
                    owner.retired.push(retired);
                }
            }
            owner.window = self.window as usize;
            owner.width = width;
            owner.height = height;
            return if cpu_fallback() {
                DrawResult::Complete
            } else {
                DrawResult::Failed
            };
        }
        let result = if let Some(handle) = &self.subtitle {
            let Some(mut track) = handle.try_lock() else {
                return DrawResult::Retry;
            };
            track.set_timeline(tvbox_subtitle::Timeline::new(
                self.media_generation,
                self.subtitle_offset,
            ));
            if track
                .select_into(
                    self.position_ms,
                    self.media_generation,
                    &mut owner.selection,
                )
                .is_err()
            {
                return DrawResult::Failed;
            }
            let mut overlay =
                crate::gpu_ui::SubtitleOverlay::empty(self.media_generation, self.position_ms);
            overlay.source_id = self.source_id;
            overlay.track_id = self.track_id;
            overlay.font_scale = self.subtitle_font_scale;
            match &mut *track {
                crate::subtitle::Track::Text(track) => {
                    let cues = owner
                        .selection
                        .iter()
                        .take(32)
                        .filter_map(|&index| {
                            track.render(index, self.media_generation).ok().flatten()
                        })
                        .collect::<Vec<_>>();
                    overlay.content = crate::gpu_ui::SubtitleContent::Text(&cues);
                    renderer.draw_with_subtitles(&self.scene, &overlay)
                }
                crate::subtitle::Track::Ass(track) => {
                    let cues = owner
                        .selection
                        .iter()
                        .take(32)
                        .filter_map(|&index| {
                            track.render(index, self.media_generation).ok().flatten()
                        })
                        .collect::<Vec<_>>();
                    overlay.content = crate::gpu_ui::SubtitleContent::Ass {
                        header: track.header(),
                        cues: &cues,
                    };
                    renderer.draw_with_subtitles(&self.scene, &overlay)
                }
                crate::subtitle::Track::Pgs(track) => {
                    if let Some(&index) = owner.selection.last() {
                        let frame = match track.render(index, self.media_generation) {
                            Ok(frame) => frame,
                            Err(_) => return DrawResult::Failed,
                        };
                        overlay.content = crate::gpu_ui::SubtitleContent::Bitmap(&frame);
                        renderer.draw_with_subtitles(&self.scene, &overlay)
                    } else {
                        renderer.draw(&self.scene)
                    }
                }
            }
        } else {
            renderer.draw(&self.scene)
        };
        match result {
            Ok(true) if renderer.needs_animation_frame() => {
                crate::ndk::android_log("renderer draw submitted animate");
                DrawResult::Animate
            }
            Ok(true) => {
                crate::ndk::android_log("renderer draw submitted");
                DrawResult::Complete
            }
            Ok(false) => {
                crate::ndk::android_log("renderer draw backpressure");
                DrawResult::Retry
            }
            Err(error) => {
                crate::ndk::android_log(&format!("renderer draw failed: {error}"));
                // Keep the primary NativeActivity window visible when the
                // optional SurfaceControl/EGL path fails after initialization.
                // Retiring first removes the stale opaque child surface that
                // would otherwise cover the CPU fallback with black pixels.
                if let Some(renderer) = owner.renderer.take() {
                    if let Ok(retired) = renderer.retire() {
                        owner.retired.push(retired);
                    }
                }
                owner.window = self.window as usize;
                owner.width = width;
                owner.height = height;
                if cpu_fallback() {
                    crate::ndk::android_log("CPU fallback submitted after renderer draw failure");
                    DrawResult::Complete
                } else {
                    DrawResult::Failed
                }
            }
        }
    }
}

struct ClipboardBridge {
    vm: Arc<jni::JavaVM>,
    activity: jni::objects::GlobalRef,
}

fn sqlite_text(
    env: &mut jni::JNIEnv<'_>,
    object: jni::objects::JObject<'_>,
) -> jni::errors::Result<String> {
    if object.is_null() {
        return Ok(String::new());
    }
    let text = env
        .call_method(&object, "toString", "()Ljava/lang/String;", &[])?
        .l()?;
    if text.is_null() {
        return Ok(String::new());
    }
    Ok(env
        .get_string(&jni::objects::JString::from(text))?
        .to_string_lossy()
        .into_owned())
}

/// Decrypt a value written by Hawk 2's Android Keystore serializer.
///
/// Hawk stores `hawk-aes-gcm:` followed by an Android no-wrap Base64 envelope.
/// The envelope contains a version byte, a 12-byte GCM nonce, and the
/// ciphertext with its 16-byte authentication tag. The Android Keystore key
/// is intentionally used here instead of exporting key material into Rust.
/// Values from older Hawk stores, or values that cannot be decrypted on this
/// device, return `None` and remain available to the audit export unchanged.
fn decrypt_hawk2_value(
    env: &mut jni::JNIEnv<'_>,
    storage_key: &str,
    value: &str,
) -> jni::errors::Result<Option<String>> {
    const PREFIX: &str = "hawk-aes-gcm:";
    if !value.starts_with(PREFIX) {
        return Ok(None);
    }

    let encoded = env.new_string(&value[PREFIX.len()..])?;
    let base64 = env.find_class("android/util/Base64")?;
    let flags = jni::objects::JValue::Int(2); // Base64.NO_WRAP
    let decoded = env
        .call_static_method(
            &base64,
            "decode",
            "(Ljava/lang/String;I)[B",
            &[jni::objects::JValue::Object(encoded.as_ref()), flags],
        )?
        .l()?;
    if decoded.is_null() {
        return Ok(None);
    }
    let decoded = jni::objects::JByteArray::from(decoded);
    let length = env.get_array_length(&decoded)? as usize;
    if length < 1 + 12 + 16 || length > 256 * 1024 {
        return Ok(None);
    }
    let mut envelope = vec![0_i8; length];
    env.get_byte_array_region(&decoded, 0, &mut envelope)?;
    if envelope[0] != 1 {
        return Ok(None);
    }

    let key_store_class = env.find_class("java/security/KeyStore")?;
    let provider = env.new_string("AndroidKeyStore")?;
    let key_store = env
        .call_static_method(
            &key_store_class,
            "getInstance",
            "(Ljava/lang/String;)Ljava/security/KeyStore;",
            &[jni::objects::JValue::Object(provider.as_ref())],
        )?
        .l()?;
    if key_store.is_null() {
        return Ok(None);
    }
    let null = jni::objects::JObject::null();
    env.call_method(
        &key_store,
        "load",
        "(Ljava/security/KeyStore$LoadStoreParameter;)V",
        &[jni::objects::JValue::Object(&null)],
    )?;
    let alias = env.new_string("com.orhanobut.hawk.aes-gcm")?;
    let secret_key = env
        .call_method(
            &key_store,
            "getKey",
            "(Ljava/lang/String;[C)Ljava/security/Key;",
            &[
                jni::objects::JValue::Object(alias.as_ref()),
                jni::objects::JValue::Object(&null),
            ],
        )?
        .l()?;
    if secret_key.is_null() {
        return Ok(None);
    }

    let iv = env.byte_array_from_slice(
        &envelope[1..13]
            .iter()
            .map(|byte| *byte as u8)
            .collect::<Vec<_>>(),
    )?;
    let parameter = env.new_object(
        "javax/crypto/spec/GCMParameterSpec",
        "(I[B)V",
        &[
            jni::objects::JValue::Int(128),
            jni::objects::JValue::Object(iv.as_ref()),
        ],
    )?;
    let cipher_class = env.find_class("javax/crypto/Cipher")?;
    let algorithm = env.new_string("AES/GCM/NoPadding")?;
    let cipher = env
        .call_static_method(
            &cipher_class,
            "getInstance",
            "(Ljava/lang/String;)Ljavax/crypto/Cipher;",
            &[jni::objects::JValue::Object(algorithm.as_ref())],
        )?
        .l()?;
    env.call_method(
        &cipher,
        "init",
        "(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V",
        &[
            jni::objects::JValue::Int(2), // Cipher.DECRYPT_MODE
            jni::objects::JValue::Object(&secret_key),
            jni::objects::JValue::Object(&parameter),
        ],
    )?;

    let mut aad = b"hawk-aes-gcm".to_vec();
    aad.push(1);
    aad.extend_from_slice(storage_key.as_bytes());
    let aad = env.byte_array_from_slice(&aad)?;
    env.call_method(
        &cipher,
        "updateAAD",
        "([B)V",
        &[jni::objects::JValue::Object(aad.as_ref())],
    )?;
    let ciphertext = env.byte_array_from_slice(
        &envelope[13..]
            .iter()
            .map(|byte| *byte as u8)
            .collect::<Vec<_>>(),
    )?;
    let plain = env
        .call_method(
            &cipher,
            "doFinal",
            "([B)[B",
            &[jni::objects::JValue::Object(ciphertext.as_ref())],
        )?
        .l()?;
    if plain.is_null() {
        return Ok(None);
    }
    let plain = jni::objects::JByteArray::from(plain);
    let plain_length = env.get_array_length(&plain)? as usize;
    if plain_length == 0 || plain_length > 256 * 1024 {
        return Ok(None);
    }
    let mut bytes = vec![0_i8; plain_length];
    env.get_byte_array_region(&plain, 0, &mut bytes)?;
    let serialized =
        String::from_utf8(bytes.into_iter().map(|byte| byte as u8).collect::<Vec<_>>()).ok();
    let Some(serialized) = serialized else {
        return Ok(None);
    };
    let Some((_, json)) = serialized.split_once('@') else {
        return Ok(None);
    };
    if serde_json::from_str::<serde_json::Value>(json).is_err() {
        return Ok(None);
    }
    Ok(Some(json.to_owned()))
}

fn migrate_legacy_hawk(
    vm: Option<&Arc<jni::JavaVM>>,
    activity: *mut c_void,
    directory: &std::path::Path,
) {
    // SharedPreferences live beside the app's files directory. Avoid touching
    // the Java activity during NativeActivity creation on a fresh install.
    // Several vendor framework implementations expose an incomplete activity
    // object at that point and can terminate the process on a preference call.
    // Existing installations still take the migration path once a legacy file
    // is present.
    let preference_root = directory.parent().unwrap_or(directory).join("shared_prefs");
    let has_legacy_preferences = ["Hawk.xml", "Hawk2.xml", "crypto.KEY_256.xml"]
        .iter()
        .any(|name| preference_root.join(name).is_file());
    if !has_legacy_preferences {
        return;
    }
    let Some(vm) = vm else { return };
    if activity.is_null() {
        return;
    }
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let result = env.with_local_frame(512, |env| -> jni::errors::Result<Option<String>> {
        let activity = unsafe { jni::objects::JObject::from_raw(activity.cast()) };
        let mut settings = serde_json::Map::new();
        // Hawk has used both the original `Hawk` preference file and the
        // encrypted `Hawk2` store across releases.  Read both, plus the
        // standalone key file used by the crypto helper.  The importer keeps
        // strict size limits below so unrelated preference blobs are ignored.
        for name in ["Hawk", "Hawk2", "crypto.KEY_256"] {
            let pref_name = env.new_string(name)?;
            let prefs = env
                .call_method(
                    &activity,
                    "getSharedPreferences",
                    "(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
                    &[
                        jni::objects::JValue::Object(pref_name.as_ref()),
                        jni::objects::JValue::Int(0),
                    ],
                )?
                .l()?;
            if prefs.is_null() {
                continue;
            }
            let all = env
                .call_method(&prefs, "getAll", "()Ljava/util/Map;", &[])?
                .l()?;
            if all.is_null() {
                continue;
            }
            let entries = env
                .call_method(&all, "entrySet", "()Ljava/util/Set;", &[])?
                .l()?;
            let iterator = env
                .call_method(&entries, "iterator", "()Ljava/util/Iterator;", &[])?
                .l()?;
            while env.call_method(&iterator, "hasNext", "()Z", &[])?.z()? {
                let entry = env
                    .call_method(&iterator, "next", "()Ljava/lang/Object;", &[])?
                    .l()?;
                let key = env
                    .call_method(&entry, "getKey", "()Ljava/lang/Object;", &[])?
                    .l()?;
                let value = env
                    .call_method(&entry, "getValue", "()Ljava/lang/Object;", &[])?
                    .l()?;
                let key = sqlite_text(env, key)?;
                let value = sqlite_text(env, value)?;
                if key.is_empty() || key.len() > 256 || value.len() > 256 * 1024 {
                    continue;
                }
                let value = match decrypt_hawk2_value(env, &key, &value) {
                    Ok(Some(value)) => value,
                    Ok(None) => value,
                    Err(_) => {
                        let _ = env.exception_clear();
                        value
                    }
                };
                let parsed = serde_json::from_str::<serde_json::Value>(&value)
                    .unwrap_or(serde_json::Value::String(value));
                settings.insert(key, parsed);
            }
        }
        if settings.is_empty() {
            return Ok(None);
        }
        let bytes =
            serde_json::to_vec(&serde_json::json!({"settings": settings})).unwrap_or_default();
        Ok(String::from_utf8(bytes).ok())
    });
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    if let Ok(Some(json)) = result {
        let _ = std::fs::write(directory.join("tvbox-hawk-export.json"), json);
    }
}

/// Read the legacy Room database through Android's own SQLite implementation
/// and leave a bounded JSON export for the Rust storage importer. Keeping the
/// query on the framework side avoids shipping a second SQLite engine into the
/// APK and works with both the v1/v3 schemas used by TVBox.
fn migrate_legacy_sqlite(vm: Option<&Arc<jni::JavaVM>>, directory: &std::path::Path) {
    let Some(vm) = vm else { return };
    let database_root = directory.parent().unwrap_or(directory).join("databases");
    let database = [
        database_root.join("tvbox.v3.db"),
        database_root.join("tvbox.db"),
        directory.join("databases/tvbox.v3.db"),
        directory.join("databases/tvbox.db"),
    ]
    .into_iter()
    .find(|path| path.is_file());
    let Some(database) = database else { return };
    let Ok(mut env) = vm.attach_current_thread() else {
        return;
    };
    let result = env.with_local_frame(256, |env| -> jni::errors::Result<Option<String>> {
        let database_class = env.find_class("android/database/sqlite/SQLiteDatabase")?;
        let path = env.new_string(database.to_string_lossy().as_ref())?;
        let null = jni::objects::JObject::null();
        let database = env
            .call_static_method(
                database_class,
                "openDatabase",
                "(Ljava/lang/String;Landroid/database/sqlite/SQLiteDatabase$CursorFactory;I)Landroid/database/sqlite/SQLiteDatabase;",
                &[
                    jni::objects::JValue::Object(path.as_ref()),
                    jni::objects::JValue::Object(&null),
                    jni::objects::JValue::Int(1),
                ],
            )?
            .l()?;
        if database.is_null() {
            return Ok(None);
        }
        let query = env.new_string(
            "SELECT sourceKey,vodId,updateTime,dataJson FROM vodRecord ORDER BY updateTime DESC LIMIT 4096",
        )?;
        let cursor = env
            .call_method(
                &database,
                "rawQuery",
                "(Ljava/lang/String;[Ljava/lang/String;)Landroid/database/Cursor;",
                &[
                    jni::objects::JValue::Object(query.as_ref()),
                    jni::objects::JValue::Object(&null),
                ],
            )?
            .l()?;
        let mut history = Vec::new();
        let mut favorites = Vec::new();
        let mut settings = serde_json::Map::new();
        while env.call_method(&cursor, "moveToNext", "()Z", &[])?.z()? {
            let source = env
                .call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(0)])?
                .l()?;
            let id = env
                .call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(1)])?
                .l()?;
            let updated = env
                .call_method(&cursor, "getLong", "(I)J", &[jni::objects::JValue::Int(2)])?
                .j()?;
            let data = env
                .call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(3)])?
                .l()?;
            let source = sqlite_text(env, source)?;
            let id = sqlite_text(env, id)?;
            let data = sqlite_text(env, data)?;
            if source.is_empty() || id.is_empty() || data.len() > 256 * 1024 {
                continue;
            }
            let mut record = serde_json::from_str::<serde_json::Value>(&data)
                .unwrap_or_else(|_| serde_json::json!({}));
            if !record.is_object() {
                record = serde_json::json!({});
            }
            let Some(object) = record.as_object_mut() else {
                continue;
            };
            object.insert("source".into(), serde_json::Value::String(source));
            object.insert("id".into(), serde_json::Value::String(id));
            object.insert(
                "updated_at_ms".into(),
                serde_json::Value::from(updated.max(0) as u64),
            );
            history.push(record);
        }
        let _ = env.call_method(&cursor, "close", "()V", &[]);
        // v1/v2 databases kept favorites in a separate table. Older builds
        // without that table simply raise a SQLite exception, which is cleared
        // and treated as an empty collection.
        if let Ok(collect_query) = env.new_string(
            "SELECT sourceKey,vodId,updateTime,name,pic FROM vodCollect ORDER BY updateTime DESC LIMIT 4096",
        ) {
            let collect_result = env.call_method(
                &database,
                "rawQuery",
                "(Ljava/lang/String;[Ljava/lang/String;)Landroid/database/Cursor;",
                &[
                    jni::objects::JValue::Object(collect_query.as_ref()),
                    jni::objects::JValue::Object(&null),
                ],
            );
            if let Ok(collect) = collect_result.and_then(|value| value.l()) {
                while env.call_method(&collect, "moveToNext", "()Z", &[])?.z()? {
                    let source = env.call_method(&collect, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(0)])?.l()?;
                    let id = env.call_method(&collect, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(1)])?.l()?;
                    let updated = env.call_method(&collect, "getLong", "(I)J", &[jni::objects::JValue::Int(2)])?.j()?;
                    let title = env.call_method(&collect, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(3)])?.l()?;
                    let poster = env.call_method(&collect, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(4)])?.l()?;
                    let source = sqlite_text(env, source)?;
                    let id = sqlite_text(env, id)?;
                    if source.is_empty() || id.is_empty() {
                        continue;
                    }
                    favorites.push(serde_json::json!({
                        "source": source,
                        "id": id,
                        "title": sqlite_text(env, title)?,
                        "poster": sqlite_text(env, poster)?,
                        "position_ms": 0,
                        "duration_ms": 0,
                        "updated_at_ms": updated.max(0) as u64,
                    }));
                }
                let _ = env.call_method(&collect, "close", "()V", &[]);
            } else if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
        }
        // Some Room revisions keep user supplied sources/parsers in small
        // auxiliary tables instead of SharedPreferences. Preserve those rows
        // as bounded settings arrays so the Rust runtime can rehydrate them
        // on first launch. Missing tables are expected on older databases.
        let legacy_tables = [
            ("localSource", "legacy_local_source"),
            ("localParse", "legacy_local_parse"),
            ("localLive", "legacy_local_live"),
            ("sourceState", "legacy_source_state"),
        ];
        for (table, setting) in legacy_tables {
            let Ok(query) = env.new_string(format!("SELECT * FROM {table} LIMIT 128")) else {
                continue;
            };
            let Ok(cursor_value) = env.call_method(
                &database,
                "rawQuery",
                "(Ljava/lang/String;[Ljava/lang/String;)Landroid/database/Cursor;",
                &[
                    jni::objects::JValue::Object(query.as_ref()),
                    jni::objects::JValue::Object(&null),
                ],
            ) else {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_clear();
                }
                continue;
            };
            let Ok(cursor) = cursor_value.l() else { continue };
            let count = env
                .call_method(&cursor, "getColumnCount", "()I", &[])
                .ok()
                .and_then(|value| value.i().ok())
                .unwrap_or(0)
                .clamp(0, 64);
            let mut rows = Vec::new();
            let mut retained = 0usize;
            while env.call_method(&cursor, "moveToNext", "()Z", &[]).ok().and_then(|v| v.z().ok()).unwrap_or(false) {
                let mut row = serde_json::Map::new();
                for index in 0..count {
                    let Ok(name) = env
                        .call_method(&cursor, "getColumnName", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(index)])
                        .and_then(|value| value.l())
                        .map(|value| sqlite_text(env, value))
                        .and_then(|value| value)
                    else { continue };
                    let value = env
                        .call_method(&cursor, "getString", "(I)Ljava/lang/String;", &[jni::objects::JValue::Int(index)])
                        .ok()
                        .and_then(|value| value.l().ok())
                        .map(|value| sqlite_text(env, value).unwrap_or_default())
                        .unwrap_or_default();
                    if !name.is_empty()
                        && name.len() <= 128
                        && value.len() <= 256 * 1024
                        && retained.saturating_add(name.len()).saturating_add(value.len())
                            <= 1024 * 1024
                    {
                        retained = retained
                            .saturating_add(name.len())
                            .saturating_add(value.len());
                        row.insert(name, serde_json::Value::String(value));
                    }
                }
                if !row.is_empty() { rows.push(serde_json::Value::Object(row)); }
            }
            let _ = env.call_method(&cursor, "close", "()V", &[]);
            if !rows.is_empty() { settings.insert(setting.into(), serde_json::Value::Array(rows)); }
        }
        let _ = env.call_method(&database, "close", "()V", &[]);
        if history.is_empty() && favorites.is_empty() && settings.is_empty() {
            return Ok(None);
        }
        let value = serde_json::json!({
            "history": history,
            "favorites": favorites,
            "settings": settings,
        });
        let bytes = serde_json::to_vec(&value).unwrap_or_default();
        if bytes.len() > 8 * 1024 * 1024 {
            return Ok(None);
        }
        Ok(String::from_utf8(bytes).ok())
    });
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    if let Ok(Some(json)) = result {
        let _ = std::fs::write(directory.join("tvbox-sqlite-export.json"), json);
    }
}
impl ClipboardBridge {
    fn new(
        vm: Arc<jni::JavaVM>,
        env: &mut jni::JNIEnv<'_>,
        activity: &jni::objects::JObject<'_>,
    ) -> Option<Self> {
        Some(Self {
            vm,
            activity: env.new_global_ref(activity).ok()?,
        })
    }

    fn read_text(&self) -> Option<String> {
        let mut env = self.vm.attach_current_thread().ok()?;
        let result = env.with_local_frame(32, |env| -> jni::errors::Result<Option<String>> {
            let service = env.new_string("clipboard")?;
            let manager = env
                .call_method(
                    self.activity.as_obj(),
                    "getSystemService",
                    "(Ljava/lang/String;)Ljava/lang/Object;",
                    &[jni::objects::JValue::Object(service.as_ref())],
                )?
                .l()?;
            if manager.is_null() {
                return Ok(None);
            }
            let clip = env
                .call_method(
                    &manager,
                    "getPrimaryClip",
                    "()Landroid/content/ClipData;",
                    &[],
                )?
                .l()?;
            if clip.is_null() || env.call_method(&clip, "getItemCount", "()I", &[])?.i()? <= 0 {
                return Ok(None);
            }
            let item = env
                .call_method(
                    &clip,
                    "getItemAt",
                    "(I)Landroid/content/ClipData$Item;",
                    &[jni::objects::JValue::Int(0)],
                )?
                .l()?;
            if item.is_null() {
                return Ok(None);
            }
            let text = env
                .call_method(
                    &item,
                    "coerceToText",
                    "(Landroid/content/Context;)Ljava/lang/CharSequence;",
                    &[jni::objects::JValue::Object(self.activity.as_obj())],
                )?
                .l()?;
            if text.is_null() {
                return Ok(None);
            }
            let text = env
                .call_method(&text, "toString", "()Ljava/lang/String;", &[])?
                .l()?;
            if text.is_null() {
                return Ok(None);
            }
            let text = jni::objects::JString::from(text);
            let value = env.get_string(&text)?.to_string_lossy().into_owned();
            Ok(Some(value))
        });
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return None;
        }
        result
            .ok()
            .flatten()
            .and_then(|text| crate::qr::bound_clipboard_text(&text))
    }

    fn adjust_volume(&self, delta: f32) -> Option<u8> {
        let mut env = self.vm.attach_current_thread().ok()?;
        let result = env.with_local_frame(16, |env| -> jni::errors::Result<Option<u8>> {
            let service = env.new_string("audio")?;
            let manager = env
                .call_method(
                    self.activity.as_obj(),
                    "getSystemService",
                    "(Ljava/lang/String;)Ljava/lang/Object;",
                    &[jni::objects::JValue::Object(service.as_ref())],
                )?
                .l()?;
            if manager.is_null() {
                return Ok(None);
            }
            let current = env
                .call_method(
                    &manager,
                    "getStreamVolume",
                    "(I)I",
                    &[jni::objects::JValue::Int(3)],
                )?
                .i()?;
            let maximum = env
                .call_method(
                    &manager,
                    "getStreamMaxVolume",
                    "(I)I",
                    &[jni::objects::JValue::Int(3)],
                )?
                .i()?;
            if maximum <= 0 {
                return Ok(None);
            }
            let next = (current as f32 + delta * maximum as f32 * 2.0)
                .round()
                .clamp(0.0, maximum as f32) as i32;
            env.call_method(
                &manager,
                "setStreamVolume",
                "(III)V",
                &[
                    jni::objects::JValue::Int(3),
                    jni::objects::JValue::Int(next),
                    jni::objects::JValue::Int(0),
                ],
            )?;
            Ok(Some((next * 100 / maximum).clamp(0, 100) as u8))
        });
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return None;
        }
        result.ok().flatten()
    }

    fn adjust_brightness(&self, delta: f32) -> Option<u8> {
        let mut env = self.vm.attach_current_thread().ok()?;
        let result = env.with_local_frame(16, |env| -> jni::errors::Result<Option<u8>> {
            let window = env
                .call_method(
                    self.activity.as_obj(),
                    "getWindow",
                    "()Landroid/view/Window;",
                    &[],
                )?
                .l()?;
            if window.is_null() {
                return Ok(None);
            }
            let attrs = env
                .call_method(
                    &window,
                    "getAttributes",
                    "()Landroid/view/WindowManager$LayoutParams;",
                    &[],
                )?
                .l()?;
            if attrs.is_null() {
                return Ok(None);
            }
            let current = env.get_field(&attrs, "screenBrightness", "F")?.f()?;
            let current = if current.is_finite() && current >= 0.0 {
                current
            } else {
                0.5
            };
            let next = (current + delta * 2.0).clamp(0.0, 1.0);
            env.set_field(
                &attrs,
                "screenBrightness",
                "F",
                jni::objects::JValue::Float(next),
            )?;
            env.call_method(
                &window,
                "setAttributes",
                "(Landroid/view/WindowManager$LayoutParams;)V",
                &[jni::objects::JValue::Object(&attrs)],
            )?;
            Ok(Some((next * 100.0).round() as u8))
        });
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return None;
        }
        result.ok().flatten()
    }

    /// Start one of the legacy external players using the same Android Intent
    /// contract as the original app. Package lookup and the activity launch
    /// happen on the activity thread, while no Java object is retained after
    /// this call returns.
    fn launch_external_player(
        &self,
        player_type: u64,
        url: &str,
        title: &str,
        subtitle: &str,
        headers: &serde_json::Value,
    ) -> Result<bool, String> {
        if url.is_empty() || url.len() > 2 * 1024 * 1024 {
            return Err("外部播放器地址无效".into());
        }
        let mut playback_url = url.to_owned();
        if player_type == 10 {
            if let Some(values) = headers.as_object() {
                let mut pairs = Vec::new();
                for (name, value) in values {
                    let Some(value) = value.as_str() else {
                        return Err("外部播放器请求头无效".into());
                    };
                    if name.len() > 128 || value.len() > 4096 {
                        return Err("外部播放器请求头过长".into());
                    }
                    pairs.push(format!(
                        "{}={}",
                        url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>(),
                        url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
                    ));
                }
                if !pairs.is_empty() {
                    playback_url.push('|');
                    playback_url.push_str(&pairs.join("&"));
                }
            }
        }
        if playback_url.len() > 2 * 1024 * 1024 {
            return Err("外部播放器地址过长".into());
        }
        let (package, activity) = match player_type {
            10 => {
                // MX Player has separate free and pro package names.
                let packages = [
                    (
                        "com.mxtech.videoplayer.pro",
                        "com.mxtech.videoplayer.ActivityScreen",
                    ),
                    (
                        "com.mxtech.videoplayer.ad",
                        "com.mxtech.videoplayer.ad.ActivityScreen",
                    ),
                ];
                let mut selected = None;
                let mut env = self.vm.attach_current_thread().map_err(|e| e.to_string())?;
                env.with_local_frame(32, |env| -> jni::errors::Result<()> {
                    let pm = env
                        .call_method(
                            self.activity.as_obj(),
                            "getPackageManager",
                            "()Landroid/content/pm/PackageManager;",
                            &[],
                        )?
                        .l()?;
                    for (pkg, class_name) in packages {
                        let name = env.new_string(pkg)?;
                        let info = env.call_method(
                            &pm,
                            "getApplicationInfo",
                            "(Ljava/lang/String;I)Landroid/content/pm/ApplicationInfo;",
                            &[
                                jni::objects::JValue::Object(name.as_ref()),
                                jni::objects::JValue::Int(0),
                            ],
                        );
                        if let Ok(info) = info.and_then(|value| value.l()) {
                            if !info.is_null()
                                && env
                                    .get_field(&info, "enabled", "Z")
                                    .and_then(|value| value.z())
                                    .unwrap_or(false)
                            {
                                selected = Some((pkg, class_name));
                                break;
                            }
                        }
                        if env.exception_check().unwrap_or(false) {
                            let _ = env.exception_clear();
                        }
                    }
                    Ok(())
                })
                .map_err(|e| e.to_string())?;
                selected.ok_or_else(|| "未安装 MX 播放器".to_owned())?
            }
            11 => ("xyz.re.player.ex", "xyz.re.player.ex.MainActivity"),
            12 => ("com.brouken.player", ""),
            _ => return Ok(false),
        };
        let mut env = self.vm.attach_current_thread().map_err(|e| e.to_string())?;
        env.with_local_frame(64, |env| -> jni::errors::Result<bool> {
            let package_manager = env
                .call_method(
                    self.activity.as_obj(),
                    "getPackageManager",
                    "()Landroid/content/pm/PackageManager;",
                    &[],
                )?
                .l()?;
            let package_name = env.new_string(package)?;
            let info = env
                .call_method(
                    &package_manager,
                    "getApplicationInfo",
                    "(Ljava/lang/String;I)Landroid/content/pm/ApplicationInfo;",
                    &[
                        jni::objects::JValue::Object(package_name.as_ref()),
                        jni::objects::JValue::Int(0),
                    ],
                )?
                .l()?;
            if info.is_null()
                || !env
                    .get_field(&info, "enabled", "Z")
                    .and_then(|value| value.z())
                    .unwrap_or(false)
            {
                return Ok(false);
            }
            let intent_class = env.find_class("android/content/Intent")?;
            let action = env.new_string("android.intent.action.VIEW")?;
            let intent = env.new_object(
                intent_class,
                "(Ljava/lang/String;)V",
                &[jni::objects::JValue::Object(action.as_ref())],
            )?;
            let uri_class = env.find_class("android/net/Uri")?;
            let url_value = env.new_string(&playback_url)?;
            let uri = env
                .call_static_method(
                    &uri_class,
                    "parse",
                    "(Ljava/lang/String;)Landroid/net/Uri;",
                    &[jni::objects::JValue::Object(url_value.as_ref())],
                )?
                .l()?;
            let mime = env.new_string("video/*")?;
            env.call_method(
                &intent,
                "setDataAndType",
                "(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;",
                &[
                    jni::objects::JValue::Object(&uri),
                    jni::objects::JValue::Object(mime.as_ref()),
                ],
            )?;
            env.call_method(
                &intent,
                "setPackage",
                "(Ljava/lang/String;)Landroid/content/Intent;",
                &[jni::objects::JValue::Object(package_name.as_ref())],
            )?;
            if !activity.is_empty() {
                let class_name = env.new_string(activity)?;
                env.call_method(
                    &intent,
                    "setClassName",
                    "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                    &[
                        jni::objects::JValue::Object(package_name.as_ref()),
                        jni::objects::JValue::Object(class_name.as_ref()),
                    ],
                )?;
            }
            for (key, value) in [("title", title), ("name", title)] {
                let key = env.new_string(key)?;
                let value = env.new_string(value)?;
                env.call_method(
                    &intent,
                    "putExtra",
                    "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                    &[
                        jni::objects::JValue::Object(key.as_ref()),
                        jni::objects::JValue::Object(value.as_ref()),
                    ],
                )?;
            }
            if !subtitle.trim().is_empty() {
                let key = env.new_string("subtitle")?;
                let value = env.new_string(subtitle)?;
                env.call_method(
                    &intent,
                    "putExtra",
                    "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                    &[
                        jni::objects::JValue::Object(key.as_ref()),
                        jni::objects::JValue::Object(value.as_ref()),
                    ],
                )?;
                if player_type == 10 {
                    let subtitle_value = env.new_string(subtitle)?;
                    let subtitle_uri = env
                        .call_static_method(
                            &uri_class,
                            "parse",
                            "(Ljava/lang/String;)Landroid/net/Uri;",
                            &[jni::objects::JValue::Object(subtitle_value.as_ref())],
                        )?
                        .l()?;
                    let subtitle_array =
                        env.new_object_array(1, "android/net/Uri", &subtitle_uri)?;
                    let key = env.new_string("subs")?;
                    env.call_method(
                        &intent,
                        "putExtra",
                        "(Ljava/lang/String;[Landroid/os/Parcelable;)Landroid/content/Intent;",
                        &[
                            jni::objects::JValue::Object(key.as_ref()),
                            jni::objects::JValue::Object(&subtitle_array),
                        ],
                    )?;
                }
            }
            if player_type == 11 {
                let header_json = headers
                    .as_object()
                    .map(serde_json::to_string)
                    .transpose()
                    .unwrap_or(None)
                    .unwrap_or_else(|| "{}".to_owned());
                let key = env.new_string("reex.extra.http_header")?;
                let value = env.new_string(header_json)?;
                env.call_method(
                    &intent,
                    "putExtra",
                    "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
                    &[
                        jni::objects::JValue::Object(key.as_ref()),
                        jni::objects::JValue::Object(value.as_ref()),
                    ],
                )?;
            }
            env.call_method(
                self.activity.as_obj(),
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[jni::objects::JValue::Object(&intent)],
            )?;
            Ok(true)
        })
        .map_err(|error| error.to_string())
    }
}

struct ActivityState {
    /// NativeActivity handle used for window system UI flags. It is only
    /// accessed from the serialized NativeActivity callback thread.
    activity: *mut NativeActivity,
    shell: shell::ShellState,
    ui: UiController,
    runtime: Option<runtime::Runtime>,
    posters: Option<crate::poster::PosterCache>,
    management: crate::management::ManagementBridge,
    clipboard: Option<ClipboardBridge>,
    qr_cache: crate::qr::QrCache,
    local_server: Option<tvbox_network::LocalServer>,
    services_fd: Arc<OwnedFd>,
    timer_fd: OwnedFd,
    media: Option<PlaybackSession>,
    retiring_media: Option<PlaybackSession>,
    pending_player: Option<(u64, String, serde_json::Value)>,
    current_play: Option<(String, serde_json::Value)>,
    embedded_cues: usize,
    embedded_subtitle_enabled: bool,
    live_fallbacks: Vec<String>,
    live_base: Option<(u64, String, serde_json::Value)>,
    preview_requested: bool,
    pending_live_channel: Option<(Arc<crate::live::Channel>, usize)>,
    video_visible: bool,
    media_status: String,
    live_network_bytes: u64,
    live_network_sampled_at: std::time::Instant,
    live_network_speed: String,
    live_player_type: u64,
    display_hdr_types: u32,
    media_duration_us: Option<i64>,
    subtitle_font_scale: f32,
    history: Option<tvbox_config::user_state::LibraryRecord>,
    history_saved_at: std::time::Instant,
    resume_position_us: Option<i64>,
    subtitle: Option<crate::subtitle::SubtitleHandle>,
    subtitle_offset: i64,
    source_serial: u64,
    subtitle_serial: u64,
    aspect_mode: tvbox_player::aspect::AspectMode,
    video_size: Option<(u32, u32)>,
    controls_touched: std::time::Instant,
    controls_hidden: bool,
    painted_controls: std::cell::Cell<bool>,
    pointer: crate::pointer::PointerTracker,
    tap_confirmation: crate::pointer_tap::TapConfirmation,
    pointer_target: Option<usize>,
    pointer_scroll: (f32, f32),
    /// Residual drag velocity in design pixels per timer tick. It decays on
    /// the activity timer so touch scrolling keeps moving after release while
    /// DPAD focus navigation remains discrete.
    pointer_inertia: (f32, f32),
    pointer_inertia_anchor: (f32, f32),
    pointer_seek_origin: Option<u64>,
    pointer_seek_preview: Option<u64>,
    active_source: Option<String>,
    renderer: RenderWorker<WindowReference>,
    window: *mut c_void,
    content_rect: Option<UiRect>,
    input_queue: *mut c_void,
}

impl ActivityState {
    fn viewport(&self) -> UiViewport {
        let snapshot = self.shell.snapshot();
        UiViewport::new(
            snapshot.surface_width.max(0) as u32,
            snapshot.surface_height.max(0) as u32,
        )
        .with_content(self.content_rect)
    }
    fn measured_video_rect(&self) -> Option<UiRect> {
        let (source_width, source_height) = self.video_size?;
        let snapshot = self.shell.snapshot();
        let rect = tvbox_player::aspect::measure(
            snapshot.surface_width.max(0) as u32,
            snapshot.surface_height.max(0) as u32,
            source_width,
            source_height,
            self.aspect_mode,
        );
        (!rect.is_empty()).then_some(UiRect {
            x: rect.x as f32,
            y: rect.y as f32,
            w: rect.width as f32,
            h: rect.height as f32,
        })
    }
    fn remote_input_target(
        kind: crate::ui::InputKind,
    ) -> Option<crate::management::RemoteInputTarget> {
        use crate::management::RemoteInputTarget;
        match kind {
            crate::ui::InputKind::Subscription => Some(RemoteInputTarget::Config),
            crate::ui::InputKind::LiveUrl => Some(RemoteInputTarget::Live),
            crate::ui::InputKind::WebDavBase => Some(RemoteInputTarget::WebDavUrl),
            crate::ui::InputKind::WebDavUser => Some(RemoteInputTarget::WebDavUsername),
            crate::ui::InputKind::WebDavPassword => Some(RemoteInputTarget::WebDavPassword),
            crate::ui::InputKind::SubtitleUrl
            | crate::ui::InputKind::SubtitleSearch
            | crate::ui::InputKind::Search
            | crate::ui::InputKind::LivePassword => None,
        }
    }
    fn clear_active_input(&self) {
        self.management.set_active_input(None);
    }
    fn sync_remote_input(&mut self) -> bool {
        let snapshot = self.shell.snapshot();
        if snapshot.lifecycle != shell::TVBOX_SHELL_LIFECYCLE_RESUMED
            || snapshot.has_focus == 0
            || self.window.is_null()
            || self.input_queue.is_null()
        {
            self.clear_active_input();
            return false;
        }
        // At most three fields are owned by a visible form. Copy their kinds
        // onto the stack before applying drafts, without allocating every wake.
        let kinds: [Option<crate::ui::InputKind>; 3] = {
            let fields = self.ui.remote_input_kinds();
            std::array::from_fn(|index| fields.get(index).copied())
        };
        let mut targets = [crate::management::RemoteInputTarget::Config; 3];
        let mut count = 0;
        for kind in kinds.iter().flatten().copied() {
            if let Some(target) = Self::remote_input_target(kind) {
                targets[count] = target;
                count += 1;
            }
        }
        self.management.set_active_inputs(&targets[..count]);
        let generation = self.ui.generation();
        let mut changed = false;
        for kind in kinds.into_iter().flatten() {
            let Some(target) = Self::remote_input_target(kind) else {
                continue;
            };
            let Some(draft) = self.management.take_input(target) else {
                continue;
            };
            changed |= draft
                .apply(|text| self.ui.generation() == generation && self.ui.fill_input(kind, text));
        }
        changed
    }
    fn open_input_with_text(&mut self, kind: crate::ui::InputKind, text: String) {
        self.clear_active_input();
        self.ui.begin_input_with_text(kind, text);
        let _ = self.sync_remote_input();
    }
    fn open_input(&mut self, kind: crate::ui::InputKind) {
        self.open_input_with_text(kind, String::new());
    }
    fn cancel_pointer(&mut self) {
        self.ui.clear_press();
        self.pointer.cancel();
        self.tap_confirmation.cancel();
        self.pointer_target = None;
        self.pointer_scroll = (0.0, 0.0);
        self.pointer_inertia = (0.0, 0.0);
        self.pointer_inertia_anchor = (0.0, 0.0);
        self.pointer_seek_origin = None;
        self.pointer_seek_preview = None;
    }
    fn controls_visible(&self) -> bool {
        !self.controls_hidden && self.controls_touched.elapsed() < std::time::Duration::from_secs(5)
    }
    fn show_controls(&mut self) {
        self.controls_hidden = false;
        self.controls_touched = std::time::Instant::now();
    }
    fn navigate_back(&mut self) -> bool {
        let leaving_preview = self.ui.page() == &Page::Detail
            && (self.video_visible || self.preview_requested || self.pending_player.is_some());
        self.clear_active_input();
        self.cancel_pointer();
        if self.ui.page() == &Page::Player && self.controls_visible() {
            self.controls_hidden = true;
            return true;
        }
        if self.ui.webdav_blocks_back() {
            return true;
        }
        if let Some((directory, mode)) = self.ui.webdav_parent() {
            self.request(runtime::Command::WebDav { directory, mode });
            return true;
        }
        let consumed = self.ui.back();
        if consumed {
            if self.ui.page() != &Page::Player {
                unsafe { set_immersive_system_ui(self.activity, false) };
            }
            if leaving_preview {
                self.preview_requested = false;
                self.pending_player = None;
                self.media_action(MediaAction::Stop);
                self.video_visible = false;
                self.timer(false);
            }
            if let Some(runtime) = &self.runtime {
                runtime.cancel(self.ui.generation());
            }
            if let Some((directory, mode)) = self.ui.reload_webdav_after_settings() {
                self.request(runtime::Command::WebDav { directory, mode });
            }
            let _ = self.sync_remote_input();
        }
        consumed
    }
    fn handle_key(&mut self, code: i32, meta: i32) -> bool {
        self.cancel_pointer();
        if matches!(code, 4 | 97 | 111) {
            return self.navigate_back();
        }
        if code == 67 && self.ui.editing() {
            self.ui.erase_text();
            return true;
        }
        if code == 61 {
            self.show_controls();
            return self.ui.focus_next(meta & 1 != 0);
        }
        let code = match code {
            96 => 23,
            160 => 66,
            _ => code,
        };
        if matches!(code, 19..=23 | 66 | 82 | 85 | 86 | 89 | 90 | 126 | 127)
            || (code == 62 && !self.ui.editing())
        {
            let reveal_only = self.ui.page() == &Page::Player
                && !self.controls_visible()
                && matches!(code, 23 | 66 | 82);
            self.show_controls();
            if !reveal_only {
                if let Some(action) = self.ui.key(code) {
                    self.dispatch(action);
                }
            }
            return true;
        }
        if self.ui.editing() {
            if let Some(character) = crate::ui::keyboard_character(code, meta) {
                self.ui.type_text(character);
                return true;
            }
        }
        false
    }
    fn pointer_gesture(
        &mut self,
        gesture: crate::pointer::PointerGesture,
        confirming: bool,
    ) -> bool {
        use crate::pointer::PointerGesture;
        let viewport = self.viewport();
        if !matches!(
            gesture,
            PointerGesture::Tap { .. } | PointerGesture::Hover { .. }
        ) {
            self.tap_confirmation.cancel();
        }
        match gesture {
            PointerGesture::Back => self.navigate_back(),
            PointerGesture::Hover { x, y } => {
                // An idle cursor must not reveal hidden player controls or play.
                if self.ui.page() == &Page::Player && !self.controls_visible() {
                    return false;
                }
                self.ui.hover(x, y, viewport)
            }
            PointerGesture::Tap { start, end } | PointerGesture::DoubleTap { start, end } => {
                if !viewport.content.contains(start.0, start.1)
                    || !viewport.content.contains(end.0, end.1)
                    || self.ui.pointer_hit(start.0, start.1, viewport) != self.pointer_target
                    || self.ui.pointer_hit(end.0, end.1, viewport) != self.pointer_target
                {
                    return false;
                }
                if self.ui.page() == &Page::Player && self.video_visible {
                    let double = matches!(gesture, PointerGesture::DoubleTap { .. });
                    let on_control = self.controls_visible()
                        && self.ui.pointer_hit(start.0, start.1, viewport).is_some();
                    if double && !on_control {
                        self.show_controls();
                        self.media_action(MediaAction::Toggle);
                        return true;
                    }
                    if !confirming
                        && !double
                        && (!self.controls_visible()
                            || (self.ui.pointer_hit(start.0, start.1, viewport).is_none()
                                && !self.ui.pointer_on_seekbar(start, viewport)))
                    {
                        self.tap_confirmation.queue(
                            crate::pointer_tap::TapPoint { start, end },
                            self.ui.generation(),
                            std::time::Instant::now(),
                            self.pointer.double_tap_timeout(),
                        );
                        return false;
                    }
                    if self.controls_visible() {
                        if let Some(target) = self.ui.pointer_seek(start, end, viewport, 0) {
                            if self.ui.pointer_on_seekbar(start, viewport) {
                                self.show_controls();
                                self.media_action(MediaAction::SeekTo(
                                    (target.saturating_mul(1000)).min(i64::MAX as u64) as i64,
                                ));
                                return true;
                            }
                        }
                        if self.ui.pointer_hit(start.0, start.1, viewport).is_some() {
                            if let Some(action) = self.ui.pointer_click(start, end, viewport) {
                                self.show_controls();
                                self.dispatch(action);
                            }
                            return true;
                        }
                        self.controls_hidden = true;
                    } else {
                        self.show_controls();
                    }
                    return true;
                }
                if let Some(action) = self.ui.pointer_click(start, end, viewport) {
                    self.dispatch(action);
                    true
                } else {
                    false
                }
            }
            PointerGesture::LongPress { x, y } => {
                let start = (x, y);
                let end = (x, y);
                // Keep the target captured on pointer-down while clearing the
                // rest of the gesture state. `cancel_pointer` also clears
                // `pointer_target`, so comparing after it would reject every
                // long press and make history/favorites deletion unreachable
                // from touch and mouse input.
                let target = self.pointer_target;
                self.cancel_pointer();
                if self.ui.pointer_hit(start.0, start.1, viewport) != target {
                    return false;
                }
                if let Some(action) = self.ui.pointer_long_press(start, end, viewport) {
                    self.show_controls();
                    self.dispatch(action);
                    true
                } else {
                    false
                }
            }
            PointerGesture::Scroll {
                x,
                y,
                horizontal,
                vertical,
            } => self
                .ui
                .scroll_pointer((x, y), horizontal, vertical, viewport),
            PointerGesture::Drag {
                start,
                end,
                delta,
                horizontal,
                finished,
            } => {
                if self.ui.page() == &Page::Player && self.video_visible {
                    self.show_controls();
                    if horizontal {
                        let origin = *self
                            .pointer_seek_origin
                            .get_or_insert_with(|| self.ui.player_position_ms().unwrap_or(0));
                        self.pointer_seek_preview =
                            self.ui.pointer_seek(start, end, viewport, origin);
                        if finished {
                            if let Some(target) = self.pointer_seek_preview.take() {
                                self.media_action(MediaAction::SeekTo(
                                    target.saturating_mul(1000).min(i64::MAX as u64) as i64,
                                ));
                            }
                            self.pointer_seek_origin = None;
                        }
                    }
                    if !horizontal && delta.1 != 0.0 {
                        let midpoint = viewport.content.x + viewport.content.w * 0.5;
                        if let Some(clipboard) = &self.clipboard {
                            if start.0 < midpoint {
                                if let Some(percent) = clipboard
                                    .adjust_brightness(-delta.1 / viewport.content.h.max(1.0))
                                {
                                    self.ui.player_status(format!("亮度 {percent}%"));
                                }
                            } else if let Some(percent) =
                                clipboard.adjust_volume(-delta.1 / viewport.content.h.max(1.0))
                            {
                                self.ui.player_status(format!("音量 {percent}%"));
                            }
                        }
                    }
                    return true;
                }
                if self.ui.page() == &Page::Live && horizontal {
                    if finished && (end.0 - start.0).abs() >= 100.0 * viewport.scale() {
                        if let Some(action) = self.ui.live_pointer_fling(end.0 - start.0) {
                            self.dispatch(action);
                        }
                    }
                    return true;
                }
                let scale = viewport.scale();
                if scale <= 0.0 {
                    return false;
                }
                if finished {
                    self.pointer_inertia_anchor = end;
                    // Keep a bounded fraction of the final finger velocity.
                    // The timer applies this in design coordinates and decays
                    // it, avoiding an unbounded fling on noisy touch input.
                    self.pointer_inertia = (
                        (-delta.0 / scale).clamp(-180.0, 180.0) * 0.72,
                        (-delta.1 / scale).clamp(-180.0, 180.0) * 0.72,
                    );
                    if self.pointer_inertia.0.abs() > 2.0 || self.pointer_inertia.1.abs() > 2.0 {
                        self.timer(true);
                    }
                }
                self.pointer_scroll.0 -= delta.0 / scale;
                self.pointer_scroll.1 -= delta.1 / scale;
                // Convert finger movement into focus movement at a modest
                // design pixel cadence.  The old 120/50px thresholds made a
                // touch list feel stuck on high DPI phones because a whole
                // card had to be crossed before the next frame changed.
                // Keeping the remainder gives a stable, continuous drag
                // signal while DPAD navigation remains index based.
                let step = if horizontal { 64.0 } else { 28.0 };
                let offset = if horizontal {
                    &mut self.pointer_scroll.0
                } else {
                    &mut self.pointer_scroll.1
                };
                let steps = (*offset / step).trunc().clamp(-8.0, 8.0) as i32;
                *offset -= steps as f32 * step;
                let changed = self.ui.scroll_pointer(
                    start,
                    if horizontal { steps } else { 0 },
                    if horizontal { 0 } else { steps },
                    viewport,
                );
                if finished {
                    self.pointer_scroll = (0.0, 0.0);
                }
                changed
            }
        }
    }
    fn tick_pointer_inertia(&mut self) -> bool {
        let (vx, vy) = self.pointer_inertia;
        if vx.abs() <= 0.5 && vy.abs() <= 0.5 {
            self.pointer_inertia = (0.0, 0.0);
            if self.media.is_none() && self.retiring_media.is_none() {
                self.timer(false);
            }
            return false;
        }
        let viewport = self.viewport();
        // A timer tick is short, so use a small dead zone and preserve the
        // direction of a fling.  This avoids dropping the tail of a swipe
        // when the velocity is below one full card stride.
        let horizontal = if vx.abs() >= 14.0 {
            (vx / 64.0).round().clamp(-8.0, 8.0).max(vx.signum()) as i32
        } else {
            0
        };
        let vertical = if vy.abs() >= 10.0 {
            (vy / 28.0).round().clamp(-8.0, 8.0).max(vy.signum()) as i32
        } else {
            0
        };
        let changed = if horizontal != 0 || vertical != 0 {
            self.ui
                .scroll_pointer(self.pointer_inertia_anchor, horizontal, vertical, viewport)
        } else {
            false
        };
        self.pointer_inertia = (vx * 0.86, vy * 0.86);
        changed
    }
    fn timer(&self, enabled: bool) {
        let value = TimerSpec {
            interval: Timespec {
                seconds: 0,
                nanos: if enabled { 16_000_000 } else { 0 },
            },
            initial: Timespec {
                seconds: 0,
                nanos: if enabled { 16_000_000 } else { 0 },
            },
        };
        unsafe { timerfd_settime(self.timer_fd.as_raw_fd(), 0, &value, std::ptr::null_mut()) };
    }
    fn save_history(&mut self, force: bool) {
        if !force && self.history_saved_at.elapsed() < std::time::Duration::from_secs(10) {
            return;
        }
        let Some(record) = &mut self.history else {
            return;
        };
        if let Some(media) = &self.media {
            if let Ok(snapshot) = media.snapshot() {
                record.position_ms = (snapshot.position_us.max(0) as u64) / 1000;
            }
        }
        record.updated_at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        if let Some(runtime) = &self.runtime {
            if runtime
                .record_history(self.ui.generation(), record.clone())
                .is_ok()
            {
                self.history_saved_at = std::time::Instant::now();
            }
        }
    }
    fn prepare_player(&mut self, generation: u64, source: String, result: serde_json::Value) {
        if generation != self.ui.generation() {
            return;
        }
        let parse = result
            .get("parse")
            .and_then(|value| {
                value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
            })
            .unwrap_or(0);
        if parse != 0 {
            self.ui
                .error(generation, "该播放信息要求解析服务，不能伪装成直连视频");
            return;
        }
        let play_type = result
            .get("play_type")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if play_type == 13 {
            let host = result
                .get("remote_tvbox_host")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            if host.is_empty() {
                self.ui.error(generation, "附近 TVBox 尚未配置");
                return;
            }
            let headers = result
                .get("header")
                .or_else(|| result.get("headers"))
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            let Some(url) = result.get("url").and_then(serde_json::Value::as_str) else {
                self.ui.error(generation, "远程推送缺少媒体地址");
                return;
            };
            self.request(runtime::Command::RemotePush {
                host,
                url: url.to_owned(),
                headers,
            });
            self.ui.player_status("正在推送到附近 TVBox…".into());
            return;
        }
        if (10..=12).contains(&play_type) {
            let Some(url) = result.get("url").and_then(serde_json::Value::as_str) else {
                self.ui.error(generation, "外部播放器缺少媒体地址");
                return;
            };
            let title = result
                .get("title")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let subtitle = result
                .get("subtitle")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let headers = result
                .get("header")
                .or_else(|| result.get("headers"))
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            match self.clipboard.as_ref().map(|bridge| {
                bridge.launch_external_player(play_type, url, title, subtitle, &headers)
            }) {
                Some(Ok(true)) => {
                    self.ui.player_status("已调用外部播放器".into());
                    return;
                }
                Some(Ok(false)) => self.ui.error(generation, "外部播放器未安装或不可用"),
                Some(Err(error)) => self
                    .ui
                    .error(generation, format!("外部播放器启动失败: {error}")),
                None => self.ui.error(generation, "Android 外部播放器服务不可用"),
            };
            return;
        }
        self.current_play = Some((source.clone(), result.clone()));
        if source == "__live" {
            self.live_network_bytes = 0;
            self.live_network_sampled_at = std::time::Instant::now();
            self.live_network_speed.clear();
        }
        let seek_step_seconds = result
            .get("play_time_step")
            .and_then(serde_json::Value::as_u64)
            .filter(|value| (5..=600).contains(value))
            .unwrap_or(30);
        let seek_step_us = (seek_step_seconds as i64).saturating_mul(1_000_000);
        let mut controls: Vec<Item> = [
            // The legacy VodController exposes one stateful play_toggle chip.
            // Keep one focused action so touch and DPAD users see the same
            // control and the label can follow the current paused state.
            ("播放", MediaAction::Toggle),
            ("后退", MediaAction::SeekBy(-seek_step_us)),
            ("快进", MediaAction::SeekBy(seek_step_us)),
            ("跳到开头", MediaAction::SeekStart),
            ("跳到结尾", MediaAction::SeekEnd),
            ("速度 0.5x", MediaAction::SetSpeed(500)),
            ("速度 1x", MediaAction::SetSpeed(1000)),
            ("速度 1.5x", MediaAction::SetSpeed(1500)),
            ("速度 2x", MediaAction::SetSpeed(2000)),
            ("停止", MediaAction::Stop),
        ]
        .into_iter()
        .map(|(title, action)| Item {
            card: UiCard::glass(title, "").styled(crate::ui_scene::CardStyle::PlayerControl),
            action: Action::Media(action),
        })
        .collect();
        let play_title = result
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let play_video_id = result
            .get("video_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let play_flag = result
            .get("flag")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let play_index = result
            .get("play_index")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0);
        for (label, field) in [("上一集", "previous_id"), ("下一集", "next_id")] {
            if let Some(episode) = result.get(field).and_then(serde_json::Value::as_str) {
                controls.push(Item {
                    card: UiCard::glass(label, "")
                        .styled(crate::ui_scene::CardStyle::PlayerControl),
                    action: Action::Play {
                        source: source.clone(),
                        flag: play_flag.to_owned(),
                        id: episode.to_owned(),
                        video_id: play_video_id.to_owned(),
                        title: Arc::from(play_title),
                        play_index: if field == "previous_id" {
                            play_index.saturating_sub(1)
                        } else {
                            play_index.saturating_add(1)
                        },
                        previous_id: None,
                        next_id: None,
                    },
                });
            }
        }
        controls.extend([
            Item {
                card: UiCard::glass("外挂字幕", "输入字幕文件 URL")
                    .styled(crate::ui_scene::CardStyle::PlayerControl),
                action: if source == "__webdav" {
                    result
                        .get("url")
                        .and_then(serde_json::Value::as_str)
                        .and_then(crate::ui_webdav::parent_directory)
                        .map(Action::OpenDavSubtitles)
                        .unwrap_or(Action::Edit(crate::ui::InputKind::SubtitleUrl))
                } else {
                    Action::Edit(crate::ui::InputKind::SubtitleUrl)
                },
            },
            Item {
                card: UiCard::glass("搜索字幕", "按影片标题搜索 Assrt")
                    .styled(crate::ui_scene::CardStyle::PlayerControl),
                action: Action::EditText {
                    kind: crate::ui::InputKind::SubtitleSearch,
                    text: play_title.to_owned(),
                },
            },
            Item {
                card: UiCard::glass("字幕提前", "提前 500 ms")
                    .styled(crate::ui_scene::CardStyle::PlayerControl),
                action: Action::SubtitleOffset(-500),
            },
            Item {
                card: UiCard::glass("字幕延后", "延后 500 ms")
                    .styled(crate::ui_scene::CardStyle::PlayerControl),
                action: Action::SubtitleOffset(500),
            },
            Item {
                card: UiCard::glass("关闭字幕", "")
                    .styled(crate::ui_scene::CardStyle::PlayerControl),
                action: Action::SubtitleOff,
            },
        ]);
        self.cancel_pointer();
        self.show_controls();
        self.source_serial = self.source_serial.wrapping_add(1).max(1);
        self.subtitle = None;
        self.save_history(true);
        // Keep the legacy per-item player configuration in sync with the
        // selected render mode. Older records may contain either camelCase or
        // snake_case JSON, so update an object in place and preserve malformed
        // values verbatim for migration diagnostics.
        let inherited_player_cfg = result
            .get("playerCfg")
            .or_else(|| result.get("player_cfg"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                self.history
                    .as_ref()
                    .map(|record| record.player_cfg.clone())
            });
        let player_cfg = inherited_player_cfg
            .map(|value| {
                let render = result
                    .get("play_render")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(1);
                match serde_json::from_str::<serde_json::Value>(&value) {
                    Ok(serde_json::Value::Object(mut object)) => {
                        object.insert("pr".into(), serde_json::Value::from(render));
                        if let Some(scale) =
                            result.get("play_scale").and_then(serde_json::Value::as_u64)
                        {
                            object.insert("sc".into(), serde_json::Value::from(scale));
                        }
                        if let Some(track) = result
                            .get("audio_track")
                            .and_then(serde_json::Value::as_u64)
                        {
                            object.insert("at".into(), serde_json::Value::from(track));
                        }
                        if let Some(track) = result
                            .get("subtitle_track")
                            .and_then(serde_json::Value::as_u64)
                        {
                            object.insert("st".into(), serde_json::Value::from(track));
                        }
                        serde_json::Value::Object(object).to_string()
                    }
                    _ => value.to_owned(),
                }
            })
            .unwrap_or_else(|| {
                let render = result
                    .get("play_render")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(1);
                let mut object = serde_json::Map::new();
                object.insert("pr".into(), serde_json::Value::from(render));
                if let Some(scale) = result.get("play_scale").and_then(serde_json::Value::as_u64) {
                    object.insert("sc".into(), serde_json::Value::from(scale));
                }
                if let Some(track) = result
                    .get("audio_track")
                    .and_then(serde_json::Value::as_u64)
                {
                    object.insert("at".into(), serde_json::Value::from(track));
                }
                if let Some(track) = result
                    .get("subtitle_track")
                    .and_then(serde_json::Value::as_u64)
                {
                    object.insert("st".into(), serde_json::Value::from(track));
                }
                serde_json::Value::Object(object).to_string()
            });
        self.history = if !source.starts_with("__") {
            result
                .get("video_id")
                .and_then(serde_json::Value::as_str)
                .map(|id| tvbox_config::user_state::LibraryRecord {
                    source: source.clone(),
                    id: id.into(),
                    title: result
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .into(),
                    poster: String::new(),
                    position_ms: 0,
                    play_index: result
                        .get("playIndex")
                        .or_else(|| result.get("play_index"))
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0),
                    duration_ms: 0,
                    updated_at_ms: 0,
                    play_flag: result
                        .get("flag")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .chars()
                        .take(1024)
                        .collect(),
                    play_note: result
                        .get("playNote")
                        .or_else(|| result.get("play_note"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .chars()
                        .take(4096)
                        .collect(),
                    player_cfg: player_cfg.chars().take(8192).collect(),
                    reverse_sort: result
                        .get("reverseSort")
                        .or_else(|| result.get("reverse_sort"))
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                })
        } else {
            None
        };
        self.resume_position_us = result
            .get("resume_ms")
            .and_then(serde_json::Value::as_u64)
            .filter(|position| *position > 0)
            .map(|position| position.saturating_mul(1000).min(i64::MAX as u64) as i64);
        let is_live = source == "__live";
        if is_live {
            self.live_fallbacks = result
                .get("fallback_urls")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .skip(1)
                .map(str::to_owned)
                .collect();
            // Pop from the end while preserving the playlist's declared
            // order. A temporary vector keeps this valid on the Android
            // standard library where filtered iterators are not double ended.
            self.live_fallbacks.reverse();
            self.live_base = Some((generation, source.clone(), result.clone()));
        } else {
            self.live_fallbacks.clear();
            self.live_base = None;
        }
        let preview = self.preview_requested;
        self.preview_requested = false;
        let generation = if is_live || preview {
            self.ui.generation()
        } else {
            self.ui.open(Page::Player, "", controls)
        };
        self.ui.player_status("正在打开媒体…".into());
        if !is_live && !preview {
            unsafe { set_immersive_system_ui(self.activity, true) };
            let aspect_label = match result
                .get("play_scale")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
            {
                1 => "16:9",
                2 => "4:3",
                3 => "填充",
                4 => "原始",
                5 => "裁剪",
                _ => "默认",
            };
            self.ui.player_hud(crate::ui_scene::PlayerHud {
                episode_title: result
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .into(),
                speed_label: "x1".into(),
                aspect_label: aspect_label.into(),
                screen_display: result
                    .get("screen_display")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(8)
                    == 0,
                ..Default::default()
            });
        }
        self.video_visible = false;
        self.video_size = None;
        self.embedded_cues = 0;
        self.embedded_subtitle_enabled = true;
        self.subtitle = None;
        self.media_duration_us = None;
        self.subtitle_font_scale = result
            .get("subtitle_text_size")
            .and_then(serde_json::Value::as_u64)
            .map(|size| (size as f32 / 22.0).clamp(0.5, 3.0))
            .unwrap_or(1.0);
        self.subtitle_offset = result
            .get("subtitle_time_delay")
            .and_then(serde_json::Value::as_i64)
            .map(|delay| delay.clamp(-120_000, 120_000))
            .unwrap_or(0);
        self.aspect_mode = tvbox_player::aspect::AspectMode::from_index(
            result
                .get("play_scale")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        );
        if let Some(media) = self.media.take() {
            let _ = media.revoke_video_window();
            self.retiring_media = Some(media);
        }
        self.pending_player = Some((generation, source, result));
        self.timer(true);
        self.open_pending_player();
    }
    fn open_pending_player(&mut self) {
        if self.window.is_null() {
            return;
        }
        if self
            .retiring_media
            .as_ref()
            .is_some_and(|media| !media.is_video_window_released())
        {
            return;
        }
        self.retiring_media.take();
        let Some((generation, source, result)) = self.pending_player.take() else {
            return;
        };
        if generation != self.ui.generation() {
            return;
        }
        let Some(url) = result.get("url").and_then(serde_json::Value::as_str) else {
            self.ui.error(generation, "播放信息缺少 URL");
            return;
        };
        if let Err(error) = validate_special_playback_url(url) {
            self.ui.error(
                generation,
                format!("{} 播放暂不可用: {error}", classify_playback_url(url)),
            );
            if source == "__live" {
                self.retry_live(generation);
            }
            return;
        }
        let parsed = match url::Url::parse(url) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.ui.error(generation, "媒体 URL 无效");
                if source == "__live" {
                    self.retry_live(generation);
                }
                return;
            }
        };
        let window = match unsafe { VideoWindow::acquire(self.window) } {
            Ok(window) => window,
            Err(error) => {
                self.ui
                    .error(generation, format!("视频窗口不可用: {error:?}"));
                if source == "__live" {
                    self.retry_live(generation);
                }
                return;
            }
        };
        // Keep the user's crop/fill choice on the MediaCodec producer.  The
        // remaining aspect labels are rendered by the retained UI surface,
        // while mode 5 (crop) must also be applied to the codec scaling mode
        // or the setting would only change the HUD text.
        let play_scale = result
            .get("play_scale")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let video_scaling_mode = if matches!(play_scale, 3 | 5) { 2 } else { 1 };
        let video_track = result
            .get("video_track")
            .and_then(serde_json::Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .map(TrackSelection::Index)
            .unwrap_or(TrackSelection::Auto);
        let audio_track = result
            .get("audio_track")
            .and_then(serde_json::Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .map(TrackSelection::Index)
            .unwrap_or(TrackSelection::Auto);
        let subtitle_track = result
            .get("subtitle_track")
            .and_then(serde_json::Value::as_u64)
            .and_then(|index| usize::try_from(index).ok())
            .map(TrackSelection::Index)
            .unwrap_or(TrackSelection::Disabled);
        let downmix = result
            .get("downmix")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let passthrough_requested = result
            .get("audio_passthrough")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if passthrough_requested {
            self.ui
                .player_status("当前原生音频输出为 PCM，直通请求已回退".into());
        }
        let config = SessionConfig {
            autoplay: true,
            video: video_track,
            audio: audio_track,
            subtitle: subtitle_track,
            downmix,
            display_hdr_types: self.display_hdr_types,
            video_scaling_mode,
            ..SessionConfig::default()
        };
        let mut headers = Vec::new();
        if let Some(values) = result
            .get("header")
            .or_else(|| result.get("headers"))
            .and_then(serde_json::Value::as_object)
        {
            for (key, value) in values {
                if let Some(value) = value.as_str() {
                    headers.push((key.clone(), value.to_string()));
                }
            }
        }
        let path = parsed.path().to_ascii_lowercase();
        let demux = result
            .get("demux")
            .or_else(|| result.get("format"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_ascii_lowercase);
        // FFmpeg owns demuxing for adaptive playlists and transport protocols
        // that the bounded HTTP range source cannot represent. Keep ordinary
        // HTTP file playback on the range path so seek and cache behavior stay
        // unchanged, while accepting the transport schemes supported by the
        // bundled FFmpeg SDK.
        let use_ffmpeg = matches!(
            demux.as_deref(),
            Some(
                "hls"
                    | "dash"
                    | "mpegts"
                    | "rtsp"
                    | "rtmp"
                    | "srt"
                    | "udp"
                    | "tcp"
                    | "rtp"
                    | "ftp"
                    | "data"
            )
        ) || path.ends_with(".m3u8")
            || path.ends_with(".mpd")
            // Live playlists in the wild often omit the `.m3u8` suffix
            // (for example `/index` or `/live`).  The range reader cannot
            // demux those adaptive streams, while FFmpeg can inspect the
            // response and select HLS/MPEG-TS automatically.  Route every
            // live HTTP URL through the FFmpeg path so suffix-less channels
            // from the built-in IPTV feed remain playable.
            || source == "__live";
        let opened = match parsed.scheme() {
            "http" | "https" if use_ffmpeg => {
                PlaybackSession::open_ffmpeg(url.to_string(), headers, Some(window), config)
            }
            "http" | "https" => {
                let pool = tvbox_network::BufferPool::new(
                    tvbox_network::MAX_RANGE_POOL_BUFFERS,
                    tvbox_network::MAX_RANGE_BUFFER_BYTES,
                );
                PlaybackSession::open_http(
                    url.to_string(),
                    headers,
                    None,
                    pool,
                    Some(window),
                    config,
                )
            }
            "rtsp" | "rtsps" | "rtmp" | "rtmps" | "srt" | "udp" | "tcp" | "rtp" | "ftp"
            | "data" => {
                PlaybackSession::open_ffmpeg(url.to_string(), headers, Some(window), config)
            }
            "file" => match parsed.to_file_path() {
                Ok(path) => PlaybackSession::open_path(path, Some(window), config),
                Err(_) => {
                    self.ui.error(generation, "本地媒体路径无效");
                    if source == "__live" {
                        self.retry_live(generation);
                    }
                    return;
                }
            },
            _ => {
                self.ui.error(generation, "该协议尚未接入原生播放源");
                if source == "__live" {
                    self.retry_live(generation);
                }
                return;
            }
        };
        match opened {
            Ok(media) => {
                self.media = Some(media);
                if !source.starts_with("__") && source != "push_agent" {
                    self.active_source = Some(source);
                }
                self.media_status = "准备中".into();
            }
            Err(error) => {
                self.ui
                    .error(generation, format!("打开媒体失败: {error:?}"));
                self.timer(false);
                if source == "__live" {
                    self.retry_live(generation);
                }
            }
        }
    }
    fn retry_live(&mut self, generation: u64) {
        let Some(url) = self.live_fallbacks.pop() else {
            self.live_base = None;
            return;
        };
        let Some((base_generation, source, mut result)) = self.live_base.clone() else {
            return;
        };
        if base_generation != generation {
            return;
        }
        result["url"] = serde_json::Value::String(url);
        let mut fallback_urls = Vec::with_capacity(self.live_fallbacks.len() + 1);
        fallback_urls.push(result["url"].clone());
        fallback_urls.extend(
            self.live_fallbacks
                .iter()
                .cloned()
                .map(serde_json::Value::String),
        );
        result["fallback_urls"] = serde_json::Value::Array(fallback_urls);
        self.prepare_player(generation, source, result);
    }
    fn media_action(&mut self, action: MediaAction) {
        let Some(media) = &self.media else {
            return;
        };
        let command = match action {
            MediaAction::Pause => SessionCommand::Pause,
            MediaAction::Resume => SessionCommand::Resume,
            MediaAction::Toggle => {
                let Ok(snapshot) = media.snapshot() else {
                    return;
                };
                if snapshot.state == tvbox_player::session::SessionState::Paused {
                    SessionCommand::Resume
                } else if snapshot.state == tvbox_player::session::SessionState::Playing {
                    SessionCommand::Pause
                } else {
                    return;
                }
            }
            MediaAction::SeekTo(position_us) => {
                self.video_visible = false;
                SessionCommand::Seek {
                    position_us: position_us.max(0),
                }
            }
            MediaAction::SeekBy(delta) => {
                let Ok(snapshot) = media.snapshot() else {
                    return;
                };
                self.video_visible = false;
                SessionCommand::Seek {
                    position_us: snapshot.position_us.saturating_add(delta).max(0),
                }
            }
            MediaAction::SeekStart => {
                self.video_visible = false;
                SessionCommand::Seek { position_us: 0 }
            }
            MediaAction::SeekEnd => {
                let Some(duration_us) = self.media_duration_us else {
                    self.ui.player_status("媒体时长未知，无法跳到结尾".into());
                    return;
                };
                self.video_visible = false;
                // Keep 250 ms before EOS so the decoder can present the final
                // frame instead of immediately transitioning to Released.
                SessionCommand::Seek {
                    position_us: duration_us.saturating_sub(250_000).max(0),
                }
            }
            MediaAction::SetSpeed(speed_milli) => SessionCommand::SetSpeed(speed_milli),
            MediaAction::Stop => SessionCommand::Release,
        };
        if let Err(error) = media.command(command) {
            self.ui.player_status(format!("播放命令失败: {error:?}"));
        } else if let MediaAction::SetSpeed(speed_milli) = action {
            self.ui.player_speed(speed_milli);
            if let Some((_, result)) = &mut self.current_play {
                result["speed_milli"] = serde_json::Value::from(speed_milli);
            }
            let mut save_speed = false;
            {
                if let Some(record) = &mut self.history {
                    let mut config = serde_json::from_str::<serde_json::Value>(&record.player_cfg)
                        .ok()
                        .filter(|value| value.is_object())
                        .unwrap_or_else(|| serde_json::json!({}));
                    if let Some(object) = config.as_object_mut() {
                        object.insert("sp".into(), serde_json::Value::from(speed_milli));
                        record.player_cfg = config.to_string();
                        save_speed = true;
                    }
                }
            }
            if save_speed {
                self.save_history(true);
            }
        }
    }
    fn select_track(&mut self, kind: tvbox_player::session::TrackKind, index: usize) {
        if !matches!(
            kind,
            tvbox_player::session::TrackKind::Audio | tvbox_player::session::TrackKind::Subtitle
        ) {
            return;
        }
        let Some((source, mut result)) = self.current_play.clone() else {
            self.ui.player_status("当前播放没有可切换的轨道".into());
            return;
        };
        let key = match kind {
            tvbox_player::session::TrackKind::Audio => "audio_track",
            tvbox_player::session::TrackKind::Subtitle => "subtitle_track",
            _ => return,
        };
        // Track changes reopen the demuxer. Carry the current playback clock
        // into the replacement session so selecting a track never jumps back
        // to the beginning of a long program.
        if let Some(position_us) = self
            .media
            .as_ref()
            .and_then(|media| media.snapshot().ok())
            .map(|snapshot| snapshot.position_us.max(0))
        {
            result["resume_ms"] = serde_json::Value::from((position_us / 1_000) as u64);
        }
        result[key] = serde_json::Value::from(index as u64);
        // Reopening the same source applies the new decoder selection on the
        // demux worker. The old session is revoked before the replacement is
        // opened, so no two audio/video producers overlap.
        self.prepare_player(self.ui.generation(), source, result);
    }
    fn poll_media(&mut self) -> bool {
        self.open_pending_player();
        let mut changed = self.ui.tick_live_osd(std::time::Instant::now());
        let draw_hud =
            !self.video_visible || self.ui.page() != &Page::Player || self.controls_visible();
        changed |= self.ui.page() == &Page::Player && draw_hud != self.painted_controls.get();
        if let Some(point) = self
            .tap_confirmation
            .take_ready(self.ui.generation(), std::time::Instant::now())
        {
            changed |= self.pointer_gesture(
                crate::pointer::PointerGesture::Tap {
                    start: point.start,
                    end: point.end,
                },
                true,
            );
        }
        let mut retry_live = false;
        if let Some(media) = &self.media {
            let current_generation = media.snapshot().ok().map(|snapshot| snapshot.generation);
            while let Some(event) = media.try_event() {
                let event_generation = match &event {
                    SessionEvent::StateChanged { generation, .. }
                    | SessionEvent::SeekCompleted { generation, .. }
                    | SessionEvent::HdrResetRequested { generation, .. }
                    | SessionEvent::Hdr { generation, .. }
                    | SessionEvent::VideoRendered { generation, .. }
                    | SessionEvent::EmbeddedTracks { generation, .. } => Some(*generation),
                    _ => None,
                };
                if event_generation.is_some() && event_generation != current_generation {
                    continue;
                }
                match event {
                    SessionEvent::Prepared { video, audio } => {
                        self.video_size = video
                            .as_ref()
                            .and_then(|track| track.width.zip(track.height));
                        // Keep the primary UI surface full size. The producer
                        // geometry hint is applied only after the codec knows
                        // the source dimensions, and failures are tolerated on
                        // devices that disallow a live buffer resize.
                        if let Some((source_width, source_height)) = self.video_size {
                            if let Some(control) = media.video_window_control() {
                                let measured = self.measured_video_rect();
                                let (width, height) = measured
                                    .map(|rect| (rect.w.max(1.0) as u32, rect.h.max(1.0) as u32))
                                    .unwrap_or((source_width, source_height));
                                let _ = control.set_buffers_geometry(width, height);
                            }
                        }
                        let duration_ms = video
                            .as_ref()
                            .and_then(|track| track.duration_us)
                            .or_else(|| audio.as_ref().and_then(|track| track.duration_us))
                            .unwrap_or(0)
                            .max(0) as u64
                            / 1000;
                        self.media_duration_us = video
                            .as_ref()
                            .and_then(|track| track.duration_us)
                            .or_else(|| audio.as_ref().and_then(|track| track.duration_us))
                            .filter(|duration| *duration >= 0);
                        let resolution = video
                            .as_ref()
                            .and_then(|track| track.width.zip(track.height))
                            .map(|(w, h)| format!("{w} × {h}"))
                            .unwrap_or_default();
                        self.ui.player_prepared(duration_ms, resolution);
                        if let Some(record) = &mut self.history {
                            record.duration_ms = duration_ms;
                        }
                        if let Some(position_us) = self.resume_position_us.take() {
                            let _ = media.command(SessionCommand::Seek { position_us });
                        }
                        if let Some(speed) = self
                            .current_play
                            .as_ref()
                            .and_then(|(_, result)| {
                                result
                                    .get("speed_milli")
                                    .or_else(|| result.get("playerCfg"))
                                    .or_else(|| result.get("player_cfg"))
                            })
                            .and_then(|value| {
                                value.as_u64().or_else(|| {
                                    value.as_str().and_then(|text| {
                                        serde_json::from_str::<serde_json::Value>(text)
                                            .ok()
                                            .and_then(|object| {
                                                object.get("sp").and_then(serde_json::Value::as_u64)
                                            })
                                    })
                                })
                            })
                            .and_then(|speed| u32::try_from(speed).ok())
                            .filter(|speed| (250..=4000).contains(speed))
                        {
                            let _ = media.command(SessionCommand::SetSpeed(speed));
                            self.ui.player_speed(speed);
                        }
                        changed = true;
                    }
                    SessionEvent::EmbeddedTracks { generation, tracks } => {
                        changed |= self.ui.append_player_tracks(generation, &tracks);
                    }
                    SessionEvent::EmbeddedSubtitle {
                        generation,
                        track: _,
                        pts_us,
                        duration_us,
                        text,
                    } => {
                        if generation != self.ui.generation() || !self.embedded_subtitle_enabled {
                            continue;
                        }
                        let start = (pts_us.max(0) / 1000) as u64;
                        let end = start.saturating_add((duration_us.max(1_000) / 1000) as u64);
                        if self.embedded_cues < 4096 && text.len() <= 4096 {
                            if self.subtitle.is_none() {
                                self.subtitle = crate::subtitle::Track::empty_text()
                                    .ok()
                                    .map(crate::subtitle::SubtitleHandle::new);
                            }
                            if self.subtitle.as_ref().is_some_and(|track| {
                                track.append_text_cue(start, end, &text).is_ok()
                            }) {
                                self.embedded_cues += 1;
                                self.subtitle_serial = self.subtitle_serial.wrapping_add(1).max(1);
                                changed = true;
                            }
                        }
                    }
                    SessionEvent::StateChanged { state, .. } => {
                        self.media_status = format!("{state:?}");
                        changed = true;
                    }
                    SessionEvent::VideoRendered { .. } => {
                        self.ui.live_snapshot(false);
                        if !self.video_visible {
                            self.video_visible = true;
                            changed = true;
                        }
                    }
                    SessionEvent::Hdr { decision, .. } => {
                        self.media_status = decision
                            .map(|decision| format!("{:?}", decision.mode))
                            .unwrap_or_else(|| "SDR / 检测中".into());
                        self.ui.player_hdr(self.media_status.clone());
                        changed = true;
                    }
                    SessionEvent::Error(error) => {
                        self.ui.live_snapshot(false);
                        self.video_visible = false;
                        self.media_status = format!("播放失败: {error:?}");
                        retry_live = self.live_base.is_some();
                        changed = true;
                    }
                    SessionEvent::Released => {
                        self.video_visible = false;
                        changed = true;
                    }
                    _ => {}
                }
            }
            if let Ok(snapshot) = media.snapshot() {
                let hud_changed = self.ui.player_snapshot(
                    snapshot.position_us.max(0) as u64 / 1000,
                    snapshot.state == tvbox_player::session::SessionState::Paused,
                );
                if self.ui.page() == &Page::Live {
                    let now = std::time::Instant::now();
                    let elapsed_ms = now
                        .saturating_duration_since(self.live_network_sampled_at)
                        .as_millis()
                        .min(u64::MAX as u128) as u64;
                    if elapsed_ms >= 500 {
                        let bytes = media.network_bytes();
                        let delta = bytes.saturating_sub(self.live_network_bytes);
                        let mut rate = crate::live::ByteRate::new();
                        let bytes_per_second = rate.sample(delta, elapsed_ms);
                        self.live_network_bytes = bytes;
                        self.live_network_sampled_at = now;
                        self.live_network_speed = crate::live::ByteRate::format(bytes_per_second);
                    }
                }
                // Keep the clock in Rust for history/seeks, but do not paint an
                // unchanged transparent UI four times a second under 4K video.
                changed |= hud_changed && draw_hud;
            }
            changed |= self.subtitle.is_some() && self.video_visible;
            if media.is_released() {
                self.media.take();
                self.video_visible = false;
            }
        }
        if retry_live {
            self.retry_live(self.ui.generation());
            changed = true;
        }
        self.save_history(false);
        if self.media.is_none() && self.retiring_media.is_none() && self.pending_player.is_none() {
            self.timer(false);
        }
        changed
    }
    fn stop_media_for_window(&mut self) {
        self.cancel_pointer();
        self.save_history(true);
        self.pending_player = None;
        self.current_play = None;
        self.video_visible = false;
        self.video_size = None;
        self.embedded_cues = 0;
        self.timer(false);
        for media in [&self.media, &self.retiring_media].into_iter().flatten() {
            let _ = media.revoke_video_window();
            // A false timed wait is never mistaken for acknowledgement. Surface
            // destruction must retain its consumer until all native use ends.
            while !media.is_video_window_released() {
                media.wait_video_window_released(std::time::Duration::from_millis(100));
            }
        }
        self.media.take();
        self.retiring_media.take();
    }
    fn request(&mut self, command: runtime::Command) {
        let generation = self.ui.pending("正在加载…");
        match self
            .runtime
            .as_ref()
            .map(|runtime| runtime.submit(generation, command))
        {
            Some(Ok(())) => {}
            Some(Err(_)) => {
                self.ui.error(generation, "任务队列忙，请稍后重试");
            }
            None => {
                self.ui.error(generation, "原生服务未启动");
            }
        }
    }
    fn request_auxiliary(&mut self, command: runtime::Command) {
        let generation = self.ui.generation();
        if let Some(runtime) = self.runtime.as_ref() {
            if runtime.submit_auxiliary(generation, command).is_err() {
                self.ui.player_status("EPG 加载任务排队失败".into());
            }
        }
    }
    fn push_clipboard(&mut self) {
        if self.ui.page() != &Page::Push {
            return;
        }
        let Some(clipboard) = &self.clipboard else {
            self.ui.error(self.ui.generation(), "剪贴板不可用");
            return;
        };
        let Some(url) = clipboard.read_text() else {
            self.ui.error(self.ui.generation(), "剪贴板没有可播放地址");
            return;
        };
        let scheme = classify_playback_url(&url);
        if matches!(
            scheme,
            crate::play_resolver::PlaybackScheme::Thunder
                | crate::play_resolver::PlaybackScheme::Magnet
                | crate::play_resolver::PlaybackScheme::Torrent
                | crate::play_resolver::PlaybackScheme::Ed2k
        ) {
            self.request(runtime::Command::SpecialPlayback {
                source: "push_agent".into(),
                url,
                title: "剪贴板推送".into(),
            });
            return;
        }
        self.prepare_player(
            self.ui.generation(),
            "push_agent".into(),
            serde_json::json!({"url": url, "parse": 0, "title": "剪贴板推送"}),
        );
    }
    fn dispatch(&mut self, action: Action) {
        self.tap_confirmation.cancel();
        self.show_controls();
        match action {
            Action::Back => {
                self.navigate_back();
            }
            Action::PushClipboard => self.push_clipboard(),
            Action::Clear => self.ui.clear_text(),
            Action::HomeTab(index) => {
                if let Some(action) = self.ui.select_home_tab(index) {
                    self.dispatch(action);
                }
            }
            Action::SelectFlag(index) => self.ui.select_flag(index),
            Action::ReverseEpisodes => self.ui.reverse_episodes(),
            Action::EpisodeRange(index) => self.ui.episode_range(index),
            Action::Description(body) => self.ui.description("简介", body),
            Action::SearchSources => {
                self.ui.open(Page::SearchSources, "指定搜索源", Vec::new());
                self.request(runtime::Command::SearchSources);
            }
            Action::ToggleSearchSource(source) => {
                self.request(runtime::Command::ToggleSearchSource(source))
            }
            Action::RemoteSearch => {
                self.request(runtime::Command::RemoteDiscover);
            }
            Action::LiveGroup(index) => {
                self.ui.live_group(index);
                self.request(runtime::Command::LiveGroupIndex(index));
            }
            Action::LiveSetting { key, value } => {
                self.request(runtime::Command::LiveSetting { key, value });
            }
            Action::LiveChannel { channel, number } => {
                if channel
                    .password
                    .as_deref()
                    .is_some_and(|password| !password.is_empty())
                {
                    self.pending_live_channel = Some((channel, number));
                    self.open_input(crate::ui::InputKind::LivePassword);
                    return;
                }
                self.ui.select_live_channel(&channel, number);
                self.request_auxiliary(runtime::Command::LiveEpg {
                    channel_name: channel.name.clone(),
                    group: channel.group.clone(),
                    epg_id: channel.epg_id.clone(),
                });
                if let Some(url) = channel.urls.first() {
                    self.prepare_player(
                        self.ui.generation(),
                        "__live".into(),
                        serde_json::json!({
                        "url":url,"parse":0,"title":channel.name,"channel_number":number,
                        "fallback_urls": channel.urls,"play_type": self.live_player_type}),
                    );
                }
            }
            Action::SubtitleUrl(url) => self.request(runtime::Command::Subtitle {
                url,
                headers: serde_json::json!({}),
            }),
            Action::SubtitleSearch(query) => {
                self.request(runtime::Command::SubtitleSearch { query, page: 1 })
            }
            Action::SubtitleSearchDetail(url) => {
                self.request(runtime::Command::SubtitleSearchDetail { url })
            }
            Action::SubtitleOffset(delta) => {
                self.subtitle_offset = self.subtitle_offset.saturating_add(delta);
            }
            Action::SubtitleOff => {
                self.ui.subtitle_label("关闭");
                self.embedded_subtitle_enabled = false;
                self.subtitle = None;
                self.subtitle_serial = self.subtitle_serial.wrapping_add(1).max(1);
            }
            Action::Media(action) => self.media_action(action),
            Action::LiveTimeshift(offset_seconds) => {
                let Some((source, mut result)) = self.current_play.clone() else {
                    self.ui.player_status("当前没有可时移的直播流".into());
                    return;
                };
                if source != "__live" {
                    self.ui.player_status("当前媒体不是直播流".into());
                    return;
                }
                let Some(url) = result.get("url").and_then(serde_json::Value::as_str) else {
                    self.ui.player_status("直播地址不可用，无法时移".into());
                    return;
                };
                match crate::live::with_timeshift(url, offset_seconds) {
                    Ok(url) => {
                        result["url"] = serde_json::Value::String(url);
                        if let Some(object) = result.as_object_mut() {
                            object.remove("fallback_urls");
                        }
                        self.prepare_player(self.ui.generation(), source, result);
                        self.ui
                            .player_status(format!("直播时移 {offset_seconds:+} 秒"));
                    }
                    Err(_) => self.ui.player_status("直播时移范围无效".into()),
                }
            }
            Action::SelectTrack { kind, index } => self.select_track(kind, index),
            Action::Edit(kind) => self.open_input(kind),
            Action::EditText { kind, text } => self.open_input_with_text(kind, text),
            Action::LoadForm {
                kind,
                active,
                value,
            } => {
                self.clear_active_input();
                self.request(runtime::Command::Form {
                    kind,
                    active,
                    value,
                });
            }
            Action::AddressHistory(kind) => {
                self.clear_active_input();
                self.ui.end_form_input();
                self.request(runtime::Command::AddressHistory { kind });
            }
            Action::SelectAddressHistory(index) => {
                if let Some(action) = self.ui.select_address_history(index) {
                    self.dispatch(action);
                }
            }
            Action::DeleteAddressHistory(index) => {
                if let Some(action) = self.ui.delete_address_history(index) {
                    self.dispatch(action);
                }
            }
            Action::ApplyLiveHistory(value) => {
                self.request(runtime::Command::ApplyLiveHistory(value))
            }
            Action::RemoveAddressHistory {
                kind,
                value,
                protected,
            } => {
                self.request(runtime::Command::RemoveAddressHistory {
                    kind,
                    value,
                    protected,
                });
            }
            Action::OpenForm(config) => {
                self.clear_active_input();
                if !self.ui.open_form(config) {
                    self.ui.error(self.ui.generation(), "表单内容无效");
                }
            }
            Action::EditFormField(index) => {
                self.ui.edit_form_field(index);
            }
            Action::ConfirmFormField(index) => {
                if let Some(action) = self.ui.confirm_form_field(index) {
                    self.dispatch(action);
                }
            }
            Action::CommitForm => {
                if let Some(action) = self.ui.commit_form() {
                    self.dispatch(action);
                }
            }
            Action::EndFormInput => {
                self.ui.end_form_input();
            }
            Action::Configure {
                subscription_url,
                live_url,
            } => {
                self.clear_active_input();
                self.request(runtime::Command::Configure {
                    subscription_url,
                    live_url,
                });
            }
            Action::WebDavConfigure {
                base,
                username,
                password,
            } => {
                self.request(runtime::Command::WebDavConfigure {
                    base,
                    username,
                    password,
                });
            }
            Action::Type(character) => self.ui.type_text(character),
            Action::Erase => self.ui.erase_text(),
            Action::Commit => {
                let action = self.ui.commit_text();
                self.clear_active_input();
                if let Some(action) = action {
                    self.dispatch(action);
                }
            }
            Action::Subscription(url) => self.request(runtime::Command::Subscription { url }),
            Action::LiveUrl(url) => {
                self.clear_active_input();
                self.ui.open(Page::Live, "直播频道", Vec::new());
                self.request(runtime::Command::LiveUrl(url));
            }
            Action::LivePassword(password) => {
                let Some((channel, number)) = self.pending_live_channel.take() else {
                    return;
                };
                if channel.password.as_deref() != Some(password.trim()) {
                    self.ui.error(self.ui.generation(), "直播密码错误");
                    return;
                }
                self.ui.select_live_channel(&channel, number);
                self.request_auxiliary(runtime::Command::LiveEpg {
                    channel_name: channel.name.clone(),
                    group: channel.group.clone(),
                    epg_id: channel.epg_id.clone(),
                });
                if let Some(url) = channel.urls.first() {
                    self.prepare_player(
                        self.ui.generation(),
                        "__live".into(),
                        serde_json::json!({
                            "url": url,
                            "parse": 0,
                            "title": channel.name,
                            "channel_number": number,
                            "fallback_urls": channel.urls,
                            "play_type": self.live_player_type,
                        }),
                    );
                }
            }
            Action::WebDavSetting { field, value } => {
                self.request(runtime::Command::WebDavSetting { field, value })
            }
            Action::Open(page) => {
                self.clear_active_input();
                if page == Page::Push {
                    let (address, code) = self.management.credentials();
                    let payload = address.map(|a| format!("http://{a}/push.html"));
                    let body = payload
                        .as_deref()
                        .map(|url| {
                            format!(
                                "同一局域网打开 {url}\n访问码: {code}\n输入视频地址并推送到电视。"
                            )
                        })
                        .unwrap_or_else(|| "本地推送服务不可用".into());
                    let qr = payload
                        .as_deref()
                        .and_then(|url| self.qr_cache.get_or_encode(url).ok());
                    self.ui.open(
                        Page::Push,
                        "推送",
                        vec![
                            Item {
                                card: UiCard::glass("推送剪贴板内容", ""),
                                action: Action::PushClipboard,
                            },
                            Item {
                                card: UiCard::glass("关闭", ""),
                                action: Action::Back,
                            },
                        ],
                    );
                    self.ui.set_dialog_with_image(body, qr);
                    return;
                }
                if page == Page::WebDav {
                    if self
                        .ui
                        .open_webdav(crate::ui_webdav::DavMode::Browser, String::new())
                    {
                        self.request(runtime::Command::WebDav {
                            directory: String::new(),
                            mode: crate::ui_webdav::DavMode::Browser,
                        });
                    }
                    return;
                }
                let command = match page {
                    Page::Search => {
                        self.open_input(crate::ui::InputKind::Search);
                        self.request(runtime::Command::SearchHistory);
                        return;
                    }
                    Page::Live => Some(runtime::Command::Live),
                    Page::Sources => Some(runtime::Command::Sources),
                    Page::Catalog => self
                        .active_source
                        .clone()
                        .map(|source| runtime::Command::Home { source })
                        .or(Some(runtime::Command::Sources)),
                    Page::History => Some(runtime::Command::Library { favorites: false }),
                    Page::Favorites => Some(runtime::Command::Library { favorites: true }),
                    Page::Settings => Some(runtime::Command::Settings),
                    _ => None,
                };
                let title = match page {
                    Page::Live => "直播频道",
                    Page::Sources => "订阅与来源",
                    Page::History => "观看历史",
                    Page::Favorites => "收藏",
                    Page::Settings => "设置",
                    Page::Catalog => "影视目录",
                    _ => "影视仓",
                };
                self.ui.open(page, title, Vec::new());
                if let Some(command) = command {
                    self.request(command);
                } else {
                    self.ui
                        .error(self.ui.generation(), "该页面的数据入口仍需接入");
                }
            }
            Action::LoadHome(source) => {
                self.active_source = Some(source.clone());
                self.ui.return_home();
                self.request(runtime::Command::Home { source });
            }
            Action::Category {
                source,
                id,
                page,
                filters,
            } => {
                if self.ui.page() != &Page::Home {
                    self.ui.open(Page::Catalog, "影视目录", Vec::new());
                }
                self.request(runtime::Command::Catalog {
                    source,
                    id,
                    page,
                    filters,
                });
            }
            Action::Detail { source, id } => {
                self.ui.open(Page::Detail, "播放列表", Vec::new());
                self.request(runtime::Command::Detail { source, id });
            }
            Action::Play {
                source,
                flag,
                id,
                video_id,
                title,
                play_index,
                previous_id,
                next_id,
            } => {
                if source == "__live" {
                    // Left/right line switching is already resolved by the UI
                    // controller. Do not send this synthetic live action back
                    // through the VOD source resolver.
                    let mut fallback_urls = vec![id.clone()];
                    fallback_urls.extend(
                        self.ui
                            .current_live_urls()
                            .into_iter()
                            .filter(|url| url != &id),
                    );
                    self.prepare_player(
                        self.ui.generation(),
                        "__live".into(),
                        serde_json::json!({
                            "url": id.clone(),
                            "parse": 0,
                            "title": title.to_string(),
                            "fallback_urls": fallback_urls,
                            "play_type": self.live_player_type,
                        }),
                    );
                    return;
                }
                let play_index = self.ui.play_index_for_action(play_index);
                if self.ui.page() == &Page::Detail {
                    self.preview_requested = true;
                }
                self.request(runtime::Command::Play {
                    source,
                    flag,
                    id,
                    video_id,
                    title: title.to_string(),
                    play_index,
                    previous_id,
                    next_id,
                });
            }
            Action::BrowseDav(directory) => {
                if let Some((directory, mode)) = self.ui.browse_webdav(directory) {
                    self.request(runtime::Command::WebDav { directory, mode });
                }
            }
            Action::DavRefresh => {
                if let Some((directory, mode)) = self.ui.refresh_webdav() {
                    self.request(runtime::Command::WebDav { directory, mode });
                }
            }
            Action::SelectDavEntry(index) => {
                if let Some(action) = self.ui.select_webdav_entry(index) {
                    self.dispatch(action);
                }
            }
            Action::DavSelect { listing, index } => {
                self.request(runtime::Command::DavSelect { listing, index });
            }
            Action::OpenDavSubtitles(directory) => {
                self.clear_active_input();
                let mode = crate::ui_webdav::DavMode::SubtitlePicker;
                if self.ui.open_webdav(mode, directory.clone()) {
                    self.request(runtime::Command::WebDav { directory, mode });
                }
            }
            Action::DavMedia { url, title } => {
                self.request(runtime::Command::DavMedia { url, title })
            }
            Action::Search(keyword) => {
                self.ui.begin_search(&keyword);
                self.request(runtime::Command::SearchAll { keyword });
            }
            Action::Setting { key, value } => {
                if key == "wallpaper_refresh" {
                    if let Some(url) = self.ui.wallpaper_url().map(str::to_owned) {
                        if let Some(posters) = &self.posters {
                            posters.invalidate(&url);
                        }
                    }
                    self.request(runtime::Command::Settings);
                    return;
                }
                self.request(runtime::Command::Setting { key, value })
            }
            Action::SettingCategory(category) => {
                if self.ui.select_setting_category(category) {
                    self.redraw(false);
                }
            }
            Action::Refresh => {
                if self.ui.page() == &Page::Search {
                    let keyword = self.ui.search_keyword().unwrap_or("").to_owned();
                    if keyword.is_empty() {
                        self.request(runtime::Command::SearchHistory);
                    } else {
                        self.request(runtime::Command::SearchAll { keyword });
                    }
                } else if let Some(source) = self.active_source.clone() {
                    self.request(runtime::Command::Home { source });
                }
            }
            Action::Favorite {
                source,
                id,
                title,
                poster,
            } => self.request(runtime::Command::Favorite {
                source,
                id,
                title,
                poster,
            }),
            Action::RemoveLibrary {
                favorites,
                source,
                id,
            } => self.request(runtime::Command::RemoveLibrary {
                favorites,
                source,
                id,
            }),
            Action::ClearLibrary { favorites } => {
                self.request(runtime::Command::ClearLibrary { favorites });
            }
            Action::ToggleLibraryDelete { favorites } => {
                self.ui.toggle_library_delete(favorites);
                self.redraw(false);
            }
        }
        let _ = self.sync_remote_input();
    }
    fn services(&mut self) -> bool {
        let mut changed = false;
        while let Some(action) = self.management.try_action() {
            use crate::management::RemoteAction;
            match action {
                RemoteAction::Subscription(url) => {
                    self.ui.open(Page::Sources, "订阅与来源", Vec::new());
                    self.request(runtime::Command::Subscription { url });
                }
                RemoteAction::LiveUrl(url) => {
                    self.ui.open(Page::Live, "直播频道", Vec::new());
                    self.request(runtime::Command::LiveUrl(url));
                }
                RemoteAction::Configure {
                    subscription_url,
                    live_url,
                } => {
                    self.clear_active_input();
                    let page = if subscription_url.is_some() {
                        Page::Sources
                    } else {
                        Page::Settings
                    };
                    self.ui.open(page, "配置", Vec::new());
                    self.request(runtime::Command::Configure {
                        subscription_url,
                        live_url,
                    });
                }
                RemoteAction::Search(keyword) => self.dispatch(Action::Search(keyword)),
                RemoteAction::Push { url, headers } => self.prepare_player(
                    self.ui.generation(),
                    "__push".into(),
                    serde_json::json!({"url":url,"headers":headers,"parse":0}),
                ),
                RemoteAction::Key(code) => {
                    self.handle_key(code, 0);
                }
                RemoteAction::Media(action) => {
                    self.show_controls();
                    self.media_action(action);
                }
                RemoteAction::Open(page) => self.dispatch(Action::Open(page)),
            }
            changed = true;
        }
        loop {
            let event = self.runtime.as_ref().and_then(runtime::Runtime::try_event);
            let Some(event) = event else { break };
            if event.generation() != self.ui.generation() {
                continue;
            }
            match event {
                runtime::Event::WebDav {
                    generation,
                    listing,
                } => {
                    changed |= self.ui.show_webdav(generation, listing);
                }
                runtime::Event::DavPlayback {
                    generation,
                    result,
                    subtitle,
                    message,
                } => {
                    if self.ui.webdav_playback_ready(generation, String::new()) {
                        self.prepare_player(generation, "__webdav".into(), result);
                        self.subtitle = subtitle;
                        self.subtitle_serial = self.subtitle_serial.wrapping_add(1).max(1);
                        if self.subtitle.is_some() {
                            self.ui.subtitle_label("同名字幕");
                        }
                        if !message.is_empty() {
                            self.ui.error(self.ui.generation(), message);
                        }
                        changed = true;
                    }
                }
                runtime::Event::DavSubtitle {
                    generation,
                    track,
                    label,
                } => {
                    if self.ui.complete_webdav_subtitle(generation) {
                        self.embedded_subtitle_enabled = false;
                        self.subtitle = Some(track);
                        self.subtitle_serial = self.subtitle_serial.wrapping_add(1).max(1);
                        self.ui.subtitle_label(&label);
                        changed = true;
                    }
                }
                runtime::Event::AddressHistory { generation, config } => {
                    self.clear_active_input();
                    changed |= self.ui.show_address_history(generation, config);
                }
                runtime::Event::LiveHistoryApplied { generation, value } => {
                    changed |= self.ui.live_history_applied(generation, value);
                }
                runtime::Event::Form { generation, config } => {
                    self.clear_active_input();
                    changed |= self.ui.show_form(generation, config);
                }
                runtime::Event::WebDavSaved { generation } => {
                    changed |= self.ui.webdav_saved(generation);
                    if let Some((directory, mode)) = self.ui.reload_webdav_after_settings() {
                        self.request(runtime::Command::WebDav { directory, mode });
                        changed = true;
                    }
                }
                runtime::Event::Home {
                    generation,
                    data,
                    message,
                } => {
                    self.active_source = (!data.source.is_empty()).then(|| data.source.clone());
                    changed |= self.ui.show_home(generation, data, message);
                }
                runtime::Event::Detail { generation, model } => {
                    self.active_source = Some(model.source.clone());
                    let preview_enabled = model.header.preview_enabled;
                    changed |= self.ui.show_detail(generation, model);
                    if preview_enabled {
                        if let Some(action) = self.ui.preview_action() {
                            self.preview_requested = true;
                            self.dispatch(action);
                            self.ui.clear_resume_episode();
                            changed = true;
                        }
                    }
                }
                runtime::Event::Favorite {
                    generation,
                    source,
                    id,
                    added,
                } => {
                    changed |= self.ui.favorite_changed(generation, &source, &id, added);
                }
                runtime::Event::Subtitle { track, .. } => {
                    self.embedded_subtitle_enabled = false;
                    self.subtitle = Some(track);
                    self.subtitle_serial = self.subtitle_serial.wrapping_add(1).max(1);
                    changed = true;
                }
                runtime::Event::LiveEpg {
                    generation,
                    channel_name,
                    title,
                } => {
                    if generation == self.ui.generation() && self.ui.page() == &Page::Live {
                        changed |= self.ui.live_epg_update(&channel_name, title);
                    }
                }
                runtime::Event::Notice {
                    generation,
                    message,
                } => {
                    if self.ui.page() == &Page::Home && message.starts_with("已删除观看记录")
                    {
                        if let Some(source) = self.active_source.clone() {
                            self.request(runtime::Command::Home { source });
                        }
                        changed = true;
                    } else if matches!(self.ui.page(), Page::History | Page::Favorites)
                        && (message.starts_with("已删除") || message.starts_with("已清空"))
                    {
                        let favorites = self.ui.page() == &Page::Favorites;
                        let page = self.ui.page().clone();
                        self.ui.open(
                            page,
                            if favorites { "收藏" } else { "观看历史" },
                            Vec::new(),
                        );
                        self.request(runtime::Command::Library { favorites });
                        changed = true;
                    } else {
                        changed |= self.ui.error(generation, message);
                    }
                }
                runtime::Event::Items {
                    generation,
                    page,
                    source,
                    title,
                    mut items,
                    message,
                    wallpaper,
                    live_options,
                } => {
                    if let Some(source) = source {
                        self.active_source = Some(source);
                    }
                    self.ui.set_wallpaper_url(wallpaper);
                    let message = if page == Page::Settings {
                        let (address, code) = self.management.credentials();
                        match address {
                            Some(address) => {
                                format!("{message}\n本地管理 http://{address} · 访问码 {code}")
                            }
                            None => format!("{message}\n本地管理端口不可用"),
                        }
                    } else {
                        message
                    };
                    if page == Page::Settings {
                        let capabilities = format_hdr_capabilities(self.display_hdr_types);
                        items.push(Item {
                            card: UiCard::glass("设备 HDR 能力", capabilities.clone()),
                            action: Action::Description(format!(
                                "设备 HDR 能力\n{capabilities}\n\n播放时会根据媒体轨道和 Android Display.HdrCapabilities 自动选择输出。"
                            )),
                        });
                    }
                    changed |= self
                        .ui
                        .show(generation, page.clone(), title, items, message);
                    if page == Page::Live {
                        if let Some(options) = live_options {
                            self.live_player_type = options.player_type;
                            self.ui.live_options(options);
                        }
                    }
                }
                runtime::Event::Error {
                    generation,
                    message,
                } => changed |= self.ui.error(generation, message),
                runtime::Event::Player {
                    generation,
                    source,
                    result,
                } => {
                    self.prepare_player(generation, source, result);
                    changed = true;
                }
            }
        }
        let clock = unsafe { activity_home_clock(self.activity) }.unwrap_or_else(|| {
            let seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs() % 86_400)
                .unwrap_or(0);
            format!("{:02}:{:02}", seconds / 3_600, (seconds / 60) % 60)
        });
        if self.ui.page() == &Page::Live {
            changed |= self.ui.live_clock(clock, self.live_network_speed.clone());
        } else if self.ui.page() == &Page::Home {
            changed |= self.ui.home_clock(clock);
        }
        changed |= self.sync_remote_input();
        changed
    }
    fn redraw(&self, wait: bool) {
        if self.window.is_null() {
            crate::ndk::android_log("redraw skipped null window");
            return;
        }
        let snapshot = self.shell.snapshot();
        crate::ndk::android_log(&format!(
            "redraw submit wait={} window={:p} surface={}x{} page={:?}",
            wait,
            self.window,
            snapshot.surface_width,
            snapshot.surface_height,
            self.ui.page()
        ));
        let mut scene = (*self.ui.scene()).clone();
        if let Some(posters) = &self.posters {
            for card in Arc::make_mut(&mut scene.items) {
                if let Some(url) = &card.poster_url {
                    card.poster = posters.get_or_request(url);
                }
            }
            if let crate::ui_scene::SceneKind::Detail(header) = &mut scene.kind {
                if let Some(url) = &header.poster_url {
                    header.poster = posters.get_or_request(url);
                }
            }
            if let Some(url) = self.ui.wallpaper_url() {
                scene.wallpaper = posters.get_or_request(url);
            }
        }
        self.management
            .update_status(format!("{:?}", self.ui.page()), self.media_status.clone());
        if let crate::ui_scene::SceneKind::Form(form) = &mut scene.kind {
            let (address, code) = self.management.credentials();
            form.remote_address = match address {
                Some(address) if address.ip().is_unspecified() => format!(
                    "同一局域网浏览器打开\nhttp://设备局域网IP:{}/api.html\n访问码: {code}\n远程输入只填写草稿", address.port()),
                Some(address) => format!(
                    "同一局域网浏览器打开\nhttp://{address}/api.html\n访问码: {code}\n远程输入只填写草稿"),
                None => "本地管理服务不可用".into(),
            };
        }
        scene.overlay = self.video_visible;
        scene.controls_visible =
            !scene.overlay || self.controls_visible() || self.ui.page() != &Page::Player;
        self.painted_controls.set(scene.controls_visible);
        if let Some(position_ms) = self.pointer_seek_preview {
            if let crate::ui_scene::SceneKind::Player(hud) = &mut scene.kind {
                hud.position_ms = position_ms;
            }
        }
        let mut target = unsafe { WindowReference::acquire(self.window, Arc::new(scene)) };
        target.content_rect = self.content_rect;
        if let Some(media) = &self.media {
            if let Ok(snapshot) = media.snapshot() {
                target.media_generation = snapshot.generation;
                target.position_ms = snapshot.position_us.max(0) as u64 / 1000;
            }
        }
        target.subtitle = if self.ui.page() == &Page::WebDav {
            None
        } else {
            self.subtitle.clone()
        };
        target.subtitle_offset = self.subtitle_offset;
        target.subtitle_font_scale = self.subtitle_font_scale;
        target.source_id = self.source_serial;
        target.track_id = self.subtitle_serial;
        self.renderer.submit(target, snapshot, wait);
    }
}

/// Read the framework's laid-out UI extent on its callback thread. A codec may
/// own source-sized native buffers (e.g. 3840x2160 beneath a 1920x1080 UI), so
/// querying its ANativeWindow after playback starts is not a UI size oracle.
/// Apply the legacy immersive fullscreen policy directly to the activity
/// decor view. This keeps the Rust player surface edge to edge while leaving
/// normal pages under the system bars. Failures are cleared because some
/// Android hosts expose a decor view only after the first window callback.
unsafe fn set_immersive_system_ui(activity: *mut NativeActivity, enabled: bool) {
    let Some(activity) = (unsafe { activity.as_ref() }) else {
        return;
    };
    if activity.env.is_null() || activity.clazz.is_null() {
        return;
    }
    let Ok(mut env) = (unsafe { jni::JNIEnv::from_raw(activity.env.cast()) }) else {
        return;
    };
    let result = env.with_local_frame(8, |env| {
        let object = unsafe { jni::objects::JObject::from_raw(activity.clazz.cast()) };
        let window = env
            .call_method(&object, "getWindow", "()Landroid/view/Window;", &[])?
            .l()?;
        let view = env
            .call_method(&window, "getDecorView", "()Landroid/view/View;", &[])?
            .l()?;
        // LAYOUT_* keeps the video geometry stable during bar transitions.
        // IMMERSIVE_STICKY lets a touch reveal bars temporarily, matching the
        // legacy fullscreen player interaction.
        let flags = if enabled { 0x1706_i32 } else { 0 };
        env.call_method(
            &view,
            "setSystemUiVisibility",
            "(I)V",
            &[jni::objects::JValue::Int(flags)],
        )?;
        Ok::<(), jni::errors::Error>(())
    });
    if result.is_err() && env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

/// Read Android's supported HDR type bit mask once on the activity thread.
/// `Display.HdrCapabilities` uses the same numeric type values as the Rust
/// media decision model, so the mask can be passed directly to each session.
unsafe fn activity_hdr_types(activity: *mut NativeActivity) -> u32 {
    let Some(activity) = (unsafe { activity.as_ref() }) else {
        return 0;
    };
    if activity.env.is_null() || activity.clazz.is_null() {
        return 0;
    }
    let Ok(mut env) = (unsafe { jni::JNIEnv::from_raw(activity.env.cast()) }) else {
        return 0;
    };
    let result: jni::errors::Result<u32> = env.with_local_frame(16, |env| {
        let object = unsafe { jni::objects::JObject::from_raw(activity.clazz.cast()) };
        let manager = env
            .call_method(
                &object,
                "getWindowManager",
                "()Landroid/view/WindowManager;",
                &[],
            )?
            .l()?;
        let display = env
            .call_method(
                &manager,
                "getDefaultDisplay",
                "()Landroid/view/Display;",
                &[],
            )?
            .l()?;
        let capabilities = env
            .call_method(
                &display,
                "getHdrCapabilities",
                "()Landroid/view/Display$HdrCapabilities;",
                &[],
            )?
            .l()?;
        let types = env
            .call_method(&capabilities, "getSupportedHdrTypes", "()[I", &[])?
            .l()?;
        let types = jni::objects::JIntArray::from(types);
        let length = env.get_array_length(&types)?;
        let mut values = vec![0i32; usize::try_from(length).unwrap_or(0)];
        env.get_int_array_region(&types, 0, &mut values)?;
        let mut mask = 0u32;
        for value in values {
            if (1..=4).contains(&value) {
                mask |= 1u32 << value;
            }
        }
        Ok(mask)
    });
    if result.is_err() && env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    result.unwrap_or(0)
}

fn format_hdr_capabilities(mask: u32) -> String {
    let mut modes = Vec::new();
    for (bit, name) in [
        (1u8, "杜比视界"),
        (2u8, "HDR10"),
        (3u8, "HLG"),
        (4u8, "HDR10+"),
    ] {
        if mask & (1u32 << bit) != 0 {
            modes.push(name);
        }
    }
    if modes.is_empty() {
        "未检测到 HDR 输出能力".into()
    } else {
        modes.join("、")
    }
}

unsafe fn activity_layout_size(activity: *mut NativeActivity) -> Option<(i32, i32)> {
    let activity = unsafe { activity.as_ref() }?;
    if activity.env.is_null() || activity.clazz.is_null() {
        return None;
    }
    let mut env = unsafe { jni::JNIEnv::from_raw(activity.env.cast()) }.ok()?;
    let result: jni::errors::Result<(i32, i32)> = env.with_local_frame(8, |env| {
        let object = unsafe { jni::objects::JObject::from_raw(activity.clazz.cast()) };
        let window = env
            .call_method(&object, "getWindow", "()Landroid/view/Window;", &[])?
            .l()?;
        let view = env
            .call_method(&window, "getDecorView", "()Landroid/view/View;", &[])?
            .l()?;
        let width = env.call_method(&view, "getWidth", "()I", &[])?.i()?;
        let height = env.call_method(&view, "getHeight", "()I", &[])?.i()?;
        Ok((width, height))
    });
    if result.is_err() && env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    result
        .ok()
        .filter(|(width, height)| *width > 0 && *height > 0)
}

/// Format the home clock with Android's local timezone and the same pattern as
/// the legacy `HomeActivity`. Rust's UNIX timestamp APIs are UTC-only here,
/// while the original `SimpleDateFormat` follows the user's device timezone.
unsafe fn activity_home_clock(activity: *mut NativeActivity) -> Option<String> {
    let activity = unsafe { activity.as_ref() }?;
    if activity.env.is_null() || activity.clazz.is_null() {
        return None;
    }
    let mut env = unsafe { jni::JNIEnv::from_raw(activity.env.cast()) }.ok()?;
    let result: jni::errors::Result<Option<String>> = env.with_local_frame(16, |env| {
        let pattern = env.new_string("yyyy/MM/dd HH:mm")?;
        let formatter = env.new_object(
            "java/text/SimpleDateFormat",
            "(Ljava/lang/String;)V",
            &[jni::objects::JValue::Object(pattern.as_ref())],
        )?;
        let date = env.new_object("java/util/Date", "()V", &[])?;
        let text = env
            .call_method(
                &formatter,
                "format",
                "(Ljava/util/Date;)Ljava/lang/String;",
                &[jni::objects::JValue::Object(date.as_ref())],
            )?
            .l()?;
        if text.is_null() {
            return Ok(None);
        }
        Ok(Some(
            env.get_string(&jni::objects::JString::from(text))?
                .to_string_lossy()
                .into_owned(),
        ))
    });
    if result.is_err() && env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    result.ok().flatten()
}

unsafe fn state<'a>(activity: *mut NativeActivity) -> Option<&'a mut ActivityState> {
    // Only called by NativeActivity's serialized main-thread callbacks.
    unsafe { activity.as_mut()?.instance.cast::<ActivityState>().as_mut() }
}

unsafe extern "C" fn on_start(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_STARTED);
    }
}
unsafe extern "C" fn on_resume(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_RESUMED);
        unsafe { set_immersive_system_ui(activity, state.ui.page() == &Page::Player) };
        let _ = state.sync_remote_input();
        state.redraw(false);
    }
}
unsafe extern "C" fn on_pause(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        unsafe { set_immersive_system_ui(activity, false) };
        state.clear_active_input();
        state.cancel_pointer();
        state.pointer.reset();
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_PAUSED);
        if let Some(media) = &state.media {
            let _ = media.command(SessionCommand::Pause);
        }
        // Huawei API29 keeps the NativeActivity window alive while another TV
        // app is on top. Stop GL/AHardwareBuffer work before the Mali driver
        // observes the surface as hidden. The owner is recreated on resume.
        state.renderer.flush();
    }
}
unsafe extern "C" fn on_stop(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.clear_active_input();
        state.cancel_pointer();
        state.pointer.reset();
        state.shell.lifecycle(shell::TVBOX_SHELL_LIFECYCLE_STOPPED);
        state.renderer.flush();
    }
}
unsafe extern "C" fn on_focus(activity: *mut NativeActivity, focus: c_int) {
    if let Some(state) = unsafe { state(activity) } {
        if focus == 0 {
            state.clear_active_input();
            state.cancel_pointer();
            state.pointer.reset();
        }
        state.shell.focus(focus != 0);
        let _ = state.sync_remote_input();
        state.redraw(false);
    }
}
unsafe extern "C" fn on_destroy(activity: *mut NativeActivity) {
    let Some(activity) = (unsafe { activity.as_mut() }) else {
        return;
    };
    let instance = std::mem::replace(&mut activity.instance, std::ptr::null_mut());
    if !instance.is_null() {
        let mut state = unsafe { Box::from_raw(instance.cast::<ActivityState>()) };
        state.clear_active_input();
        state.stop_media_for_window();
        if !state.input_queue.is_null() {
            unsafe { AInputQueue_detachLooper(state.input_queue) };
            state.input_queue = std::ptr::null_mut();
        }
        if let Some(server) = state.local_server.take() {
            // HTTP handlers use only the inbox, not Activity pointers. Finish
            // their bounded socket operations on a cleanup owner, not UI callbacks.
            let _ = std::thread::Builder::new()
                .name("tvbox-local-stop".into())
                .spawn(move || drop(server));
        }
        if let Some(runtime) = state.runtime.take() {
            drop(runtime);
        }
        let looper = unsafe { ALooper_forThread() };
        if !looper.is_null() {
            unsafe { ALooper_removeFd(looper, state.services_fd.as_raw_fd()) };
            unsafe { ALooper_removeFd(looper, state.timer_fd.as_raw_fd()) };
        }
        state.window = std::ptr::null_mut();
        // Join the render owner before the activity's state is destroyed.
        drop(state);
    }
}
unsafe extern "C" fn on_window_created(activity: *mut NativeActivity, window: *mut c_void) {
    if window.is_null() {
        return;
    }
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    // A few framework versions deliver a new window callback before the old
    // destroy callback. Revoke the previous decoder surface first so a stale
    // ANativeWindow cannot outlive the callback that owns it.
    if !state.window.is_null() && state.window != window {
        state.stop_media_for_window();
        state.renderer.flush();
        state.window = std::ptr::null_mut();
    }
    let (width, height) = unsafe { activity_layout_size(activity) }.unwrap_or_else(|| unsafe {
        // Initial unowned window only: MediaCodec has not configured it yet.
        (
            ANativeWindow_getWidth(window),
            ANativeWindow_getHeight(window),
        )
    });
    state.renderer.flush();
    state.window = window;
    state.content_rect = None;
    // Display HDR capabilities are queried only after a real window exists.
    // Some Android launchers expose no Display object during NativeActivity
    // creation, and querying it from onCreate can terminate the process before
    // the first frame. A failed probe simply leaves SDR capability at zero.
    state.display_hdr_types = unsafe { activity_hdr_types(activity) };
    // Neither the UI layout nor its raster budget is applied to the video queue.
    state.shell.surface_created(window as usize, width, height);
    state.open_pending_player();
    let _ = state.sync_remote_input();
    state.redraw(false);
}
unsafe extern "C" fn on_window_resized(activity: *mut NativeActivity, window: *mut c_void) {
    let extent = unsafe { activity_layout_size(activity) };
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if window.is_null() || state.window != window {
        return;
    }
    if let Some((width, height)) = extent {
        state.cancel_pointer();
        state.shell.surface_resized(window as usize, width, height);
    }
    // If layout is temporarily unavailable, retain its last extent; never
    // replace a 1080p UI size with the codec's 4K producer-buffer dimensions.
    state.redraw(false);
}
unsafe extern "C" fn on_window_redraw(activity: *mut NativeActivity, window: *mut c_void) {
    if let Some(state) = unsafe { state(activity) } {
        if !window.is_null() && state.window == window {
            state.redraw(true);
        }
    }
}
unsafe extern "C" fn on_window_destroyed(activity: *mut NativeActivity, window: *mut c_void) {
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if state.window != window {
        return;
    }
    state.clear_active_input();
    state.stop_media_for_window();
    state.window = std::ptr::null_mut();
    state.content_rect = None;
    state.renderer.flush();
    state.shell.surface_destroyed(window as usize);
}

unsafe extern "C" fn on_media_timer(_: i32, _: i32, data: *mut c_void) -> i32 {
    let Some(state) = (unsafe { data.cast::<ActivityState>().as_mut() }) else {
        return 0;
    };
    let mut count = [0u8; 8];
    while unsafe {
        read(
            state.timer_fd.as_raw_fd(),
            count.as_mut_ptr().cast(),
            count.len(),
        )
    } > 0
    {}
    let inertia_changed = state.tick_pointer_inertia();
    if state.poll_media() || inertia_changed {
        state.redraw(false);
    }
    1
}

unsafe extern "C" fn on_services_event(_: i32, _: i32, data: *mut c_void) -> i32 {
    let Some(state) = (unsafe { data.cast::<ActivityState>().as_mut() }) else {
        return 0;
    };
    let mut count = [0u8; 8];
    while unsafe {
        read(
            state.services_fd.as_raw_fd(),
            count.as_mut_ptr().cast(),
            count.len(),
        )
    } > 0
    {}
    // Services and poster workers share the eventfd. A poster completion may
    // have no Runtime event, but still requires repainting the latest scene.
    state.services();
    state.redraw(false);
    1
}

/// Normalize the transient natural-orientation coordinates reported by a few
/// Android 10 to 12 vendor input stacks while a landscape activity resumes.
/// Normal current-orientation points are returned unchanged.
fn normalize_motion_point(state: &ActivityState, x: f32, y: f32) -> (f32, f32) {
    let snapshot = state.shell.snapshot();
    let width = snapshot.surface_width.max(0) as f32;
    let height = snapshot.surface_height.max(0) as f32;
    if width <= 0.0
        || height <= 0.0
        || !x.is_finite()
        || !y.is_finite()
        || ((0.0..=width).contains(&x) && (0.0..=height).contains(&y))
    {
        return (x, y);
    }
    if width > height && (0.0..=height).contains(&x) && (0.0..=width).contains(&y) {
        let clockwise = (width - y, x);
        let counter_clockwise = (y, height - x);
        let viewport = state.viewport();
        if state
            .ui
            .pointer_hit(clockwise.0, clockwise.1, viewport)
            .is_some()
        {
            return clockwise;
        }
        if state
            .ui
            .pointer_hit(counter_clockwise.0, counter_clockwise.1, viewport)
            .is_some()
        {
            return counter_clockwise;
        }
        return clockwise;
    }
    (x, y)
}

unsafe extern "C" fn on_input(_: c_int, _: c_int, data: *mut c_void) -> c_int {
    let Some(state) = (unsafe { data.cast::<ActivityState>().as_mut() }) else {
        return 0;
    };
    if state.input_queue.is_null() {
        return 0;
    }
    let mut redraw = false;
    loop {
        let mut event = std::ptr::null_mut();
        if unsafe { AInputQueue_getEvent(state.input_queue, &mut event) } < 0 || event.is_null() {
            break;
        }
        if unsafe { AInputQueue_preDispatchEvent(state.input_queue, event) } != 0 {
            continue;
        }
        let input_type = unsafe { AInputEvent_getType(event) };
        let (action, code, meta, _x, _y) = match input_type {
            1 => unsafe {
                (
                    AKeyEvent_getAction(event),
                    AKeyEvent_getKeyCode(event),
                    AKeyEvent_getMetaState(event),
                    0.0,
                    0.0,
                )
            },
            2 => {
                let action = unsafe { AMotionEvent_getAction(event) };
                let count = unsafe { AMotionEvent_getPointerCount(event) };
                let raw_index = ((action & 0xff00) >> 8) as usize;
                let index = if raw_index < count { raw_index } else { 0 };
                if count == 0 {
                    (
                        action,
                        0,
                        unsafe { AMotionEvent_getMetaState(event) },
                        0.0,
                        0.0,
                    )
                } else {
                    unsafe {
                        (
                            action,
                            AMotionEvent_getPointerId(event, index),
                            AMotionEvent_getMetaState(event),
                            AMotionEvent_getX(event, index),
                            AMotionEvent_getY(event, index),
                        )
                    }
                }
            }
            _ => (0, 0, 0, 0.0, 0.0),
        };
        let handled = if input_type == 1
            // Some Android TV/vehicle launchers keep NativeActivity's
            // window-focus callback false while the input queue is already
            // delivering hardware key events.  Dropping those events makes
            // the custom rendered UI appear touch-only and breaks DPAD
            // navigation.  The queue is owned by this resumed activity, so
            // process key events whenever the lifecycle is resumed.
            && state.shell.snapshot().lifecycle == shell::TVBOX_SHELL_LIFECYCLE_RESUMED
        {
            let confirm = matches!(code, 23 | 66 | 96 | 160);
            if action == 0 {
                // A held confirm key has one activation, unlike repeatable
                // directional keys/text. Keep its settled visual press without
                // repeatedly submitting jobs or toggling playback.
                if confirm && unsafe { AKeyEvent_getRepeatCount(event) } > 0 {
                    1
                } else {
                    redraw |= state.ui.clear_press();
                    let generation = state.ui.generation();
                    let changed = state.handle_key(code, meta);
                    if confirm && generation == state.ui.generation() {
                        redraw |= state.ui.press_focused();
                    }
                    redraw |= changed;
                    changed as i32
                }
            } else {
                redraw |= state.ui.clear_press();
                confirm as i32
            }
        } else if input_type == 2
            // The NativeActivity input queue is attached only while this
            // activity owns the resumed window. Some Android 12+ launchers
            // report has_focus=0 for the transparent content view even while
            // touch events are delivered, so the focus bit cannot gate touch
            // dispatch here.
            && state.shell.snapshot().lifecycle == shell::TVBOX_SHELL_LIFECYCLE_RESUMED
        {
            use crate::pointer::{PointerEvent, PointerKind, PointerPhase};
            let phase = match action & 0xff {
                0 => Some(PointerPhase::Down),
                1 => Some(PointerPhase::Up),
                2 => Some(PointerPhase::Move),
                3 | 4 => Some(PointerPhase::Cancel),
                5 | 6 => Some(PointerPhase::AdditionalPointer),
                7 | 9 => Some(PointerPhase::Hover),
                8 => Some(PointerPhase::Scroll),
                10 => None,
                11 => Some(PointerPhase::ButtonPress),
                12 => Some(PointerPhase::ButtonRelease),
                _ => None,
            };
            let count = unsafe { AMotionEvent_getPointerCount(event) };
            if let Some(phase) = phase.filter(|_| count != 0) {
                let index = (((action & 0xff00) >> 8) as usize).min(count - 1);
                let source = unsafe { AInputEvent_getSource(event) };
                let kind = match unsafe { AMotionEvent_getToolType(event, index) } {
                    3 => PointerKind::Mouse,
                    2 | 4 => PointerKind::Stylus,
                    _ if source & 0x2002 == 0x2002 => PointerKind::Mouse,
                    _ => PointerKind::Touch,
                };
                let (_x, _y) = normalize_motion_point(state, _x, _y);
                let gesture = state.pointer.event(
                    PointerEvent {
                        phase,
                        kind,
                        id: code,
                        x: _x,
                        y: _y,
                        time_ns: unsafe { AMotionEvent_getEventTime(event) },
                        buttons: unsafe { AMotionEvent_getButtonState(event) },
                        wheel_x: if phase == PointerPhase::Scroll {
                            unsafe { AMotionEvent_getAxisValue(event, 10, index) }
                        } else {
                            0.0
                        },
                        wheel_y: if phase == PointerPhase::Scroll {
                            unsafe { AMotionEvent_getAxisValue(event, 9, index) }
                        } else {
                            0.0
                        },
                    },
                    state.ui.generation(),
                );
                if phase == PointerPhase::Down && state.pointer.is_pressed() {
                    state.pointer_target = state.ui.pointer_hit(_x, _y, state.viewport());
                    state.pointer_scroll = (0.0, 0.0);
                    state.pointer_seek_origin = state.ui.player_position_ms();
                    state.pointer_seek_preview = None;
                    if state.ui.page() != &Page::Player || state.controls_visible() {
                        let pressed = state.ui.press_pointer(_x, _y, state.viewport());
                        redraw |= pressed;
                        if pressed {
                            // Submit the pressed state synchronously once so a
                            // fast touch down/up pair cannot be coalesced into
                            // a single unpressed frame by the render worker.
                            // The release tail remains asynchronous.
                            state.redraw(true);
                        }
                    }
                } else if matches!(
                    phase,
                    PointerPhase::Cancel | PointerPhase::AdditionalPointer
                ) {
                    redraw |= state.pointer_seek_preview.is_some();
                    state.pointer_target = None;
                    state.tap_confirmation.cancel();
                    state.pointer_scroll = (0.0, 0.0);
                    state.pointer_seek_origin = None;
                    state.pointer_seek_preview = None;
                }
                if !state.pointer.is_pressed()
                    || matches!(
                        phase,
                        PointerPhase::Scroll
                            | PointerPhase::Cancel
                            | PointerPhase::AdditionalPointer
                    )
                    || matches!(gesture, Some(crate::pointer::PointerGesture::Drag { .. }))
                    || (phase == PointerPhase::Move
                        && state.ui.pointer_hit(_x, _y, state.viewport()) != state.pointer_target)
                {
                    redraw |= state.ui.clear_press();
                }
                if let Some(gesture) = gesture {
                    redraw |= state.pointer_gesture(gesture, false);
                }
                1
            } else {
                redraw |= state.ui.clear_press();
                state.cancel_pointer();
                0
            }
        } else {
            redraw |= state.ui.clear_press();
            state.cancel_pointer();
            0
        };
        unsafe { AInputQueue_finishEvent(state.input_queue, event, handled) };
    }
    if redraw {
        state.redraw(false);
    }
    1
}
unsafe extern "C" fn on_queue_created(activity: *mut NativeActivity, queue: *mut c_void) {
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if queue.is_null() {
        return;
    }
    state.cancel_pointer();
    state.pointer.reset();
    if !state.input_queue.is_null() {
        unsafe { AInputQueue_detachLooper(state.input_queue) };
    }
    state.input_queue = queue;
    let looper = unsafe { ALooper_forThread() };
    if !looper.is_null() {
        unsafe {
            AInputQueue_attachLooper(
                queue,
                looper,
                0x54564253,
                Some(on_input),
                (state as *mut ActivityState).cast(),
            );
        }
    }
    if state.sync_remote_input() {
        state.redraw(false);
    }
}
unsafe extern "C" fn on_queue_destroyed(activity: *mut NativeActivity, queue: *mut c_void) {
    let Some(state) = (unsafe { state(activity) }) else {
        return;
    };
    if !queue.is_null() && state.input_queue == queue {
        state.clear_active_input();
        state.cancel_pointer();
        state.pointer.reset();
        unsafe { AInputQueue_detachLooper(queue) };
        state.input_queue = std::ptr::null_mut();
    }
}
unsafe extern "C" fn on_content_rect(activity: *mut NativeActivity, rect: *const Rect) {
    let extent = unsafe { activity_layout_size(activity) };
    let content = unsafe { rect.as_ref() }.and_then(|rect| {
        let left = rect.left as f32;
        let top = rect.top as f32;
        let right = rect.right as f32;
        let bottom = rect.bottom as f32;
        if !left.is_finite()
            || !top.is_finite()
            || !right.is_finite()
            || !bottom.is_finite()
            || right <= left
            || bottom <= top
        {
            return None;
        }
        Some(UiRect {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
        })
    });
    if let Some(state) = unsafe { state(activity) } {
        if let Some((width, height)) = extent {
            state
                .shell
                .surface_resized(state.window as usize, width, height);
        }
        state.cancel_pointer();
        state.content_rect = content;
        state.redraw(false);
    }
}
unsafe extern "C" fn on_configuration(activity: *mut NativeActivity) {
    let extent = unsafe { activity_layout_size(activity) };
    if let Some(state) = unsafe { state(activity) } {
        state.cancel_pointer();
        // A rotation, external display move, or HDR mode change can change
        // Display.HdrCapabilities without recreating the NativeActivity.
        // Refresh the mask only after a real window exists, then fence the
        // running decoder with the new capability set.
        if !state.window.is_null() {
            state.display_hdr_types = unsafe { activity_hdr_types(activity) };
            if let Some(media) = &state.media {
                let _ = media.command(SessionCommand::SetDisplayHdrTypes(state.display_hdr_types));
            }
        }
        if let Some((width, height)) = extent {
            state
                .shell
                .surface_resized(state.window as usize, width, height);
        }
        state.redraw(false);
    }
}
unsafe extern "C" fn on_low_memory(activity: *mut NativeActivity) {
    if let Some(state) = unsafe { state(activity) } {
        state.renderer.flush();
    }
}

#[link(name = "c")]
extern "C" {
    fn malloc(size: usize) -> *mut c_void;
}

unsafe extern "C" fn on_save(activity: *mut NativeActivity, out_size: *mut usize) -> *mut c_void {
    if out_size.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { *out_size = 0 };
    let Some(state) = (unsafe { state(activity) }) else {
        return std::ptr::null_mut();
    };
    let bytes = state.shell.save_navigation();
    // Android requires malloc here; it frees the returned memory using libc.
    let allocation = unsafe { malloc(bytes.len()) };
    if allocation.is_null() {
        return allocation;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), allocation.cast::<u8>(), bytes.len());
        *out_size = bytes.len();
    }
    allocation
}

/// # Safety
#[repr(C)]
struct DlInfo {
    dli_fname: *const std::ffi::c_char,
    dli_fbase: *mut c_void,
    dli_sname: *const std::ffi::c_char,
    dli_saddr: *mut c_void,
}

#[link(name = "dl")]
extern "C" {
    fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
}

fn provision_python_runtime(
    activity_ref: &NativeActivity,
    directory: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let mut info = DlInfo {
        dli_fname: std::ptr::null(),
        dli_fbase: std::ptr::null_mut(),
        dli_sname: std::ptr::null(),
        dli_saddr: std::ptr::null_mut(),
    };
    let ok = unsafe { dladdr(ANativeActivity_onCreate as *const c_void, &mut info) };
    if ok == 0 || info.dli_fname.is_null() {
        return None;
    }
    let self_path = std::path::PathBuf::from(
        unsafe { CStr::from_ptr(info.dli_fname) }
            .to_string_lossy()
            .into_owned(),
    );
    let worker = self_path.parent()?.join("libtvbox_python_worker.so");
    if !worker.is_file() {
        return None;
    }
    if !activity_ref.asset_manager.is_null() {
        let sdk_dir = directory.join("rust-python").join("python-sdk");
        let zip_path = sdk_dir.join("python311.zip");
        let asset = unsafe {
            AAssetManager_open(
                activity_ref.asset_manager,
                b"python-sdk/python311.zip\0".as_ptr().cast(),
                1, // AASSET_MODE_STREAMING
            )
        };
        if !asset.is_null() {
            let expected = unsafe { AAsset_getLength64(asset) };
            let up_to_date = expected > 0
                && std::fs::metadata(&zip_path)
                    .map(|m| m.is_file() && m.len() == expected as u64)
                    .unwrap_or(false);
            if !up_to_date && expected > 0 && std::fs::create_dir_all(&sdk_dir).is_ok() {
                let tmp = sdk_dir.join("python311.zip.tmp");
                let extracted = (|| -> std::io::Result<()> {
                    use std::io::Write;
                    let mut file = std::fs::File::create(&tmp)?;
                    let mut buf = vec![0u8; 64 * 1024];
                    let mut total = 0u64;
                    loop {
                        let n = unsafe { AAsset_read(asset, buf.as_mut_ptr().cast(), buf.len()) };
                        if n < 0 {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::Other,
                                "AAsset_read failed",
                            ));
                        }
                        if n == 0 {
                            break;
                        }
                        file.write_all(&buf[..n as usize])?;
                        total += n as u64;
                    }
                    file.sync_all()?;
                    if total != expected as u64 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "truncated python311.zip asset",
                        ));
                    }
                    Ok(())
                })();
                if extracted.is_ok() {
                    let _ = std::fs::rename(&tmp, &zip_path);
                } else {
                    let _ = std::fs::remove_file(&tmp);
                }
            }
            unsafe { AAsset_close(asset) };
        }
    }
    Some(worker)
}

/// Extract the small legacy Java compatibility bridge used by external JAR
/// spiders.  The application UI and runtime remain Rust.  JARs published by
/// subscriptions were compiled against the original CatVod/OkHttp/Jsoup ABI,
/// so Android needs those ABI classes available as a private parent loader.
/// The bridge is copied atomically into app-private storage and is never
/// executed from the APK asset stream.
fn provision_legacy_bridge(
    activity_ref: &NativeActivity,
    directory: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if activity_ref.asset_manager.is_null() {
        return None;
    }
    let root = directory.join("rust-dex-cache");
    let target = root.join("legacy-bridge.jar");
    let asset = unsafe {
        AAssetManager_open(
            activity_ref.asset_manager,
            b"legacy-bridge.jar\0".as_ptr().cast(),
            1, // AASSET_MODE_STREAMING
        )
    };
    if asset.is_null() {
        return None;
    }
    let expected = unsafe { AAsset_getLength64(asset) };
    let current = std::fs::metadata(&target)
        .ok()
        .filter(|metadata| metadata.is_file() && metadata.len() == expected as u64)
        .is_some();
    if !current && expected > 0 && std::fs::create_dir_all(&root).is_ok() {
        let tmp = root.join("legacy-bridge.jar.tmp");
        let extracted = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = unsafe { AAsset_read(asset, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    return Err(std::io::Error::other("AAsset_read failed"));
                }
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n as usize])?;
                total += n as u64;
            }
            file.sync_all()?;
            if total != expected as u64 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated legacy bridge asset",
                ));
            }
            Ok(())
        })();
        if extracted.is_ok() {
            let _ = std::fs::rename(&tmp, &target);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    unsafe { AAsset_close(asset) };
    std::fs::metadata(&target)
        .ok()
        .filter(|metadata| metadata.is_file() && metadata.len() == expected as u64)
        .map(|_| target)
}

/// Called only by Android's NativeActivity framework with its valid callback
/// table. This entry owns `activity.instance` until `onDestroy`, on the main thread.
#[no_mangle]
pub(crate) unsafe extern "C" fn ANativeActivity_onCreate(
    activity: *mut NativeActivity,
    saved: *mut c_void,
    saved_size: usize,
) {
    crate::ndk::android_log("ANativeActivity_onCreate enter");
    let Some(activity_ref) = (unsafe { activity.as_mut() }) else {
        return;
    };
    let Some(callbacks) = (unsafe { activity_ref.callbacks.as_mut() }) else {
        return;
    };
    let Ok(renderer) = RenderWorker::new() else {
        unsafe { ANativeActivity_finish(activity) };
        return;
    };
    let mut shell = shell::ShellState::create();
    if !saved.is_null() && saved_size == 16 {
        shell.restore_navigation(unsafe {
            std::slice::from_raw_parts(saved.cast::<u8>(), saved_size)
        });
    }
    let descriptor = unsafe { eventfd(0, 0x80800) };
    if descriptor < 0 {
        unsafe { ANativeActivity_finish(activity) };
        return;
    }
    let services_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(descriptor) });
    let timer = unsafe { timerfd_create(1, 0x80800) };
    if timer < 0 {
        unsafe { ANativeActivity_finish(activity) };
        return;
    }
    let timer_fd = unsafe { OwnedFd::from_raw_fd(timer) };
    let wake_fd = Arc::clone(&services_fd);
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let value = 1u64.to_ne_bytes();
        unsafe { write(wake_fd.as_raw_fd(), value.as_ptr().cast(), value.len()) };
    });
    let management = match crate::management::ManagementBridge::new(Arc::clone(&wake)) {
        Ok(bridge) => bridge,
        Err(_) => {
            unsafe { ANativeActivity_finish(activity) };
            return;
        }
    };
    let local_server = management.start().ok();
    // NativeActivity exposes both app-private and app-specific external data
    // directories.  Prefer the external directory so the management page can
    // operate on the same user-visible storage as the legacy app.  A few OEM
    // launchers return the parent directory instead of its `files` child, so
    // try both documented forms and fall back to the private directory when
    // external storage is unavailable or read-only.
    let mut file_root_set = false;
    for raw in [
        activity_ref.external_data_path,
        activity_ref.internal_data_path,
    ] {
        if raw.is_null() {
            continue;
        }
        let base = std::path::PathBuf::from(
            unsafe { CStr::from_ptr(raw) }
                .to_string_lossy()
                .into_owned(),
        );
        for candidate in [base.clone(), base.join("files")] {
            if management.set_file_root(candidate) {
                file_root_set = true;
                break;
            }
        }
        if file_root_set {
            break;
        }
    }
    // Framework image decoding retains only JavaVM/eventfd, no Activity pointer.
    let vm = unsafe { jni::JavaVM::from_raw(activity_ref.vm.cast()) }
        .ok()
        .map(Arc::new);
    let clipboard = vm.as_ref().and_then(|vm| {
        let mut env = unsafe { jni::JNIEnv::from_raw(activity_ref.env.cast()) }.ok()?;
        let activity = unsafe { jni::objects::JObject::from_raw(activity_ref.clazz.cast()) };
        ClipboardBridge::new(Arc::clone(vm), &mut env, &activity)
    });
    let http = tvbox_network::ReqwestTransport::new().ok();
    let posters = vm.as_ref().zip(http.as_ref()).and_then(|(vm, http)| {
        crate::poster::PosterCache::for_android(Arc::clone(&wake), http.clone(), Arc::clone(vm))
    });
    let runtime = if !activity_ref.internal_data_path.is_null() {
        let directory = std::path::PathBuf::from(
            unsafe { CStr::from_ptr(activity_ref.internal_data_path) }
                .to_string_lossy()
                .into_owned(),
        );
        migrate_legacy_sqlite(vm.as_ref(), &directory);
        migrate_legacy_hawk(vm.as_ref(), activity_ref.clazz.cast(), &directory);
        let legacy_bridge = provision_legacy_bridge(activity_ref, &directory);
        let platform = (|| -> Result<tvbox_compat::JarPlatform, String> {
            let vm = vm
                .as_ref()
                .map(Arc::clone)
                .ok_or("Android JavaVM unavailable")?;
            let mut env = unsafe { jni::JNIEnv::from_raw(activity_ref.env.cast()) }
                .map_err(|error| error.to_string())?;
            let activity = unsafe { jni::objects::JObject::from_raw(activity_ref.clazz.cast()) };
            let dependencies = if let Some(path) = legacy_bridge.as_ref() {
                let cache = tvbox_compat::JarCache::new(directory.join("rust-jar-cache"))
                    .map_err(|error| error.to_string())?;
                let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
                vec![cache
                    .publish("asset://legacy-bridge.jar", file)
                    .map_err(|error| error.to_string())?]
            } else {
                Vec::new()
            };
            tvbox_compat::JarPlatform::new(
                vm,
                &mut env,
                &activity,
                directory.join("rust-dex-cache"),
                dependencies,
            )
            .map_err(|error| error.to_string())
        })()
        .ok();
        let python_interpreter = provision_python_runtime(activity_ref, &directory);
        http.and_then(|http| {
            runtime::Runtime::with_android_http(directory, wake, platform, python_interpreter, http)
                .ok()
        })
    } else {
        None
    };
    if let Some(runtime) = runtime.as_ref() {
        management.set_proxy(runtime.proxy_bridge());
    }
    let mut ui = UiController::new();
    if runtime.is_none() {
        ui.error(ui.generation(), "原生应用存储或服务初始化失败");
    } else if let Some(runtime) = &runtime {
        let generation = ui.pending("正在读取首页来源…");
        if runtime
            .submit(generation, runtime::Command::Startup)
            .is_err()
        {
            ui.error(generation, "首页加载任务未启动");
        }
    }
    // Do not call into ViewConfiguration while NativeActivity is still being
    // assembled. Some launchers provide a transient or incomplete `clazz`
    // reference and crash in that JNI path. The pointer tracker has bounded
    // defaults and is fully usable before the first window callback.
    let pointer = crate::pointer::PointerTracker::default();
    activity_ref.instance = Box::into_raw(Box::new(ActivityState {
        activity,
        shell,
        ui,
        runtime,
        posters,
        management,
        clipboard,
        qr_cache: crate::qr::QrCache::default(),
        local_server,
        services_fd,
        timer_fd,
        media: None,
        retiring_media: None,
        pending_player: None,
        current_play: None,
        embedded_cues: 0,
        embedded_subtitle_enabled: true,
        live_fallbacks: Vec::new(),
        live_base: None,
        preview_requested: false,
        pending_live_channel: None,
        video_visible: false,
        media_status: String::new(),
        live_network_bytes: 0,
        live_network_sampled_at: std::time::Instant::now(),
        live_network_speed: String::new(),
        live_player_type: 0,
        display_hdr_types: 0,
        media_duration_us: None,
        subtitle_font_scale: 1.0,
        history: None,
        history_saved_at: std::time::Instant::now(),
        resume_position_us: None,
        subtitle: None,
        subtitle_offset: 0,
        source_serial: 0,
        subtitle_serial: 0,
        aspect_mode: tvbox_player::aspect::AspectMode::Default,
        video_size: None,
        controls_touched: std::time::Instant::now(),
        controls_hidden: false,
        painted_controls: std::cell::Cell::new(true),
        pointer,
        tap_confirmation: crate::pointer_tap::TapConfirmation::default(),
        pointer_target: None,
        pointer_scroll: (0.0, 0.0),
        pointer_inertia: (0.0, 0.0),
        pointer_inertia_anchor: (0.0, 0.0),
        pointer_seek_origin: None,
        pointer_seek_preview: None,
        active_source: None,
        renderer,
        window: std::ptr::null_mut(),
        content_rect: None,
        input_queue: std::ptr::null_mut(),
    }))
    .cast();
    let looper = unsafe { ALooper_forThread() };
    if !looper.is_null() {
        let Some(state) = (unsafe { activity_ref.instance.cast::<ActivityState>().as_ref() })
        else {
            return;
        };
        unsafe {
            ALooper_addFd(
                looper,
                state.timer_fd.as_raw_fd(),
                0x54564255,
                1,
                Some(on_media_timer),
                activity_ref.instance,
            )
        };
        unsafe {
            ALooper_addFd(
                looper,
                state.services_fd.as_raw_fd(),
                0x54564254,
                1,
                Some(on_services_event),
                activity_ref.instance,
            )
        };
    }
    *callbacks = NativeActivityCallbacks {
        on_start: Some(on_start),
        on_resume: Some(on_resume),
        on_save_instance_state: Some(on_save),
        on_pause: Some(on_pause),
        on_stop: Some(on_stop),
        on_destroy: Some(on_destroy),
        on_window_focus_changed: Some(on_focus),
        on_native_window_created: Some(on_window_created),
        on_native_window_resized: Some(on_window_resized),
        on_native_window_redraw_needed: Some(on_window_redraw),
        on_native_window_destroyed: Some(on_window_destroyed),
        on_input_queue_created: Some(on_queue_created),
        on_input_queue_destroyed: Some(on_queue_destroyed),
        on_content_rect_changed: Some(on_content_rect),
        on_configuration_changed: Some(on_configuration),
        on_low_memory: Some(on_low_memory),
    };
    crate::ndk::android_log("ANativeActivity_onCreate callbacks installed");
}

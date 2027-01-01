//! Native API29+ UI composition; never a producer on the primary ANativeWindow.
//!
//! Integration: construct, draw, reset and drop `UiRenderer` ONLY inside the
//! render worker's associated owner context. It is deliberately !Send/!Sync.
//! `new(window, window_width, window_height)` acquires the window reference;
//! sizes are framework layout pixels, not the codec's native output-buffer size;
//! the caller must supply a live referenced ANativeWindow for construction.
//! Recreate after a window/size change. `draw` returning false means bounded
//! nonblocking backpressure: retry the latest immutable scene, not every queued
//! generation. A successful draw means submitted, not necessarily presented.
//!
//! The primary window remains exclusively available to MediaCodec, including
//! its native HDR metadata. An SDR/sRGB premultiplied child SurfaceControl is
//! painted using an offscreen EGL pbuffer and three reusable AHardwareBuffers.
//! There is no ANativeWindow_lock, EGL window surface, CPU AHB lock, Java,
//! primary-window geometry/dataspace mutation, or glFinish fallback here.
//!
//! Resource bounds: <=1920x1080 raster, three RGBA8 buffers (~24 MiB plus driver
//! padding), <=32 MiB unique font-file storage (<=4 faces, shared TTC bytes),
//! 2 MiB/512 glyph cache, one 256x256 alpha upload texture, <=4096 visible text
//! scalars per draw. Text is Chinese/ASCII scalar layout, not complex-script
//! shaping/color emoji; unsupported optional glyphs draw visible crossed boxes
//! without losing the label. Missing/unreadable base fonts fail initialization.
//! Cards page around the focused row. Hidden overlay controls paint no panels.
//! Borrowed SRT/VTT captions support simple b/i/u/strike/br markup and entities;
//! ASS paints static families, sizing/scales/spacing, keypad alignment, margins,
//! position, straight-RGBA colors/opacity, synthetic coverage-mask bold, italic
//! shear, underline/strikeout and bounded approximate outline/shadow/boxes.
//! Script resolution falls back to 384x288. Auto wrapping is greedy; there is
//! no ASS collision solver, bidi/complex shaping or embedded fonts. Motion,
//! clipping, fade, blur, karaoke, common `\\t` style transforms, bounded
//! vector paths and `\\org` centered rotation are evaluated in Rust and
//! submitted through the GPU caption pass. `frx`/`fry` use a bounded 2-axis
//! perspective approximation. Unsupported override tags remain reported
//! through `cue.unsupported`.
//! PGS preserves premultiplied RGBA/source/destination/window placement, with
//! <=8 MiB borrowed pixels/frame and reusable 256x256 GL/staging tiles (256 KiB
//! each). Tiles are copied/uploaded again when painting; no full bitmap clone,
//! retained track/pixel borrow, per-frame giant upload allocation or hidden GPU
//! cache keyed by potentially stale source IDs. Up to 32 active cues, 32 KiB
//! caption text/1024 runs, 4096 caption tokens/64 lines, <=2 MiB retained caption
//! masks plus bounded reusable geometry; exceeding limits is an explicit error.
//! Font parsing/rasterization, EGL/GL driver calls and SurfaceFlinger transaction
//! submission cannot be forcibly cancelled. Only fence polling is nonblocking.
//! System callbacks may be delayed indefinitely; at most three normal callbacks
//! plus one reserved detach callback retain native refs. Drop never waits for
//! them, and they never touch GL or the owner. Android provides no cancellation
//! API for those callbacks: if it never calls back, their bounded refs remain.
//! This bound is per owner: repeated recreation during a permanent compositor
//! stall can accumulate retired owners, so the worker must bound recreation.
//! retire(self) releases GL/fonts on the render thread and returns a small
//! Send+Sync UiRetirement token; pending callbacks retain only required native
//! refs/AHBs (<=24 MiB per retired owner plus native/driver overhead). Limit token
//! retention/recreation, e.g. at most two retired tokens, not full GL/font owners.
//! is_detached acknowledges processed callbacks without waiting. Live/retired
//! owners coordinate EGL display lifetime; retiring one cannot terminate its
//! replacement's EGL context. Unrelated EGL users must not terminate that display.
//! The UI uses the original Apple TV sRGB tokens with a dark panel core beneath
//! glass so bright native video cannot wash out idle labels. Focus and press
//! feedback have finite lifetimes; held/settled controls request no idle frames.
//! Rounded materials/shadows are analytic passes, not offscreen blur textures.
//!
//! Chinese/ASCII fonts are prewarmed in new; accepted faces stay pinned without
//! duplicate TTC-file copies. Optional fallback faces exceeding four faces/32 MiB
//! use visible replacement boxes rather than repeatedly allocating large fonts.
//! Standard Rust/driver allocation failure may still abort (not every allocation
//! is fallible). Reset detaches asynchronously; it is not a presentation barrier.

use std::fmt;
use tvbox_subtitle::{
    ass::{Header, StyledCueDto},
    pgs::BitmapFrameDto,
    timeline::TextCueDto,
};

/// Video destination in physical ANativeWindow pixels, not script/raster pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubtitleRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Borrowed selected subtitle data; the painter does not load/lock/select tracks.
/// Text/ASS cue slices should be bounded and ASS must be layer/order sorted.
#[derive(Clone, Copy, Debug)]
pub enum SubtitleContent<'a> {
    None,
    Text(&'a [TextCueDto<'a>]),
    Ass {
        header: &'a Header,
        cues: &'a [StyledCueDto<'a>],
    },
    Bitmap(&'a BitmapFrameDto<'a>),
}

/// Independent of UI/business state. All borrows end when drawing returns.
/// Source/track IDs identify the caller's owners; generation identifies the
/// subtitle clock (not UiScene's independently changing UI generation).
/// DTOs from another generation or outside [start_ms,end_ms) are not painted.
#[derive(Clone, Copy, Debug)]
pub struct SubtitleOverlay<'a> {
    pub source_id: u64,
    pub track_id: u64,
    pub generation: u64,
    pub position_ms: u64,
    /// None means the complete physical window; use this for letterboxing.
    pub video_rect: Option<SubtitleRect>,
    /// User subtitle size multiplier. The value is bounded by the activity
    /// before it reaches the renderer and is applied to text and ASS scales.
    pub font_scale: f32,
    pub content: SubtitleContent<'a>,
}
impl SubtitleOverlay<'_> {
    pub const fn empty(generation: u64, position_ms: u64) -> Self {
        Self {
            source_id: 0,
            track_id: 0,
            generation,
            position_ms,
            video_rect: None,
            font_scale: 1.0,
            content: SubtitleContent::None,
        }
    }
    #[cfg(any(target_os = "android", test))]
    fn active(&self, generation: u64, start: u64, end: u64) -> bool {
        generation == self.generation && start <= self.position_ms && self.position_ms < end
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiError {
    InvalidWindow,
    InvalidSize,
    InvalidScene,
    WrongThread,
    Reset,
    Unsupported(&'static str),
    Native(&'static str, i32),
    Egl(&'static str, i32),
    Gl(&'static str, u32),
    Shader(String),
    Font(&'static str),
    MissingGlyph(char),
    Fence(&'static str),
    TextLimit,
    Subtitle(&'static str),
}
impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native UI: {self:?}")
    }
}
impl std::error::Error for UiError {}

/// Bound ONLY the SDR UI raster's memory while preserving window aspect ratio
/// to integer-pixel precision. This is not a video resolution limit and must
/// never supply MediaCodec format dimensions or resize the primary video window.
pub fn raster_size(width: u32, height: u32) -> Result<(u32, u32), UiError> {
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(UiError::InvalidSize);
    }
    let scale = (1920.0 / width as f64).min(1080.0 / height as f64).min(1.0);
    Ok((
        ((width as f64 * scale).floor() as u32).max(1),
        ((height as f64 * scale).floor() as u32).max(1),
    ))
}

#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}
#[cfg(any(target_os = "android", test))]
impl Rect {
    fn intersection(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self {
            x,
            y,
            w: (self.x + self.w).min(other.x + other.w).max(x) - x,
            h: (self.y + self.h).min(other.y + other.h).max(y) - y,
        }
    }
    fn inset(self, n: f32) -> Self {
        Self {
            x: self.x + n,
            y: self.y + n,
            w: (self.w - n * 2.0).max(0.0),
            h: (self.h - n * 2.0).max(0.0),
        }
    }
}

#[cfg(any(target_os = "android", test))]
fn subtitle_bounds(
    overlay: &SubtitleOverlay<'_>,
    physical: (u32, u32),
    raster: (u32, u32),
) -> Result<Rect, UiError> {
    let v = overlay.video_rect.unwrap_or(SubtitleRect {
        x: 0.0,
        y: 0.0,
        width: physical.0 as f32,
        height: physical.1 as f32,
    });
    if ![v.x, v.y, v.width, v.height].iter().all(|n| n.is_finite())
        || v.x < 0.0
        || v.y < 0.0
        || v.width <= 0.0
        || v.height <= 0.0
        || v.x + v.width > physical.0 as f32 + 0.5
        || v.y + v.height > physical.1 as f32 + 0.5
    {
        return Err(UiError::Subtitle("invalid video rectangle"));
    }
    let mut bytes = 0usize;
    let mut runs = 0usize;
    let mut add_text = |text: &str, count: usize| -> Result<(), UiError> {
        bytes = bytes.checked_add(text.len()).ok_or(UiError::TextLimit)?;
        runs = runs.checked_add(count).ok_or(UiError::TextLimit)?;
        if bytes > 32 * 1024 || runs > 1024 {
            Err(UiError::TextLimit)
        } else {
            Ok(())
        }
    };
    match overlay.content {
        SubtitleContent::None => {}
        SubtitleContent::Text(cues) => {
            if cues.len() > 32 {
                return Err(UiError::Subtitle("too many selected text cues"));
            }
            for cue in cues {
                if overlay.active(cue.generation, cue.start_ms, cue.end_ms) {
                    add_text(cue.text, 0)?;
                }
            }
        }
        SubtitleContent::Ass { cues, .. } => {
            if cues.len() > 32 {
                return Err(UiError::Subtitle("too many selected ASS cues"));
            }
            for cue in cues {
                if !overlay.active(cue.generation, cue.start_ms, cue.end_ms) {
                    continue;
                }
                add_text(cue.text, cue.runs.len())?;
                let mut end = 0;
                for run in cue.runs {
                    if run.start_byte as usize != end || cue.run_text(run).is_none() {
                        return Err(UiError::Subtitle("invalid ASS run boundaries"));
                    }
                    end = run.end_byte as usize;
                }
                if !cue.runs.is_empty() && end != cue.text.len() {
                    return Err(UiError::Subtitle("incomplete ASS runs"));
                }
            }
        }
        SubtitleContent::Bitmap(frame) => {
            if overlay.active(frame.generation, frame.start_ms, frame.end_ms) {
                if frame.canvas_width == 0 || frame.canvas_height == 0 || frame.plane_count() > 2 {
                    return Err(UiError::Subtitle("invalid PGS canvas/plane count"));
                }
                for plane in frame.planes() {
                    validate_bitmap_plane(&plane, frame.canvas_width, frame.canvas_height)?;
                    bytes = bytes
                        .checked_add(plane.pixels.len())
                        .ok_or(UiError::Subtitle("PGS byte overflow"))?;
                    if bytes > tvbox_subtitle::pgs::MAX_BITMAP_BYTES {
                        return Err(UiError::Subtitle("PGS exceeds 8 MiB"));
                    }
                }
            }
        }
    }
    let sx = raster.0 as f32 / physical.0 as f32;
    let sy = raster.1 as f32 / physical.1 as f32;
    Ok(Rect {
        x: v.x * sx,
        y: v.y * sy,
        w: v.width * sx,
        h: v.height * sy,
    })
}

#[cfg(any(target_os = "android", test))]
fn validate_bitmap_plane(
    plane: &tvbox_subtitle::pgs::BitmapPlaneDto<'_>,
    canvas_w: u16,
    canvas_h: u16,
) -> Result<(), UiError> {
    let fits = |r: tvbox_subtitle::pgs::Rect, w: u16, h: u16| {
        r.width > 0
            && r.height > 0
            && u32::from(r.x) + u32::from(r.width) <= u32::from(w)
            && u32::from(r.y) + u32::from(r.height) <= u32::from(h)
    };
    if plane.width == 0
        || plane.height == 0
        || !fits(plane.source, plane.width, plane.height)
        || !fits(plane.destination, canvas_w, canvas_h)
        || !fits(plane.window, canvas_w, canvas_h)
        || plane.stride < plane.width as usize * 4
    {
        return Err(UiError::Subtitle("invalid PGS geometry/stride"));
    }
    let required = (plane.height as usize - 1)
        .checked_mul(plane.stride)
        .and_then(|n| n.checked_add(plane.width as usize * 4))
        .ok_or(UiError::Subtitle("PGS byte overflow"))?;
    if required > plane.pixels.len() || plane.pixels.len() > tvbox_subtitle::pgs::MAX_BITMAP_BYTES {
        return Err(UiError::Subtitle("PGS pixels exceed bounds"));
    }
    Ok(())
}

#[cfg(target_os = "android")]
#[path = "font.rs"]
mod font;
#[cfg(target_os = "android")]
pub use android::{UiRenderer, UiRetirement};

#[cfg(target_os = "android")]
mod android {
    use super::{
        font::{FontCache, GlyphBitmap, GLYPH_SIDE},
        raster_size, Rect, SubtitleContent, SubtitleOverlay, UiError,
    };
    use crate::ui_layout::{UiLayout, UiRect, UiViewport};
    use crate::ui_scene::{CardStyle, SceneKind, UiScene};
    use std::ffi::{c_char, c_void, CStr};
    use std::marker::PhantomData;
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
    use std::ptr;
    use std::rc::Rc;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    use std::thread::{self, ThreadId};
    use tvbox_subtitle::{
        ass::{
            AssEffects, AssTransform, ClipRect, Layout as AssLayout, Margins, StyledRun, TextStyle,
            VectorPath,
        },
        StringArena,
    };

    type Handle = *mut c_void;
    type OnComplete = unsafe extern "C" fn(Handle, Handle);
    #[repr(C)]
    struct ARect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct BufferDesc {
        width: u32,
        height: u32,
        layers: u32,
        format: u32,
        usage: u64,
        stride: u32,
        rfu0: u32,
        rfu1: u64,
    }
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    extern "C" {
        fn poll(fds: *mut PollFd, count: usize, timeout: i32) -> i32;
    }
    #[link(name = "android")]
    extern "C" {
        fn ANativeWindow_acquire(window: Handle);
        fn ANativeWindow_release(window: Handle);
        fn ASurfaceControl_createFromWindow(window: Handle, name: *const c_char) -> Handle;
        fn ASurfaceControl_release(control: Handle);
        fn ASurfaceTransaction_create() -> Handle;
        fn ASurfaceTransaction_delete(transaction: Handle);
        fn ASurfaceTransaction_apply(transaction: Handle);
        fn ASurfaceTransaction_reparent(transaction: Handle, control: Handle, parent: Handle);
        fn ASurfaceTransaction_setOnComplete(
            transaction: Handle,
            context: Handle,
            callback: OnComplete,
        );
        fn ASurfaceTransaction_setBuffer(
            transaction: Handle,
            control: Handle,
            buffer: Handle,
            fence: i32,
        );
        fn ASurfaceTransaction_setVisibility(transaction: Handle, control: Handle, visibility: i8);
        fn ASurfaceTransaction_setZOrder(transaction: Handle, control: Handle, order: i32);
        fn ASurfaceTransaction_setGeometry(
            transaction: Handle,
            control: Handle,
            source: *const ARect,
            destination: *const ARect,
            transform: i32,
        );
        fn ASurfaceTransaction_setBufferTransparency(
            transaction: Handle,
            control: Handle,
            transparency: i8,
        );
        fn ASurfaceTransaction_setBufferDataSpace(
            transaction: Handle,
            control: Handle,
            dataspace: i32,
        );
        fn ASurfaceTransaction_setBufferAlpha(transaction: Handle, control: Handle, alpha: f32);
        fn ASurfaceTransactionStats_getPreviousReleaseFenceFd(
            stats: Handle,
            control: Handle,
        ) -> i32;
        fn ASurfaceTransactionStats_getASurfaceControls(
            stats: Handle,
            controls: *mut *mut Handle,
            count: *mut usize,
        );
        fn ASurfaceTransactionStats_releaseASurfaceControls(controls: *mut Handle);
        fn AHardwareBuffer_allocate(desc: *const BufferDesc, buffer: *mut Handle) -> i32;
        fn AHardwareBuffer_isSupported(desc: *const BufferDesc) -> i32;
        fn AHardwareBuffer_release(buffer: Handle);
    }

    // All extension functions are resolved and feature-checked, not assumed to
    // be exported NDK link symbols. EGLBoolean/GLboolean have different widths.
    type NativeClientBuffer = unsafe extern "C" fn(*const c_void) -> Handle;
    type CreateImage = unsafe extern "C" fn(Handle, Handle, u32, Handle, *const i32) -> Handle;
    type DestroyImage = unsafe extern "C" fn(Handle, Handle) -> u32;
    type ImageTarget = unsafe extern "C" fn(u32, Handle);
    type CreateSync = unsafe extern "C" fn(Handle, u32, *const i32) -> Handle;
    type DestroySync = unsafe extern "C" fn(Handle, Handle) -> u32;
    type DupFence = unsafe extern "C" fn(Handle, Handle) -> i32;
    struct Extensions {
        client: NativeClientBuffer,
        create_image: CreateImage,
        destroy_image: DestroyImage,
        target: ImageTarget,
        create_sync: Option<CreateSync>,
        destroy_sync: Option<DestroySync>,
        dup_fence: Option<DupFence>,
    }

    #[link(name = "EGL")]
    extern "C" {
        fn eglGetDisplay(display: Handle) -> Handle;
        fn eglInitialize(display: Handle, major: *mut i32, minor: *mut i32) -> u32;
        fn eglTerminate(display: Handle) -> u32;
        fn eglBindAPI(api: u32) -> u32;
        fn eglChooseConfig(
            display: Handle,
            attrs: *const i32,
            config: *mut Handle,
            size: i32,
            count: *mut i32,
        ) -> u32;
        fn eglCreateContext(
            display: Handle,
            config: Handle,
            shared: Handle,
            attrs: *const i32,
        ) -> Handle;
        fn eglDestroyContext(display: Handle, context: Handle) -> u32;
        fn eglCreatePbufferSurface(display: Handle, config: Handle, attrs: *const i32) -> Handle;
        fn eglDestroySurface(display: Handle, surface: Handle) -> u32;
        fn eglMakeCurrent(display: Handle, draw: Handle, read: Handle, context: Handle) -> u32;
        fn eglQueryString(display: Handle, name: i32) -> *const c_char;
        fn eglGetProcAddress(name: *const c_char) -> Option<unsafe extern "C" fn()>;
        fn eglGetError() -> i32;
    }
    #[link(name = "GLESv2")]
    extern "C" {
        fn glGetString(name: u32) -> *const u8;
        fn glGetError() -> u32;
        fn glGetIntegerv(name: u32, value: *mut i32);
        fn glGenTextures(count: i32, textures: *mut u32);
        fn glDeleteTextures(count: i32, textures: *const u32);
        fn glBindTexture(target: u32, texture: u32);
        fn glTexParameteri(target: u32, name: u32, value: i32);
        fn glTexImage2D(
            target: u32,
            level: i32,
            internal: i32,
            width: i32,
            height: i32,
            border: i32,
            format: u32,
            kind: u32,
            pixels: *const c_void,
        );
        fn glTexSubImage2D(
            target: u32,
            level: i32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            format: u32,
            kind: u32,
            pixels: *const c_void,
        );
        fn glPixelStorei(name: u32, value: i32);
        fn glActiveTexture(texture: u32);
        fn glGenFramebuffers(count: i32, buffers: *mut u32);
        fn glDeleteFramebuffers(count: i32, buffers: *const u32);
        fn glBindFramebuffer(target: u32, framebuffer: u32);
        fn glFramebufferTexture2D(
            target: u32,
            attachment: u32,
            texture_target: u32,
            texture: u32,
            level: i32,
        );
        fn glCheckFramebufferStatus(target: u32) -> u32;
        fn glViewport(x: i32, y: i32, width: i32, height: i32);
        fn glEnable(cap: u32);
        fn glDisable(cap: u32);
        fn glBlendFunc(source: u32, destination: u32);
        fn glScissor(x: i32, y: i32, width: i32, height: i32);
        fn glClearColor(r: f32, g: f32, b: f32, a: f32);
        fn glClear(mask: u32);
        fn glCreateShader(kind: u32) -> u32;
        fn glShaderSource(
            shader: u32,
            count: i32,
            strings: *const *const c_char,
            lengths: *const i32,
        );
        fn glCompileShader(shader: u32);
        fn glGetShaderiv(shader: u32, name: u32, value: *mut i32);
        fn glGetShaderInfoLog(shader: u32, size: i32, length: *mut i32, log: *mut c_char);
        fn glDeleteShader(shader: u32);
        fn glCreateProgram() -> u32;
        fn glAttachShader(program: u32, shader: u32);
        fn glBindAttribLocation(program: u32, index: u32, name: *const c_char);
        fn glLinkProgram(program: u32);
        fn glGetProgramiv(program: u32, name: u32, value: *mut i32);
        fn glGetProgramInfoLog(program: u32, size: i32, length: *mut i32, log: *mut c_char);
        fn glDeleteProgram(program: u32);
        fn glUseProgram(program: u32);
        fn glGetUniformLocation(program: u32, name: *const c_char) -> i32;
        fn glUniform1i(location: i32, value: i32);
        fn glUniform1f(location: i32, value: f32);
        fn glUniform2f(location: i32, x: f32, y: f32);
        fn glUniform4f(location: i32, x: f32, y: f32, z: f32, w: f32);
        fn glGenBuffers(count: i32, buffers: *mut u32);
        fn glDeleteBuffers(count: i32, buffers: *const u32);
        fn glBindBuffer(target: u32, buffer: u32);
        fn glBufferData(target: u32, size: isize, data: *const c_void, usage: u32);
        fn glEnableVertexAttribArray(index: u32);
        fn glVertexAttribPointer(
            index: u32,
            size: i32,
            kind: u32,
            normalized: u8,
            stride: i32,
            pointer: *const c_void,
        );
        fn glDrawArrays(mode: u32, first: i32, count: i32);
        fn glFlush();
    }
    const EGL_NONE: i32 = 0x3038;
    const TEXTURE: u32 = 0x0DE1;
    const FRAMEBUFFER: u32 = 0x8D40;
    const ALPHA: u32 = 0x1906;
    const BYTE: u32 = 0x1401;
    const SCISSOR: u32 = 0x0C11;

    fn egl_error(op: &'static str) -> UiError {
        UiError::Egl(op, unsafe { eglGetError() })
    }
    fn gl_check(op: &'static str) -> Result<(), UiError> {
        let error = unsafe { glGetError() };
        if error == 0 {
            Ok(())
        } else {
            Err(UiError::Gl(op, error))
        }
    }
    fn has_extension(list: *const c_char, name: &str) -> bool {
        if list.is_null() {
            return false;
        }
        unsafe { CStr::from_ptr(list) }
            .to_bytes()
            .split(|byte| byte.is_ascii_whitespace())
            .any(|extension| extension == name.as_bytes())
    }
    impl Extensions {
        fn load(display: Handle) -> Result<Self, UiError> {
            let list = unsafe { eglQueryString(display, 0x3055) };
            for name in [
                "EGL_ANDROID_get_native_client_buffer",
                "EGL_ANDROID_image_native_buffer",
                "EGL_KHR_image_base",
                "EGL_KHR_fence_sync",
            ] {
                if !has_extension(list, name) {
                    return Err(UiError::Unsupported(name));
                }
            }
            let native_fence = has_extension(list, "EGL_ANDROID_native_fence_sync");
            if !has_extension(unsafe { glGetString(0x1F03) }.cast(), "GL_OES_EGL_image") {
                return Err(UiError::Unsupported("GL_OES_EGL_image"));
            }
            macro_rules! entry {
                ($name:literal, $ty:ty) => {{
                    let function =
                        unsafe { eglGetProcAddress(concat!($name, "\0").as_ptr().cast()) }
                            .ok_or(UiError::Unsupported($name))?;
                    // Function pointer ABI is taken from the public NDK header.
                    unsafe { std::mem::transmute::<unsafe extern "C" fn(), $ty>(function) }
                }};
            }
            Ok(Self {
                client: entry!("eglGetNativeClientBufferANDROID", NativeClientBuffer),
                create_image: entry!("eglCreateImageKHR", CreateImage),
                destroy_image: entry!("eglDestroyImageKHR", DestroyImage),
                target: entry!("glEGLImageTargetTexture2DOES", ImageTarget),
                create_sync: Some(entry!("eglCreateSyncKHR", CreateSync)),
                destroy_sync: Some(entry!("eglDestroySyncKHR", DestroySync)),
                dup_fence: if native_fence {
                    unsafe { eglGetProcAddress(b"eglDupNativeFenceFDANDROID\0".as_ptr().cast()) }
                        .map(|function| unsafe {
                            std::mem::transmute::<unsafe extern "C" fn(), DupFence>(function)
                        })
                } else {
                    None
                },
            })
        }
    }

    struct NativeRefs {
        window: Handle,
        control: Handle,
        pending: AtomicUsize,
    }
    // Only immutable handles/reference counts are shared with callbacks. Native
    // reference release is thread-safe; GL and AFontMatcher are never in here.
    unsafe impl Send for NativeRefs {}
    unsafe impl Sync for NativeRefs {}
    impl NativeRefs {
        unsafe fn new(window: Handle) -> Result<Arc<Self>, UiError> {
            if window.is_null() {
                return Err(UiError::InvalidWindow);
            }
            unsafe { ANativeWindow_acquire(window) };
            let control = unsafe {
                ASurfaceControl_createFromWindow(window, b"TVBox native SDR UI\0".as_ptr().cast())
            };
            if control.is_null() {
                unsafe { ANativeWindow_release(window) };
                return Err(UiError::Native("ASurfaceControl_createFromWindow", -1));
            }
            // API29 lacks ASurfaceControl_acquire (API31). Arc retains the single
            // original create reference, including for all completion callbacks.
            Ok(Arc::new(Self {
                window,
                control,
                pending: AtomicUsize::new(0),
            }))
        }
    }
    impl Drop for NativeRefs {
        fn drop(&mut self) {
            unsafe {
                ASurfaceControl_release(self.control);
                ANativeWindow_release(self.window);
            }
        }
    }

    enum BufferState {
        Free,
        InUse,
        ReleaseFence(OwnedFd),
        Failed,
    }
    struct SharedBuffer {
        raw: Handle,
        state: Mutex<BufferState>,
    }
    unsafe impl Send for SharedBuffer {}
    unsafe impl Sync for SharedBuffer {}
    impl Drop for SharedBuffer {
        fn drop(&mut self) {
            unsafe { AHardwareBuffer_release(self.raw) }
        }
    }
    impl SharedBuffer {
        fn reusable(&self) -> Result<bool, UiError> {
            let mut state = self
                .state
                .lock()
                .map_err(|_| UiError::Fence("buffer state poisoned"))?;
            match &*state {
                BufferState::Free => Ok(true),
                BufferState::InUse => Ok(false),
                BufferState::Failed => Err(UiError::Fence(
                    "completion did not include valid release stats",
                )),
                BufferState::ReleaseFence(fd) => {
                    let mut poll_fd = PollFd {
                        fd: fd.as_raw_fd(),
                        events: 1,
                        revents: 0,
                    };
                    let result = unsafe { poll(&mut poll_fd, 1, 0) };
                    if result < 0 {
                        if std::io::Error::last_os_error().raw_os_error() == Some(4) {
                            return Ok(false);
                        }
                        return Err(UiError::Fence("release fence poll failed"));
                    }
                    // POLLERR/HUP/NVAL is NOT proof that compositor reads ended.
                    if poll_fd.revents & (8 | 16 | 32) != 0 {
                        return Err(UiError::Fence("invalid release fence"));
                    }
                    if result > 0 && poll_fd.revents & 1 != 0 {
                        *state = BufferState::Free; // closes the OwnedFd exactly once
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                }
            }
        }
    }

    struct Transaction(Handle);
    impl Transaction {
        fn new() -> Result<Self, UiError> {
            let raw = unsafe { ASurfaceTransaction_create() };
            if raw.is_null() {
                Err(UiError::Native("ASurfaceTransaction_create", -1))
            } else {
                Ok(Self(raw))
            }
        }
        fn complete(
            &self,
            refs: &Arc<NativeRefs>,
            previous: Option<Arc<SharedBuffer>>,
            current: Option<Arc<SharedBuffer>>,
        ) {
            let callback = Box::new(Completion {
                refs: refs.clone(),
                previous,
                _current: current,
            });
            refs.pending.fetch_add(1, Ordering::AcqRel);
            unsafe {
                ASurfaceTransaction_setOnComplete(
                    self.0,
                    Box::into_raw(callback).cast(),
                    on_complete,
                );
            }
        }
        fn apply(&self) {
            unsafe { ASurfaceTransaction_apply(self.0) }
        }
    }
    impl Drop for Transaction {
        fn drop(&mut self) {
            unsafe { ASurfaceTransaction_delete(self.0) }
        }
    }

    struct Completion {
        refs: Arc<NativeRefs>,
        previous: Option<Arc<SharedBuffer>>,
        _current: Option<Arc<SharedBuffer>>,
    }
    unsafe extern "C" fn on_complete(context: Handle, stats: Handle) {
        // Native API invokes this once, on an arbitrary thread. No owner pointer,
        // borrowing, GL, waits, or panicking mutex unwraps may enter this callback.
        if context.is_null() {
            return;
        }
        let completion = unsafe { Box::from_raw(context.cast::<Completion>()) };
        if let Some(previous) = &completion.previous {
            let mut fence = None;
            let mut valid = false;
            if !stats.is_null() {
                let mut controls: *mut Handle = ptr::null_mut();
                let mut count = 0;
                unsafe {
                    ASurfaceTransactionStats_getASurfaceControls(stats, &mut controls, &mut count)
                };
                if !controls.is_null() {
                    // getPreviousReleaseFenceFd is only legal for a surface in
                    // these stats; do not blindly query a removed/absent handle.
                    for index in 0..count {
                        if unsafe { *controls.add(index) } == completion.refs.control {
                            let raw = unsafe {
                                ASurfaceTransactionStats_getPreviousReleaseFenceFd(
                                    stats,
                                    completion.refs.control,
                                )
                            };
                            if raw >= 0 {
                                fence = Some(unsafe { OwnedFd::from_raw_fd(raw) });
                            }
                            valid = raw >= -1;
                            break;
                        }
                    }
                    unsafe { ASurfaceTransactionStats_releaseASurfaceControls(controls) };
                }
            }
            if let Ok(mut state) = previous.state.lock() {
                if matches!(*state, BufferState::InUse) && valid {
                    *state = match fence {
                        Some(fd) => BufferState::ReleaseFence(fd),
                        None => BufferState::Free,
                    };
                } else {
                    *state = BufferState::Failed;
                }
            }
        }
        completion.refs.pending.fetch_sub(1, Ordering::AcqRel);
        // All native refs, including both AHBs and the primary window/control,
        // remain alive through stats access. Dropping them invokes no GL cleanup.
    }

    struct Slot {
        buffer: Arc<SharedBuffer>,
        image: Handle,
        texture: u32,
        framebuffer: u32,
    }
    struct Uniforms {
        screen: i32,
        rect: i32,
        color: i32,
        uv: i32,
        textured: i32,
        sampler: i32,
        slant: i32,
        bottom: i32,
        shape: i32,
        appearance: i32,
        effect: i32,
        clip: i32,
        transform: i32,
        origin: i32,
    }
    const BITMAP_TILE: usize = 256;
    struct CaptionGlyph {
        bitmap: Arc<GlyphBitmap>,
        style: TextStyle,
        x: f32,
        line: usize,
        sx: f32,
        sy: f32,
        advance: f32,
        border: [f32; 2],
        shadow: [f32; 2],
    }
    #[derive(Default)]
    struct CaptionLine {
        width: f32,
        height: f32,
        ascent: f32,
    }
    struct CaptionSpec<'a> {
        text: &'a str,
        runs: Option<&'a [StyledRun]>,
        arena: Option<&'a StringArena>,
        style: TextStyle,
        layout: AssLayout,
        scale: [f32; 2],
        video: Rect,
        scaled_border: bool,
        plain: bool,
        opacity: f32,
        offset: [f32; 2],
        clip: Option<Rect>,
        karaoke_progress: Option<f32>,
        rotation: [f32; 2],
        blur: f32,
        inverse_clip: bool,
        transform: Option<AssTransform>,
        transform_progress: f32,
        vector: Option<&'a VectorPath>,
    }

    #[derive(Clone, Copy, Debug, Default)]
    struct CaptionEffects<'a> {
        opacity: f32,
        offset: [f32; 2],
        clip: Option<Rect>,
        karaoke_progress: Option<f32>,
        rotation: [f32; 2],
        blur: f32,
        inverse_clip: bool,
        transform: Option<AssTransform>,
        transform_progress: f32,
        vector: Option<&'a VectorPath>,
    }

    fn interpolate_style(from: TextStyle, to: TextStyle, progress: f32) -> TextStyle {
        let mix = |a: f32, b: f32| a + (b - a) * progress;
        let channel = |a: u8, b: u8| mix(a as f32, b as f32).round().clamp(0.0, 255.0) as u8;
        let rgba = |a: tvbox_subtitle::ass::Rgba, b: tvbox_subtitle::ass::Rgba| {
            tvbox_subtitle::ass::Rgba {
                r: channel(a.r, b.r),
                g: channel(a.g, b.g),
                b: channel(a.b, b.b),
                a: channel(a.a, b.a),
            }
        };
        TextStyle {
            font: if progress < 0.5 { from.font } else { to.font },
            font_size: Some(mix(
                from.font_size.unwrap_or(20.0),
                to.font_size.unwrap_or(20.0),
            )),
            primary: rgba(from.primary, to.primary),
            secondary: rgba(from.secondary, to.secondary),
            outline: rgba(from.outline, to.outline),
            background: rgba(from.background, to.background),
            bold: if progress < 0.5 { from.bold } else { to.bold },
            italic: if progress < 0.5 {
                from.italic
            } else {
                to.italic
            },
            underline: if progress < 0.5 {
                from.underline
            } else {
                to.underline
            },
            strikeout: if progress < 0.5 {
                from.strikeout
            } else {
                to.strikeout
            },
            scale_x: mix(from.scale_x, to.scale_x),
            scale_y: mix(from.scale_y, to.scale_y),
            spacing: mix(from.spacing, to.spacing),
            rotation_z: mix(from.rotation_z, to.rotation_z),
            border_x: mix(from.border_x, to.border_x),
            border_y: mix(from.border_y, to.border_y),
            shadow_x: mix(from.shadow_x, to.shadow_x),
            shadow_y: mix(from.shadow_y, to.shadow_y),
            border_style: if progress < 0.5 {
                from.border_style
            } else {
                to.border_style
            },
        }
    }

    fn effect_alpha(effects: &AssEffects, elapsed: u64, duration: u64) -> f32 {
        let mut alpha = 1.0f32;
        if effects.fade_in_ms > 0 {
            alpha = alpha.min((elapsed as f32 / effects.fade_in_ms as f32).clamp(0.0, 1.0));
        }
        if effects.fade_out_ms > 0 {
            let remaining = duration.saturating_sub(elapsed);
            alpha = alpha.min((remaining as f32 / effects.fade_out_ms as f32).clamp(0.0, 1.0));
        }
        if let Some([a1, a2, a3, t1, t2, t3, t4]) = effects.fade {
            let transparent = if elapsed <= u64::from(t1) {
                a1 as f32
            } else if elapsed <= u64::from(t2) {
                let span = u64::from(t2.saturating_sub(t1)).max(1);
                a1 as f32
                    + (a2 as f32 - a1 as f32)
                        * (elapsed.saturating_sub(u64::from(t1)) as f32 / span as f32)
            } else if elapsed <= u64::from(t3) {
                a2 as f32
            } else if elapsed <= u64::from(t4) {
                let span = u64::from(t4.saturating_sub(t3)).max(1);
                a2 as f32
                    + (a3 as f32 - a2 as f32)
                        * (elapsed.saturating_sub(u64::from(t3)) as f32 / span as f32)
            } else {
                a3 as f32
            };
            alpha = alpha.min((1.0 - transparent / 255.0).clamp(0.0, 1.0));
        }
        alpha.clamp(0.0, 1.0)
    }

    fn caption_effects(
        effects: &AssEffects,
        position_ms: u64,
        start_ms: u64,
        end_ms: u64,
        video: Rect,
        res_x: u32,
        res_y: u32,
    ) -> CaptionEffects<'_> {
        let duration = end_ms.saturating_sub(start_ms).max(1);
        let elapsed = position_ms.saturating_sub(start_ms).min(duration);
        let opacity = effect_alpha(effects, elapsed, duration);
        let offset = effects.motion.map_or([0.0, 0.0], |motion| {
            let from = motion.from;
            let to = motion.to;
            let start = u64::from(motion.start_ms.unwrap_or(0));
            let end = u64::from(motion.end_ms.unwrap_or(duration as u32).max(start as u32));
            let progress = if end == start {
                1.0
            } else {
                (elapsed.saturating_sub(start) as f32 / (end - start) as f32).clamp(0.0, 1.0)
            };
            [
                (from.x + (to.x - from.x) * progress) * video.w / res_x as f32,
                (from.y + (to.y - from.y) * progress) * video.h / res_y as f32,
            ]
        });
        let clip = effects.clip.map(|clip: ClipRect| {
            let x1 = clip.x1.min(clip.x2).max(0.0) * video.w / res_x as f32 + video.x;
            let y1 = clip.y1.min(clip.y2).max(0.0) * video.h / res_y as f32 + video.y;
            let x2 = clip.x1.max(clip.x2).min(res_x as f32) * video.w / res_x as f32 + video.x;
            let y2 = clip.y1.max(clip.y2).min(res_y as f32) * video.h / res_y as f32 + video.y;
            Rect {
                x: x1,
                y: y1,
                w: (x2 - x1).max(0.0),
                h: (y2 - y1).max(0.0),
            }
        });
        let karaoke_total: u64 = effects
            .karaoke
            .iter()
            .map(|(_, centiseconds)| u64::from(*centiseconds) * 10)
            .sum();
        let karaoke_progress =
            (karaoke_total > 0).then(|| (elapsed as f32 / karaoke_total as f32).clamp(0.0, 1.0));
        let transform_progress = effects.transform.map_or(1.0, |transform| {
            let start = u64::from(transform.start_ms);
            let end = if transform.end_ms == u32::MAX {
                duration
            } else {
                u64::from(transform.end_ms).min(duration)
            };
            let progress = if end <= start {
                f32::from(elapsed >= end)
            } else {
                elapsed.saturating_sub(start) as f32 / (end - start) as f32
            };
            progress
                .clamp(0.0, 1.0)
                .powf(transform.acceleration.max(0.01))
        });
        CaptionEffects {
            opacity,
            offset,
            clip,
            karaoke_progress,
            rotation: [
                effects.rotation_x.to_radians(),
                effects.rotation_y.to_radians(),
            ],
            blur: effects.blur.clamp(0.0, 8.0),
            inverse_clip: effects.inverse_clip,
            transform: effects.transform,
            transform_progress,
            vector: effects.vector.as_ref(),
        }
    }
    struct DisplayState {
        handle: usize,
        owners: usize,
    }
    static DISPLAY: Mutex<DisplayState> = Mutex::new(DisplayState {
        handle: 0,
        owners: 0,
    });
    fn acquire_display() -> Result<Handle, UiError> {
        let mut state = DISPLAY
            .lock()
            .map_err(|_| UiError::Native("EGL display guard poisoned", -1))?;
        if state.owners == 0 {
            let display = unsafe { eglGetDisplay(ptr::null_mut()) };
            if display.is_null() {
                return Err(egl_error("eglGetDisplay"));
            }
            if unsafe { eglInitialize(display, ptr::null_mut(), ptr::null_mut()) } == 0 {
                return Err(egl_error("eglInitialize"));
            }
            state.handle = display as usize;
        }
        state.owners = state
            .owners
            .checked_add(1)
            .ok_or(UiError::Native("EGL owner count overflow", -1))?;
        Ok(state.handle as Handle)
    }
    fn release_display(display: Handle) {
        if let Ok(mut state) = DISPLAY.lock() {
            if state.handle == display as usize && state.owners > 0 {
                state.owners -= 1;
                if state.owners == 0 {
                    unsafe {
                        eglTerminate(display);
                    }
                    state.handle = 0;
                }
            }
        }
    }
    // Retired and replacement owners share EGL_DEFAULT_DISPLAY. Coordinate one
    // initialize/last terminate rather than terminating a replacement's context
    // when a retired renderer is finally dropped. No callback owns this guard.
    const MAX_POSTER_TEXTURES: usize = 24; // < 8 MiB at the maximum decoded size
    struct PosterTexture {
        texture: u32,
        poster: crate::poster::DecodedPoster,
        used: u64,
    }
    struct Gl {
        thread: ThreadId,
        display: Handle,
        initialized: bool,
        context: Handle,
        surface: Handle,
        ext: Option<Extensions>,
        slots: Vec<Slot>,
        program: u32,
        quad: u32,
        glyph_texture: u32,
        bitmap_texture: u32,
        poster_textures: Vec<PosterTexture>,
        poster_use: u64,
        focus_motion: crate::motion::FocusMotion,
        press_motion: crate::motion::PressMotion,
        page_motion: crate::motion::PageMotion,
        animating: bool,
        bitmap_scratch: Vec<u8>,
        caption_glyphs: Vec<CaptionGlyph>,
        caption_lines: Vec<CaptionLine>,
        caption_effect: [f32; 4],
        caption_clip: [f32; 4],
        caption_transform: [f32; 4],
        caption_origin: [f32; 2],
        uniforms: Uniforms,
        width: u32,
        height: u32,
        viewport: UiViewport,
    }
    impl Gl {
        fn new(width: u32, height: u32) -> Result<Self, UiError> {
            let mut gl = Self {
                thread: thread::current().id(),
                display: ptr::null_mut(),
                initialized: false,
                context: ptr::null_mut(),
                surface: ptr::null_mut(),
                ext: None,
                slots: Vec::with_capacity(3),
                program: 0,
                quad: 0,
                glyph_texture: 0,
                bitmap_texture: 0,
                poster_textures: Vec::with_capacity(MAX_POSTER_TEXTURES),
                poster_use: 0,
                focus_motion: crate::motion::FocusMotion::default(),
                press_motion: crate::motion::PressMotion::default(),
                page_motion: crate::motion::PageMotion::default(),
                animating: false,
                bitmap_scratch: Vec::new(),
                caption_glyphs: Vec::new(),
                caption_lines: Vec::new(),
                caption_effect: [0.0; 4],
                caption_clip: [0.0; 4],
                caption_transform: [0.0; 4],
                caption_origin: [-1.0; 2],
                uniforms: Uniforms {
                    screen: -1,
                    rect: -1,
                    color: -1,
                    uv: -1,
                    textured: -1,
                    sampler: -1,
                    slant: -1,
                    bottom: -1,
                    shape: -1,
                    appearance: -1,
                    effect: -1,
                    clip: -1,
                    transform: -1,
                    origin: -1,
                },
                width,
                height,
                viewport: UiViewport::new(width, height),
            };
            gl.display = acquire_display()?;
            gl.initialized = true;
            if unsafe { eglBindAPI(0x30A0) } == 0 {
                return Err(egl_error("eglBindAPI(OpenGL ES)"));
            }
            let attrs = [
                0x3033, 1, 0x3040, 4, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, EGL_NONE,
            ];
            let mut config = ptr::null_mut();
            let mut count = 0;
            if unsafe { eglChooseConfig(gl.display, attrs.as_ptr(), &mut config, 1, &mut count) }
                == 0
                || count == 0
            {
                return Err(egl_error("eglChooseConfig(pbuffer ES2 RGBA8)"));
            }
            gl.context = unsafe {
                eglCreateContext(
                    gl.display,
                    config,
                    ptr::null_mut(),
                    [0x3098, 2, EGL_NONE].as_ptr(),
                )
            };
            if gl.context.is_null() {
                return Err(egl_error("eglCreateContext"));
            }
            // The pbuffer is just a 1x1 current-context anchor. All UI pixels go
            // to hardware-buffer FBOs, never the primary window's buffer queue.
            gl.surface = unsafe {
                eglCreatePbufferSurface(
                    gl.display,
                    config,
                    [0x3057, 1, 0x3056, 1, EGL_NONE].as_ptr(),
                )
            };
            if gl.surface.is_null() {
                return Err(egl_error("eglCreatePbufferSurface"));
            }
            gl.current()?;
            gl.ext = Some(Extensions::load(gl.display)?);
            let mut texture_limit = 0;
            unsafe { glGetIntegerv(0x0D33, &mut texture_limit) };
            if texture_limit < width.max(height).max(GLYPH_SIDE) as i32 {
                return Err(UiError::Unsupported("GL_MAX_TEXTURE_SIZE"));
            }
            for _ in 0..3 {
                gl.add_slot()?;
            }
            gl.program = create_program()?;
            macro_rules! uniform {
                ($name:literal) => {{
                    let location = unsafe {
                        glGetUniformLocation(gl.program, concat!($name, "\0").as_ptr().cast())
                    };
                    if location < 0 {
                        return Err(UiError::Unsupported(concat!("shader uniform ", $name)));
                    }
                    location
                }};
            }
            gl.uniforms = Uniforms {
                screen: uniform!("screen"),
                rect: uniform!("rect"),
                color: uniform!("color"),
                uv: uniform!("uv_size"),
                textured: uniform!("textured"),
                sampler: uniform!("glyph"),
                slant: uniform!("slant"),
                bottom: uniform!("bottom_color"),
                shape: uniform!("shape"),
                appearance: uniform!("appearance"),
                effect: uniform!("effect"),
                clip: uniform!("clip_rect"),
                transform: uniform!("caption_transform"),
                origin: uniform!("caption_origin"),
            };
            let quad: [f32; 12] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0];
            unsafe {
                glGenBuffers(1, &mut gl.quad);
                glBindBuffer(0x8892, gl.quad);
                glBufferData(
                    0x8892,
                    std::mem::size_of_val(&quad) as isize,
                    quad.as_ptr().cast(),
                    0x88E4,
                );
                glGenTextures(1, &mut gl.glyph_texture);
                glBindTexture(TEXTURE, gl.glyph_texture);
                texture_parameters();
                glTexImage2D(
                    TEXTURE,
                    0,
                    ALPHA as i32,
                    GLYPH_SIDE as i32,
                    GLYPH_SIDE as i32,
                    0,
                    ALPHA,
                    BYTE,
                    ptr::null(),
                );
                glPixelStorei(0x0CF5, 1);
                glGenTextures(1, &mut gl.bitmap_texture);
                glBindTexture(TEXTURE, gl.bitmap_texture);
                texture_parameters();
                glTexImage2D(
                    TEXTURE,
                    0,
                    0x1908,
                    BITMAP_TILE as i32,
                    BITMAP_TILE as i32,
                    0,
                    0x1908,
                    BYTE,
                    ptr::null(),
                );
            }
            gl.bitmap_scratch
                .try_reserve_exact(BITMAP_TILE * BITMAP_TILE * 4)
                .map_err(|_| UiError::Subtitle("bitmap tile allocation failed"))?;
            gl.bitmap_scratch.resize(BITMAP_TILE * BITMAP_TILE * 4, 0);
            gl_check("initialize UI resources")?;
            Ok(gl)
        }
        fn current(&self) -> Result<(), UiError> {
            if thread::current().id() != self.thread {
                return Err(UiError::WrongThread);
            }
            if unsafe { eglMakeCurrent(self.display, self.surface, self.surface, self.context) }
                == 0
            {
                Err(egl_error("eglMakeCurrent(pbuffer)"))
            } else {
                Ok(())
            }
        }
        fn add_slot(&mut self) -> Result<(), UiError> {
            let desc = BufferDesc {
                width: self.width,
                height: self.height,
                layers: 1,
                format: 1,
                usage: (1 << 8) | (1 << 9) | (1 << 11),
                stride: 0,
                rfu0: 0,
                rfu1: 0,
            };
            if unsafe { AHardwareBuffer_isSupported(&desc) } != 1 {
                return Err(UiError::Unsupported(
                    "RGBA8 GPU framebuffer/composer AHardwareBuffer",
                ));
            }
            let mut buffer = ptr::null_mut();
            let result = unsafe { AHardwareBuffer_allocate(&desc, &mut buffer) };
            if result != 0 || buffer.is_null() {
                return Err(UiError::Native("AHardwareBuffer_allocate", result));
            }
            self.slots.push(Slot {
                buffer: Arc::new(SharedBuffer {
                    raw: buffer,
                    state: Mutex::new(BufferState::Free),
                }),
                image: ptr::null_mut(),
                texture: 0,
                framebuffer: 0,
            });
            let slot = self
                .slots
                .last_mut()
                .ok_or(UiError::Native("buffer slot missing", -1))?;
            let ext = self
                .ext
                .as_ref()
                .ok_or(UiError::Unsupported("EGL image extensions"))?;
            let client = unsafe { (ext.client)(buffer) };
            if client.is_null() {
                return Err(egl_error("eglGetNativeClientBufferANDROID"));
            }
            slot.image = unsafe {
                (ext.create_image)(
                    self.display,
                    ptr::null_mut(),
                    0x3140,
                    client,
                    [0x30D2, 1, EGL_NONE].as_ptr(),
                )
            };
            if slot.image.is_null() {
                return Err(egl_error("eglCreateImageKHR(AHardwareBuffer)"));
            }
            unsafe {
                glGenTextures(1, &mut slot.texture);
                glBindTexture(TEXTURE, slot.texture);
                texture_parameters();
                (ext.target)(TEXTURE, slot.image);
                glGenFramebuffers(1, &mut slot.framebuffer);
                glBindFramebuffer(FRAMEBUFFER, slot.framebuffer);
                glFramebufferTexture2D(FRAMEBUFFER, 0x8CE0, TEXTURE, slot.texture, 0);
            }
            let status = unsafe { glCheckFramebufferStatus(FRAMEBUFFER) };
            if status != 0x8CD5 {
                return Err(UiError::Gl("AHardwareBuffer FBO incomplete", status));
            }
            gl_check("import AHardwareBuffer FBO")
        }
        fn acquire_fence(&self) -> Result<Option<OwnedFd>, UiError> {
            let Some(ext) = self.ext.as_ref() else {
                unsafe { glFlush() };
                return Ok(None);
            };
            let (Some(create_sync), Some(dup_fence), Some(destroy_sync)) =
                (ext.create_sync, ext.dup_fence, ext.destroy_sync)
            else {
                // API 29 TV drivers commonly omit EGL_ANDROID_native_fence_sync
                // while still supporting the AHardwareBuffer image path. The
                // commands are ordered by glFlush and SurfaceControl accepts
                // -1 as an already-signaled acquire fence.
                unsafe { glFlush() };
                return Ok(None);
            };
            let sync = unsafe { create_sync(self.display, 0x3144, [EGL_NONE].as_ptr()) };
            if sync.is_null() {
                unsafe { glFlush() };
                return Ok(None);
            }
            unsafe { glFlush() };
            let fence = unsafe { dup_fence(self.display, sync) };
            unsafe { destroy_sync(self.display, sync) };
            if fence < 0 {
                // A missing/invalid native fence is safe after glFlush. The
                // transaction will use the already-signaled fence value -1.
                Ok(None)
            } else {
                Ok(Some(unsafe { OwnedFd::from_raw_fd(fence) }))
            }
        }
        fn paint(
            &mut self,
            slot: usize,
            scene: &UiScene,
            fonts: &mut FontCache,
            subtitles: Option<(&SubtitleOverlay<'_>, Rect)>,
        ) -> Result<(), UiError> {
            self.current()?;
            unsafe {
                glBindFramebuffer(FRAMEBUFFER, self.slots[slot].framebuffer);
                glViewport(0, 0, self.width as i32, self.height as i32);
                glDisable(SCISSOR);
                glDisable(0x0BD0); // dithering: deterministic RGBA8 UI
                                   // colors.xml: apple_tv_bg (#070B10). Background passes below
                                   // reproduce the original shell gradient and top/bottom scrims.
                glClearColor(0.0, 0.0, 0.0, if scene.overlay { 0.0 } else { 1.0 });
                glClear(0x4000);
                glEnable(0x0BE2);
                glBlendFunc(1, 0x0303); // ONE, ONE_MINUS_SRC_ALPHA (premultiplied)
                glUseProgram(self.program);
                glUniform2f(self.uniforms.screen, self.width as f32, self.height as f32);
                glUniform1i(self.uniforms.sampler, 0);
                glActiveTexture(0x84C0);
                glBindTexture(TEXTURE, self.glyph_texture);
                glBindBuffer(0x8892, self.quad);
                glEnableVertexAttribArray(0);
                glVertexAttribPointer(0, 2, 0x1406, 0, 0, ptr::null());
            }
            self.caption_effect = [0.0; 4];
            self.caption_clip = [0.0; 4];
            self.caption_transform = [0.0; 4];
            self.caption_origin = [-1.0; 2];
            self.paint_screen(scene, fonts)?;
            if let Some((overlay, video)) = subtitles {
                self.subtitles(fonts, overlay, video)?;
            }
            let page = self.page_motion.sample(scene, std::time::Instant::now());
            self.animating |= page.needs_frame;
            if page.progress < 1.0 {
                self.raw_quad(
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: self.width as f32,
                        h: self.height as f32,
                    },
                    [0.02, 0.04, 0.07, (1.0 - page.progress) * 0.72],
                    0,
                    1.0,
                    1.0,
                    0.0,
                );
            }
            unsafe { glDisable(SCISSOR) };
            gl_check("paint UI scene")
        }
        fn design_rect(&self, x: f32, y: f32, w: f32, h: f32, _s: f32) -> Rect {
            let rect = self.viewport.design_rect(x, y, w, h);
            Rect {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
            }
        }
        fn gradient(&self, rect: Rect, top: [f32; 4], bottom: [f32; 4], radius: f32) {
            unsafe {
                glDisable(SCISSOR);
                glUniform4f(
                    self.uniforms.bottom,
                    bottom[0],
                    bottom[1],
                    bottom[2],
                    bottom[3],
                );
                glUniform4f(self.uniforms.shape, rect.w, rect.h, radius, 0.0);
                glUniform4f(self.uniforms.appearance, 0.0, 1.0, 0.0, 0.0);
            }
            self.raw_quad(rect, top, 3, 1.0, 1.0, 0.0);
        }
        fn glass(&self, rect: Rect, focused: bool, progress: f32, radius: f32, s: f32) {
            self.glass_material(rect, focused, true, progress, 0.0, radius, s);
        }
        fn glass_material(
            &self,
            rect: Rect,
            active: bool,
            enabled: bool,
            progress: f32,
            pressure: f32,
            radius: f32,
            s: f32,
        ) {
            // The original panel and glass tokens are composed on the CPU, then
            // painted in one analytic pass. No blur texture or video sampling.
            let material = crate::ui_theme::Material::new(active, enabled);
            let (top, bottom) = (material.top, material.bottom);
            unsafe {
                glDisable(SCISSOR);
                glUniform4f(
                    self.uniforms.bottom,
                    bottom[0],
                    bottom[1],
                    bottom[2],
                    bottom[3],
                );
                glUniform4f(self.uniforms.shape, rect.w, rect.h, radius * s, 1.64 * s);
                glUniform4f(
                    self.uniforms.appearance,
                    if active && enabled { 1.0 } else { 0.0 },
                    progress,
                    s,
                    pressure,
                );
            }
            self.raw_quad(rect, top, 4, 1.0, 1.0, 0.0);
        }
        fn card_shadow(&self, rect: Rect, radius: f32, depth: f32, s: f32) {
            let lift = 1.0 + 3.0 * depth;
            self.gradient(
                Rect {
                    y: rect.y + lift * s,
                    ..rect
                },
                crate::ui_theme::alpha(crate::ui_theme::SHADOW, 0.14 + 0.08 * depth),
                crate::ui_theme::alpha(crate::ui_theme::SHADOW, 0.34 + 0.18 * depth),
                radius * s,
            );
        }
        fn poster(&mut self, poster: &crate::poster::DecodedPoster, area: Rect, radius: f32) {
            self.image(poster, area, radius, [1.0; 4], false);
        }
        fn image(
            &mut self,
            poster: &crate::poster::DecodedPoster,
            area: Rect,
            radius: f32,
            color: [f32; 4],
            mask: bool,
        ) {
            self.image_mode(poster, area, radius, color, mask, false);
        }
        /// Paint a background image edge to edge and crop the excess. Poster
        /// cards use contain sizing, while the wallpaper must cover the full
        /// window on portrait, ultrawide, and cutout displays.
        fn cover_image(
            &mut self,
            poster: &crate::poster::DecodedPoster,
            area: Rect,
            radius: f32,
            color: [f32; 4],
        ) {
            self.image_mode(poster, area, radius, color, false, true);
        }
        fn image_mode(
            &mut self,
            poster: &crate::poster::DecodedPoster,
            area: Rect,
            radius: f32,
            color: [f32; 4],
            mask: bool,
            cover: bool,
        ) {
            if !poster.validate() {
                return;
            }
            self.poster_use = self.poster_use.wrapping_add(1);
            let index = self.poster_textures.iter().position(|entry| {
                entry.poster.width == poster.width
                    && entry.poster.height == poster.height
                    && Arc::ptr_eq(&entry.poster.rgba, &poster.rgba)
            });
            let texture = if let Some(index) = index {
                self.poster_textures[index].used = self.poster_use;
                self.poster_textures[index].texture
            } else {
                let texture = if self.poster_textures.len() == MAX_POSTER_TEXTURES {
                    let Some(least) = self
                        .poster_textures
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, entry)| entry.used)
                        .map(|(i, _)| i)
                    else {
                        return;
                    };
                    self.poster_textures.swap_remove(least).texture
                } else {
                    let mut texture = 0;
                    unsafe {
                        glGenTextures(1, &mut texture);
                    }
                    texture
                };
                unsafe {
                    glBindTexture(TEXTURE, texture);
                    texture_parameters();
                    glTexParameteri(TEXTURE, 0x2801, 0x2601);
                    glTexParameteri(TEXTURE, 0x2800, 0x2601);
                    glTexImage2D(
                        TEXTURE,
                        0,
                        0x1908,
                        poster.width as i32,
                        poster.height as i32,
                        0,
                        0x1908,
                        BYTE,
                        poster.rgba.as_ptr().cast(),
                    );
                }
                self.poster_textures.push(PosterTexture {
                    texture,
                    poster: poster.clone(),
                    used: self.poster_use,
                });
                texture
            };
            // Retain each allocation with its texture: pointer reuse cannot
            // alias a new image, and settled/animation frames do not re-upload.
            unsafe {
                glDisable(SCISSOR);
                glBindTexture(TEXTURE, texture);
            }
            let fit = if cover {
                (area.w / poster.width as f32).max(area.h / poster.height as f32)
            } else {
                (area.w / poster.width as f32).min(area.h / poster.height as f32)
            };
            let w = poster.width as f32 * fit;
            let h = poster.height as f32 * fit;
            let rect = Rect {
                x: area.x + (area.w - w) * 0.5,
                y: area.y + (area.h - h) * 0.5,
                w,
                h,
            };
            unsafe {
                glUniform4f(self.uniforms.shape, rect.w, rect.h, radius, 0.0);
            }
            self.raw_quad(rect, color, if mask { 6 } else { 5 }, 1.0, 1.0, 0.0);
            unsafe {
                glBindTexture(TEXTURE, self.glyph_texture);
            }
        }
        fn left_aligned_text(
            &self,
            fonts: &mut FontCache,
            label: &str,
            rect: Rect,
            size: f32,
            color: [f32; 4],
            budget: &mut usize,
        ) -> Result<(), UiError> {
            self.single_line_text(fonts, label, rect, size, color, budget, 0.0)
        }
        fn centered_text(
            &self,
            fonts: &mut FontCache,
            label: &str,
            rect: Rect,
            size: f32,
            color: [f32; 4],
            budget: &mut usize,
        ) -> Result<(), UiError> {
            // Android's sans font has a taller ascent than its visible ink.
            // Center the ink inside button cards instead of centering the
            // ascent box, which otherwise leaves labels visibly high.
            let rect = Rect {
                y: rect.y + rect.h * 0.06,
                ..rect
            };
            self.single_line_text(fonts, label, rect, size, color, budget, 0.5)
        }
        fn right_aligned_text(
            &self,
            fonts: &mut FontCache,
            label: &str,
            rect: Rect,
            size: f32,
            color: [f32; 4],
            budget: &mut usize,
        ) -> Result<(), UiError> {
            self.single_line_text(fonts, label, rect, size, color, budget, 1.0)
        }
        fn single_line_text(
            &self,
            fonts: &mut FontCache,
            label: &str,
            rect: Rect,
            size: f32,
            color: [f32; 4],
            budget: &mut usize,
            alignment: f32,
        ) -> Result<(), UiError> {
            let pixels = size.round().clamp(8.0, 96.0) as u16;
            let inset = (8.0 * self.viewport.scale()).min(rect.w * 0.25);
            let available = (rect.w - inset * 2.0).max(0.0);
            let line = crate::ui_text::single_line(label, available, *budget, |character| {
                let glyph = fonts.glyph(if character == '\t' { ' ' } else { character }, pixels)?;
                Ok::<_, UiError>(crate::ui_text::GlyphMetrics {
                    advance: glyph.advance * if character == '\t' { 4.0 } else { 1.0 },
                    ascent: glyph.ascent,
                })
            })?;
            let rect = Rect {
                x: rect.x + inset + (available - line.width).max(0.0) * alignment,
                y: rect.y + (rect.h - (pixels as f32).max(line.ascent)).max(0.0) * 0.5,
                w: (rect.w - inset).min(line.width + 1.0).max(0.0),
                h: rect.h,
            };
            self.text(fonts, line.text, rect, pixels as f32, color, budget)?;
            if line.ellipsis {
                self.text(
                    fonts,
                    "…",
                    Rect {
                        x: rect.x + line.text_width,
                        w: (rect.w - line.text_width).max(0.0),
                        ..rect
                    },
                    pixels as f32,
                    color,
                    budget,
                )?;
            }
            Ok(())
        }
        fn paint_screen(&mut self, scene: &UiScene, fonts: &mut FontCache) -> Result<(), UiError> {
            let layout = UiLayout::for_viewport(self.viewport, scene);
            let s = layout.scale;
            let primary = crate::ui_theme::TEXT_PRIMARY;
            let secondary = crate::ui_theme::TEXT_SECONDARY;
            let screen = Rect {
                x: 0.0,
                y: 0.0,
                w: self.width as f32,
                h: self.height as f32,
            };
            if !scene.overlay || matches!(scene.kind, SceneKind::WebDav(_)) {
                if let Some(wallpaper) = &scene.wallpaper {
                    self.cover_image(wallpaper, screen, 0.0, [0.72, 0.72, 0.72, 1.0]);
                }
                let background = if scene.wallpaper.is_some() {
                    crate::ui_theme::alpha(crate::ui_theme::BACKGROUND, 0.64)
                } else {
                    crate::ui_theme::BACKGROUND
                };
                let background_secondary = if scene.wallpaper.is_some() {
                    crate::ui_theme::alpha(crate::ui_theme::BACKGROUND_SECONDARY, 0.68)
                } else {
                    crate::ui_theme::BACKGROUND_SECONDARY
                };
                self.gradient(screen, background, background_secondary, 0.0);
                self.gradient(
                    self.design_rect(0.0, 0.0, 1280.0, 260.0, s),
                    [8.0 / 255.0, 13.0 / 255.0, 18.0 / 255.0, 241.0 / 255.0],
                    [0.0; 4],
                    0.0,
                );
                self.gradient(
                    self.design_rect(0.0, 580.0, 1280.0, 140.0, s),
                    [0.0; 4],
                    [9.0 / 255.0, 13.0 / 255.0, 20.0 / 255.0, 243.0 / 255.0],
                    0.0,
                );
            }
            let now = std::time::Instant::now();
            let focus = self.focus_motion.sample(scene, now);
            let press = self.press_motion.sample(scene, now);
            self.animating = focus.needs_frame || press.needs_frame;
            if scene.overlay && !scene.controls_visible {
                return Ok(());
            }
            let mut budget = 4096;
            let progress = focus.progress;
            match &scene.kind {
                SceneKind::Home { clock_text, .. } => {
                    self.glass(
                        self.design_rect(48.0, 20.0, 1184.0, 70.0, s),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                    self.right_aligned_text(
                        fonts,
                        clock_text,
                        self.design_rect(1030.0, 34.0, 190.0, 44.0, s),
                        20.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                }
                SceneKind::Detail(header) => {
                    self.glass(
                        self.design_rect(40.0, 20.0, 1200.0, 360.0, s),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                    // The legacy detail layout gives the poster column 520
                    // design pixels and keeps a 24 pixel gap before the
                    // metadata column.  Keep these anchors identical so
                    // focus, preview and action buttons line up with the
                    // original XML on 1280x720 and scaled viewports.
                    let area = self.design_rect(60.0, 40.0, 520.0, 320.0, s);
                    self.gradient(
                        area,
                        [0.07, 0.10, 0.15, 1.0],
                        [0.04, 0.06, 0.09, 1.0],
                        16.0 * s,
                    );
                    if let Some(poster) = &header.poster {
                        self.poster(poster, area.inset(2.0 * s), 16.0 * s);
                    } else {
                        // Keep the detail header visually complete while a
                        // remote poster is loading or unavailable. The same
                        // bounded legacy video glyph is used by WebDAV rows.
                        self.image(
                            crate::icons::video_icon(),
                            area.inset(112.0 * s),
                            12.0 * s,
                            [0.72, 0.78, 0.86, 0.72],
                            true,
                        );
                    }
                    self.text(
                        fonts,
                        &scene.title,
                        self.design_rect(604.0, 40.0, 616.0, 48.0, s),
                        32.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    let mut x = 604.0;
                    for label in [
                        &header.site,
                        &header.year,
                        &header.area,
                        &header.language,
                        &header.genre,
                    ]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    {
                        let width = label
                            .chars()
                            .map(|c| if c.is_ascii() { 10.0 } else { 18.0 })
                            .sum::<f32>()
                            + 20.0;
                        if x + width > 1220.0 {
                            break;
                        }
                        let rect = self.design_rect(x, 96.0, width, 34.0, s);
                        self.glass(rect, false, 1.0, 8.0, s);
                        self.centered_text(fonts, label, rect, 18.0 * s, primary, &mut budget)?;
                        x += width + 8.0;
                    }
                    self.text(
                        fonts,
                        &format!("演员：{}", header.actor),
                        self.design_rect(604.0, 144.0, 616.0, 28.0, s),
                        20.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        &format!("导演：{}", header.director),
                        self.design_rect(604.0, 176.0, 616.0, 28.0, s),
                        20.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        &format!("内容简介：{}", header.desc),
                        self.design_rect(604.0, 212.0, 616.0, 68.0, s),
                        20.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                    self.glass(
                        self.design_rect(40.0, 398.0, 1200.0, 302.0, s),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                }
                SceneKind::Search { .. } => {
                    for (x, w) in [(36.0, 420.0), (476.0, 200.0), (696.0, 548.0)] {
                        self.glass(self.design_rect(x, 24.0, w, 672.0, s), false, 1.0, 26.0, s);
                    }
                    self.centered_text(
                        fonts,
                        "热词 | 历史",
                        self.design_rect(484.0, 44.0, 184.0, 38.0, s),
                        20.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        &scene.message,
                        self.design_rect(716.0, 32.0, 500.0, 40.0, s),
                        18.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                }
                SceneKind::Settings { .. } => {
                    self.glass(
                        self.design_rect(36.0, 24.0, 270.0, 672.0, s),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                    self.glass(
                        self.design_rect(326.0, 24.0, 918.0, 116.0, s),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                    self.text(
                        fonts,
                        "设置",
                        self.design_rect(60.0, 48.0, 220.0, 48.0, s),
                        32.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        "数据源、播放与界面设置",
                        self.design_rect(60.0, 94.0, 222.0, 28.0, s),
                        18.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                    if let SceneKind::Settings {
                        categories,
                        active_category,
                        ..
                    } = &scene.kind
                    {
                        for (index, label) in categories.iter().enumerate() {
                            let rect =
                                self.design_rect(60.0, 157.0 + index as f32 * 88.0, 222.0, 64.0, s);
                            let active = *active_category == index;
                            self.glass(rect, active, if active { 1.0 } else { 0.0 }, 18.0, s);
                            self.centered_text(
                                fonts,
                                label,
                                rect,
                                22.0 * s,
                                if active { primary } else { secondary },
                                &mut budget,
                            )?;
                        }
                    }
                    self.text(
                        fonts,
                        "通用设置",
                        self.design_rect(354.0, 44.0, 300.0, 42.0, s),
                        28.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        "数据源、播放和界面选项",
                        self.design_rect(354.0, 86.0, 850.0, 28.0, s),
                        18.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                }
                SceneKind::Live {
                    channel_number_osd,
                    current_channel,
                    snapshot_visible,
                    drawer_visible,
                    show_time,
                    show_net_speed,
                    clock_text,
                    network_speed_text,
                    ..
                } => {
                    if *snapshot_visible {
                        self.glass(
                            self.design_rect(0.0, 0.0, 1280.0, 720.0, s),
                            false,
                            0.95,
                            0.0,
                            s,
                        );
                        self.centered_text(
                            fonts,
                            "正在切换频道…",
                            self.design_rect(420.0, 324.0, 440.0, 48.0, s),
                            24.0 * s,
                            primary,
                            &mut budget,
                        )?;
                    }
                    if *drawer_visible {
                        self.glass(
                            // The legacy live drawer is the full-height left
                            // channel panel. Its group and channel rails are
                            // 220 and 340 design pixels wide, matching
                            // activity_live_play.xml.
                            self.design_rect(30.0, 18.0, 620.0, 684.0, s),
                            false,
                            1.0,
                            26.0,
                            s,
                        );
                    }
                    self.right_aligned_text(
                        fonts,
                        channel_number_osd,
                        self.design_rect(1080.0, 32.0, 150.0, 100.0, s),
                        60.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        current_channel,
                        self.design_rect(48.0, 34.0, 720.0, 46.0, s),
                        28.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    if *show_time {
                        self.right_aligned_text(
                            fonts,
                            clock_text,
                            self.design_rect(1030.0, 34.0, 190.0, 32.0, s),
                            18.0 * s,
                            secondary,
                            &mut budget,
                        )?;
                    }
                    if *show_net_speed && !network_speed_text.is_empty() {
                        self.right_aligned_text(
                            fonts,
                            network_speed_text,
                            self.design_rect(1030.0, 70.0, 190.0, 30.0, s),
                            16.0 * s,
                            secondary,
                            &mut budget,
                        )?;
                    }
                }
                SceneKind::Player(hud) => {
                    self.gradient(
                        self.design_rect(0.0, 0.0, 1280.0, 108.0, s),
                        [0.0, 0.0, 0.0, 0.78],
                        [0.0; 4],
                        0.0,
                    );
                    self.text(
                        fonts,
                        &hud.episode_title,
                        self.design_rect(20.0, 16.0, 880.0, 48.0, s),
                        24.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    let playback_badges = format!(
                        "{} {}  {}  {} {}",
                        hud.hdr_badge,
                        hud.resolution_badge,
                        hud.speed_label,
                        hud.aspect_label,
                        hud.subtitle_label
                    );
                    self.text(
                        fonts,
                        playback_badges.trim(),
                        self.design_rect(910.0, 16.0, 350.0, 44.0, s),
                        20.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    if !scene.message.is_empty() {
                        // Player status is used for bounded feedback such as
                        // brightness/volume changes, subtitle updates and
                        // retry notices. Keep it in the retained player HUD
                        // so it remains visible while the transport controls
                        // fade independently.
                        self.glass(
                            self.design_rect(360.0, 112.0, 560.0, 54.0, s),
                            false,
                            0.8,
                            18.0,
                            s,
                        );
                        self.centered_text(
                            fonts,
                            &scene.message,
                            self.design_rect(380.0, 122.0, 520.0, 34.0, s),
                            18.0 * s,
                            primary,
                            &mut budget,
                        )?;
                    }
                    self.gradient(
                        self.design_rect(0.0, 552.0, 1280.0, 168.0, s),
                        [0.0; 4],
                        [0.0, 0.0, 0.0, 0.9],
                        0.0,
                    );
                    // The legacy player always keeps the transport seekbar
                    // in its bottom controller. `screen_display` only toggles
                    // the top time/network OSD, so hiding this bar made touch
                    // seeking and the DPAD controller differ from the
                    // original whenever that setting was disabled.
                    let track = self.design_rect(150.0, 603.0, 980.0, 3.0, s);
                    self.rectangle(track, [0.7, 0.75, 0.8, 0.46]);
                    let fraction = if hud.duration_ms == 0 {
                        0.0
                    } else {
                        (hud.position_ms as f64 / hud.duration_ms as f64).clamp(0.0, 1.0) as f32
                    };
                    self.rectangle(
                        Rect {
                            w: track.w * fraction,
                            ..track
                        },
                        primary,
                    );
                    self.text(
                        fonts,
                        &format_time(hud.position_ms),
                        self.design_rect(40.0, 586.0, 100.0, 32.0, s),
                        20.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        &format_time(hud.duration_ms),
                        self.design_rect(1140.0, 586.0, 100.0, 32.0, s),
                        20.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    if hud.paused {
                        self.glass(
                            self.design_rect(480.0, 240.0, 320.0, 240.0, s),
                            false,
                            1.0,
                            26.0,
                            s,
                        );
                        self.centered_text(
                            fonts,
                            "暂停",
                            self.design_rect(500.0, 320.0, 280.0, 80.0, s),
                            30.0 * s,
                            primary,
                            &mut budget,
                        )?;
                    }
                }
                SceneKind::Dialog { body, image } => {
                    self.rectangle(screen, [0.0, 0.0, 0.0, 0.56]);
                    self.glass(
                        self.design_rect(280.0, 140.0, 720.0, 460.0, s),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                    self.text(
                        fonts,
                        &scene.title,
                        self.design_rect(312.0, 166.0, 656.0, 48.0, s),
                        30.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    if let Some(image) = image {
                        self.image(
                            image,
                            self.design_rect(312.0, 228.0, 300.0, 300.0, s),
                            8.0 * s,
                            [1.0; 4],
                            false,
                        );
                        self.text(
                            fonts,
                            body,
                            self.design_rect(580.0, 228.0, 376.0, 270.0, s),
                            22.0 * s,
                            secondary,
                            &mut budget,
                        )?;
                    } else {
                        self.text(
                            fonts,
                            body,
                            self.design_rect(312.0, 228.0, 656.0, 286.0, s),
                            22.0 * s,
                            secondary,
                            &mut budget,
                        )?;
                    }
                }
                SceneKind::AddressHistory(_) => {
                    self.rectangle(screen, [0.0, 0.0, 0.0, 0.56]);
                    self.glass(
                        self.design_rect(280.0, 88.0, 720.0, 544.0, s),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                    self.centered_text(
                        fonts,
                        &scene.title,
                        self.design_rect(310.0, 110.0, 660.0, 48.0, s),
                        26.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        &scene.message,
                        self.design_rect(310.0, 520.0, 660.0, 30.0, s),
                        16.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                }
                SceneKind::WebDav(browser) => {
                    self.text(
                        fonts,
                        &scene.title,
                        self.design_rect(160.0, 35.0, 800.0, 48.0, s),
                        30.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    self.left_aligned_text(
                        fonts,
                        &browser.path,
                        self.design_rect(40.0, 106.0, 1200.0, 28.0, s),
                        16.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                    self.centered_text(
                        fonts,
                        &scene.message,
                        self.design_rect(40.0, 145.0, 1200.0, 30.0, s),
                        20.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                    if !scene.footer.is_empty() {
                        // Loading is event-driven; no perpetual shimmer/idle frame loop.
                        self.gradient(
                            self.design_rect(40.0, 138.0, 1200.0, 3.0, s),
                            crate::ui_theme::TEXT_MUTED,
                            secondary,
                            1.0 * s,
                        );
                    }
                }
                SceneKind::Form(form) => {
                    self.rectangle(screen, [0.0, 0.0, 0.0, 0.56]);
                    self.glass(
                        self.design_rect(
                            130.0,
                            94.0,
                            1020.0,
                            if form.editing { 596.0 } else { 496.0 },
                            s,
                        ),
                        false,
                        1.0,
                        26.0,
                        s,
                    );
                    self.text(
                        fonts,
                        &scene.title,
                        self.design_rect(166.0, 110.0, 860.0, 38.0, s),
                        28.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    if !form.editing {
                        if form.kind == crate::ui_form::FormKind::Subscription {
                            self.text(
                                fonts,
                                &form.remote_address,
                                self.design_rect(170.0, 194.0, 300.0, 264.0, s),
                                20.0 * s,
                                secondary,
                                &mut budget,
                            )?;
                            self.text(
                                fonts,
                                "点播与直播独立确认；远程填写不会自动保存",
                                self.design_rect(500.0, 180.0, 590.0, 96.0, s),
                                20.0 * s,
                                secondary,
                                &mut budget,
                            )?;
                        } else {
                            self.text(
                                fonts,
                                &form.remote_address,
                                self.design_rect(166.0, 158.0, 920.0, 118.0, s),
                                18.0 * s,
                                secondary,
                                &mut budget,
                            )?;
                        }
                    }
                    for (index, field) in form.fields.iter().enumerate() {
                        self.text(
                            fonts,
                            &field.label,
                            self.design_rect(
                                if form.kind == crate::ui_form::FormKind::Subscription {
                                    524.0
                                } else {
                                    304.0
                                },
                                if form.editing {
                                    152.0 + index as f32 * 56.0
                                } else {
                                    302.0 + index as f32 * 68.0
                                },
                                92.0,
                                36.0,
                                s,
                            ),
                            20.0 * s,
                            primary,
                            &mut budget,
                        )?;
                    }
                    let message = if scene.message.is_empty()
                        && form.kind == crate::ui_form::FormKind::WebDav
                    {
                        "HTTP 默认 5244，HTTPS 默认 443，自动补齐 /dav/；填写后手动保存"
                    } else {
                        &scene.message
                    };
                    self.text(
                        fonts,
                        message,
                        self.design_rect(
                            170.0,
                            if form.editing { 326.0 } else { 478.0 },
                            if form.editing { 560.0 } else { 920.0 },
                            40.0,
                            s,
                        ),
                        18.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                }
                SceneKind::Grid => {
                    self.text(
                        fonts,
                        &scene.title,
                        self.design_rect(40.0, 28.0, 1200.0, 48.0, s),
                        32.0 * s,
                        primary,
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        &scene.message,
                        self.design_rect(40.0, 80.0, 1200.0, 36.0, s),
                        20.0 * s,
                        secondary,
                        &mut budget,
                    )?;
                }
            }
            for index in 0..scene.items.len() {
                let Some(area) = layout.rect(index) else {
                    continue;
                };
                let card = &scene.items[index];
                let mut rect = Rect {
                    x: area.x,
                    y: area.y,
                    w: area.w,
                    h: area.h,
                };
                let focused = index == scene.focus_index && card.enabled;
                let pressure = if press.index == Some(index) {
                    press.amount
                } else {
                    0.0
                };
                // Visual transforms do not change shared focus/hit rectangles.
                // Home cards keep the original gentle lift; press compresses
                // inward and therefore cannot make neighboring targets overlap.
                let grow = if focused && card.style == CardStyle::HomeAction {
                    0.025 * progress
                } else {
                    0.0
                } - 0.025 * pressure;
                if grow != 0.0 {
                    rect.x -= rect.w * grow * 0.5;
                    rect.y -= rect.h * grow * 0.5;
                    rect.w *= 1.0 + grow;
                    rect.h *= 1.0 + grow;
                }
                let selected_tab = card.enabled
                    && matches!(
                        card.style,
                        CardStyle::Tab
                            | CardStyle::EpisodeGroup
                            | CardStyle::LiveGroup
                            | CardStyle::AddressHistoryValue
                    )
                    && card.badge.is_some();
                let editing_field = card.enabled
                    && card.style == CardStyle::FormField
                    && matches!(&scene.kind, SceneKind::Form(form) if form.editing
                        && scene.items[..index].iter().filter(|card| card.style == CardStyle::FormField).count() == form.active_field);
                let active = focused || selected_tab || editing_field;
                let material = crate::ui_theme::Material::new(active, card.enabled);
                let radius = if card.style == CardStyle::Poster {
                    16.0
                } else {
                    26.0
                };
                let depth = (if focused { progress } else { 0.0 }) * (1.0 - pressure * 0.8);
                if card.style != CardStyle::HeaderAction || active || pressure > 0.0 {
                    self.card_shadow(rect, radius, depth, s);
                    self.glass_material(
                        rect,
                        active,
                        card.enabled,
                        if focused { progress } else { 1.0 },
                        pressure,
                        radius,
                        s,
                    );
                }
                let color = material.primary;
                if card.style == CardStyle::Poster {
                    if let Some(poster) = &card.poster {
                        self.poster(poster, rect.inset(4.0 * s), 12.0 * s);
                    } else {
                        self.image(
                            crate::icons::video_icon(),
                            rect.inset(42.0 * s),
                            12.0 * s,
                            [0.72, 0.78, 0.86, 0.72],
                            true,
                        );
                    }
                    self.gradient(
                        Rect {
                            y: rect.y + rect.h - 94.0 * s,
                            h: 94.0 * s,
                            ..rect
                        },
                        crate::ui_theme::alpha(crate::ui_theme::SHADOW, 0.82),
                        crate::ui_theme::alpha(crate::ui_theme::SHADOW, 0.94),
                        12.0 * s,
                    );
                    self.text(
                        fonts,
                        &card.title,
                        Rect {
                            x: rect.x + 10.0 * s,
                            y: rect.y + rect.h - 40.0 * s,
                            w: rect.w - 20.0 * s,
                            h: 32.0 * s,
                        },
                        22.0 * s,
                        if card.enabled {
                            primary
                        } else {
                            crate::ui_theme::TEXT_MUTED
                        },
                        &mut budget,
                    )?;
                    self.text(
                        fonts,
                        &card.subtitle,
                        Rect {
                            x: rect.x + 10.0 * s,
                            y: rect.y + rect.h - 72.0 * s,
                            w: rect.w - 20.0 * s,
                            h: 28.0 * s,
                        },
                        16.0 * s,
                        if card.enabled {
                            secondary
                        } else {
                            crate::ui_theme::TEXT_MUTED
                        },
                        &mut budget,
                    )?;
                    if let Some(badge) = &card.badge {
                        self.gradient(
                            Rect {
                                x: rect.x + 6.0 * s,
                                y: rect.y + 6.0 * s,
                                w: (rect.w - 12.0 * s).max(0.0),
                                h: 36.0 * s,
                            },
                            crate::ui_theme::alpha(crate::ui_theme::SHADOW, 0.82),
                            crate::ui_theme::alpha(crate::ui_theme::SHADOW, 0.82),
                            8.0 * s,
                        );
                        self.text(
                            fonts,
                            badge,
                            Rect {
                                x: rect.x + 10.0 * s,
                                y: rect.y + 10.0 * s,
                                w: rect.w - 20.0 * s,
                                h: 28.0 * s,
                            },
                            16.0 * s,
                            primary,
                            &mut budget,
                        )?;
                    }
                } else if card.style == CardStyle::DavEntry {
                    if card.badge.as_deref() == Some("目录") {
                        if let Some(icon) = crate::icons::home_icon("本地") {
                            self.image(
                                icon,
                                Rect {
                                    x: rect.x + 18.0 * s,
                                    y: rect.y + 20.0 * s,
                                    w: 36.0 * s,
                                    h: 36.0 * s,
                                },
                                0.0,
                                color,
                                true,
                            );
                        }
                    } else {
                        self.image(
                            crate::icons::video_icon(),
                            Rect {
                                x: rect.x + 18.0 * s,
                                y: rect.y + 20.0 * s,
                                w: 36.0 * s,
                                h: 36.0 * s,
                            },
                            0.0,
                            color,
                            true,
                        );
                    }
                    self.left_aligned_text(
                        fonts,
                        &card.title,
                        Rect {
                            x: rect.x + 68.0 * s,
                            y: rect.y,
                            w: (rect.w - 260.0 * s).max(0.0),
                            h: rect.h,
                        },
                        22.0 * s,
                        color,
                        &mut budget,
                    )?;
                    self.centered_text(
                        fonts,
                        &card.subtitle,
                        Rect {
                            x: rect.x + rect.w - 186.0 * s,
                            y: rect.y,
                            w: 164.0 * s,
                            h: rect.h,
                        },
                        16.0 * s,
                        material.secondary,
                        &mut budget,
                    )?;
                } else if card.style == CardStyle::FormField {
                    if let SceneKind::Form(form) = &scene.kind {
                        let field = scene.items[..index]
                            .iter()
                            .filter(|card| card.style == CardStyle::FormField)
                            .count();
                        if let Some(field) = form.fields.get(field) {
                            self.centered_text(
                                fonts,
                                if field.value.is_empty() {
                                    &field.hint
                                } else {
                                    &field.value
                                },
                                rect,
                                20.0 * s,
                                if field.value.is_empty() && !active {
                                    crate::ui_theme::TEXT_MUTED
                                } else {
                                    color
                                },
                                &mut budget,
                            )?;
                        }
                    }
                } else if card.style == CardStyle::SearchInput {
                    let label = match &scene.kind {
                        SceneKind::Search { keyword, .. } if !keyword.is_empty() => {
                            keyword.as_str()
                        }
                        _ => card.title.as_str(),
                    };
                    self.centered_text(fonts, label, rect, 20.0 * s, color, &mut budget)?;
                } else if card.style == CardStyle::HeaderAction {
                    // tvName in the legacy home layout is a non-focusable
                    // left-aligned title inside the top glass bar.
                    self.left_aligned_text(
                        fonts,
                        &card.title,
                        rect,
                        30.0 * s,
                        primary,
                        &mut budget,
                    )?;
                } else if card.style == CardStyle::HomeAction {
                    if let Some(icon) = crate::icons::home_icon(&card.title) {
                        let tint = material.primary;
                        self.image(
                            icon,
                            Rect {
                                x: rect.x + 14.0 * s,
                                y: rect.y + (rect.h - 40.0 * s) * 0.5,
                                w: 40.0 * s,
                                h: 40.0 * s,
                            },
                            0.0,
                            tint,
                            active || !card.enabled,
                        );
                    }
                    self.centered_text(
                        fonts,
                        &card.title,
                        Rect {
                            x: rect.x + 62.0 * s,
                            y: rect.y,
                            w: (rect.w - 78.0 * s).max(0.0),
                            h: rect.h,
                        },
                        24.0 * s,
                        color,
                        &mut budget,
                    )?;
                } else if !card.subtitle.is_empty()
                    && matches!(
                        card.style,
                        CardStyle::SettingTile | CardStyle::GlassButton | CardStyle::FilterAction
                    )
                {
                    self.centered_text(
                        fonts,
                        &card.title,
                        Rect {
                            x: rect.x + 14.0 * s,
                            y: rect.y + 8.0 * s,
                            w: rect.w - 28.0 * s,
                            h: 34.0 * s,
                        },
                        22.0 * s,
                        color,
                        &mut budget,
                    )?;
                    self.centered_text(
                        fonts,
                        &card.subtitle,
                        Rect {
                            x: rect.x + 14.0 * s,
                            y: rect.y + 46.0 * s,
                            w: rect.w - 28.0 * s,
                            h: (rect.h - 52.0 * s).max(24.0 * s),
                        },
                        18.0 * s,
                        material.secondary,
                        &mut budget,
                    )?;
                } else {
                    self.centered_text(
                        fonts,
                        &card.title,
                        rect,
                        if card.style == CardStyle::Tab {
                            22.0
                        } else {
                            20.0
                        } * s,
                        color,
                        &mut budget,
                    )?;
                }
            }
            if matches!(scene.kind, SceneKind::Home { .. }) && !scene.message.is_empty() {
                self.text(
                    fonts,
                    &scene.message,
                    self.design_rect(52.0, 634.0, 1176.0, 62.0, s),
                    20.0 * s,
                    secondary,
                    &mut budget,
                )?;
            }
            if !scene.footer.is_empty() {
                self.text(
                    fonts,
                    &scene.footer,
                    self.design_rect(40.0, 688.0, 1200.0, 28.0, s),
                    16.0 * s,
                    secondary,
                    &mut budget,
                )?;
            }
            Ok(())
        }
        fn subtitles(
            &mut self,
            fonts: &mut FontCache,
            overlay: &SubtitleOverlay<'_>,
            video: Rect,
        ) -> Result<(), UiError> {
            let mut budget = 4096usize;
            let mut stack = 0.0;
            match overlay.content {
                SubtitleContent::None => {}
                SubtitleContent::Text(cues) => {
                    for cue in cues {
                        if !overlay.active(cue.generation, cue.start_ms, cue.end_ms) {
                            continue;
                        }
                        let mut style = TextStyle::default();
                        style.font_size =
                            Some((video.h * 0.044 * overlay.font_scale).clamp(18.0, 96.0));
                        style.border_x = 1.5;
                        style.border_y = 1.5;
                        style.shadow_x = 1.0;
                        style.shadow_y = 1.0;
                        let mut layout = AssLayout::default();
                        layout.margins = Margins {
                            left: (video.w * 0.04) as u32,
                            right: (video.w * 0.04) as u32,
                            vertical: (video.h * 0.06 + stack) as u32,
                        };
                        if let Some(settings) = cue.settings {
                            for setting in settings.split_whitespace().take(32) {
                                if let Some(align) = setting.strip_prefix("align:") {
                                    layout.alignment = match align {
                                        "start" | "left" => 1,
                                        "end" | "right" => 3,
                                        _ => 2,
                                    };
                                }
                            }
                        }
                        stack += self.caption(
                            fonts,
                            CaptionSpec {
                                text: cue.text,
                                runs: None,
                                arena: None,
                                style,
                                layout,
                                scale: [1.0, 1.0],
                                video,
                                scaled_border: false,
                                plain: true,
                                opacity: 1.0,
                                offset: [0.0, 0.0],
                                clip: None,
                                karaoke_progress: None,
                                rotation: [0.0, 0.0],
                                blur: 0.0,
                                inverse_clip: false,
                                transform: None,
                                transform_progress: 1.0,
                                vector: None,
                            },
                            &mut budget,
                        )? + 4.0;
                    }
                }
                SubtitleContent::Ass { header, cues } => {
                    let res_x = header.play_res_x.unwrap_or(384);
                    let res_y = header.play_res_y.unwrap_or(288);
                    if res_x == 0 || res_y == 0 || res_x > 16384 || res_y > 16384 {
                        return Err(UiError::Subtitle("ASS script resolution outside bound"));
                    }
                    let scale = [
                        video.w / res_x as f32 * overlay.font_scale,
                        video.h / res_y as f32 * overlay.font_scale,
                    ];
                    for cue in cues {
                        if !overlay.active(cue.generation, cue.start_ms, cue.end_ms) {
                            continue;
                        }
                        let effects = caption_effects(
                            &cue.cue.effects,
                            overlay.position_ms,
                            cue.start_ms,
                            cue.end_ms,
                            video,
                            res_x,
                            res_y,
                        );
                        self.caption(
                            fonts,
                            CaptionSpec {
                                text: cue.text,
                                runs: Some(cue.runs),
                                arena: Some(cue.arena),
                                style: TextStyle::default(),
                                layout: cue.cue.layout,
                                scale,
                                video,
                                scaled_border: header.scaled_border_and_shadow,
                                plain: false,
                                opacity: effects.opacity,
                                offset: effects.offset,
                                clip: effects.clip,
                                karaoke_progress: effects.karaoke_progress,
                                rotation: effects.rotation,
                                blur: effects.blur,
                                inverse_clip: effects.inverse_clip,
                                transform: effects.transform,
                                transform_progress: effects.transform_progress,
                                vector: effects.vector,
                            },
                            &mut budget,
                        )?;
                    }
                }
                SubtitleContent::Bitmap(frame) => {
                    if !overlay.active(frame.generation, frame.start_ms, frame.end_ms) {
                        return Ok(());
                    }
                    let sx = video.w / frame.canvas_width as f32;
                    let sy = video.h / frame.canvas_height as f32;
                    unsafe {
                        glBindTexture(TEXTURE, self.bitmap_texture);
                    }
                    for plane in frame.planes() {
                        let clip = video.intersection(Rect {
                            x: video.x + plane.window.x as f32 * sx,
                            y: video.y + plane.window.y as f32 * sy,
                            w: plane.window.width as f32 * sx,
                            h: plane.window.height as f32 * sy,
                        });
                        if clip.w <= 0.0 || clip.h <= 0.0 {
                            continue;
                        }
                        self.scissor(clip);
                        let source = plane.source;
                        let x0 = source.x as usize;
                        let y0 = source.y as usize;
                        let right = x0 + source.width as usize;
                        let bottom = y0 + source.height as usize;
                        for y in (y0..bottom).step_by(BITMAP_TILE) {
                            let height = (bottom - y).min(BITMAP_TILE);
                            for x in (x0..right).step_by(BITMAP_TILE) {
                                let width = (right - x).min(BITMAP_TILE);
                                for row in 0..height {
                                    let offset = (y + row) * plane.stride + x * 4;
                                    let destination = row * width * 4;
                                    // Only a bounded tile is copied. No complete frame,
                                    // crop bitmap or DTO/track pixels are cloned.
                                    self.bitmap_scratch[destination..destination + width * 4]
                                        .copy_from_slice(&plane.pixels[offset..offset + width * 4]);
                                }
                                unsafe {
                                    glTexSubImage2D(
                                        TEXTURE,
                                        0,
                                        0,
                                        0,
                                        width as i32,
                                        height as i32,
                                        0x1908,
                                        BYTE,
                                        self.bitmap_scratch.as_ptr().cast(),
                                    );
                                }
                                let tx = plane.destination.width as f32 / source.width as f32;
                                let ty = plane.destination.height as f32 / source.height as f32;
                                let rect = Rect {
                                    x: video.x
                                        + (plane.destination.x as f32 + (x - x0) as f32 * tx) * sx,
                                    y: video.y
                                        + (plane.destination.y as f32 + (y - y0) as f32 * ty) * sy,
                                    w: width as f32 * tx * sx,
                                    h: height as f32 * ty * sy,
                                };
                                self.raw_quad(
                                    rect,
                                    [1.0; 4],
                                    2,
                                    width as f32 / BITMAP_TILE as f32,
                                    height as f32 / BITMAP_TILE as f32,
                                    0.0,
                                );
                            }
                        }
                    }
                    unsafe {
                        glDisable(SCISSOR);
                        glBindTexture(TEXTURE, self.glyph_texture);
                    }
                }
            }
            Ok(())
        }
        fn scissor(&self, clip: Rect) {
            unsafe {
                glEnable(SCISSOR);
                glScissor(
                    clip.x.floor().max(0.0) as i32,
                    clip.y.floor().max(0.0) as i32,
                    clip.w.ceil().max(0.0) as i32,
                    clip.h.ceil().max(0.0) as i32,
                );
            }
        }
        fn caption(
            &mut self,
            fonts: &mut FontCache,
            spec: CaptionSpec<'_>,
            budget: &mut usize,
        ) -> Result<f32, UiError> {
            if spec.text.is_empty() {
                return Ok(0.0);
            }
            self.caption_glyphs.clear();
            self.caption_lines.clear();
            self.caption_lines.push(CaptionLine::default());
            let margins = spec.layout.margins;
            let max_width = (spec.video.w
                - (margins.left as f32 + margins.right as f32) * spec.scale[0])
                .max(1.0);
            let mut cursor = 0usize;
            let mut run_index = 0usize;
            let mut line = 0usize;
            let mut retained_pixels = 0usize;
            let mut markup = [0u8; 4];
            while cursor < spec.text.len() {
                if *budget == 0 {
                    return Err(UiError::TextLimit);
                }
                *budget -= 1;
                let offset = cursor;
                let mut character = spec.text[cursor..]
                    .chars()
                    .next()
                    .ok_or(UiError::Subtitle("invalid text cursor"))?;
                cursor += character.len_utf8();
                if spec.plain && character == '<' {
                    if let Some(end) = spec.text[offset..].find('>').filter(|end| *end <= 256) {
                        let tag = spec.text[offset + 1..offset + end]
                            .trim()
                            .to_ascii_lowercase();
                        cursor = offset + end + 1;
                        let closing = tag.starts_with('/');
                        let name = tag
                            .trim_start_matches('/')
                            .split_whitespace()
                            .next()
                            .unwrap_or("");
                        let index = match name {
                            "b" => Some(0),
                            "i" => Some(1),
                            "u" => Some(2),
                            "s" | "strike" => Some(3),
                            _ => None,
                        };
                        if let Some(index) = index {
                            markup[index] = if closing {
                                markup[index].saturating_sub(1)
                            } else {
                                markup[index].saturating_add(1).min(16)
                            };
                        }
                        if name == "br" || name == "br/" {
                            character = '\n';
                        } else {
                            continue;
                        }
                    }
                }
                if spec.plain && character == '&' {
                    if let Some(end) = spec.text[offset..].find(';').filter(|end| *end <= 16) {
                        let entity = &spec.text[offset + 1..offset + end];
                        let decoded = match entity {
                            "amp" => Some('&'),
                            "lt" => Some('<'),
                            "gt" => Some('>'),
                            "quot" => Some('"'),
                            "apos" => Some('\''),
                            "nbsp" => Some(' '),
                            _ => {
                                if let Some(hex) = entity
                                    .strip_prefix("#x")
                                    .or_else(|| entity.strip_prefix("#X"))
                                {
                                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                                } else {
                                    entity
                                        .strip_prefix('#')
                                        .and_then(|n| n.parse::<u32>().ok())
                                        .and_then(char::from_u32)
                                }
                            }
                        };
                        if let Some(value) = decoded {
                            character = value;
                            cursor = offset + end + 1;
                        }
                    }
                }
                let mut style = spec.style;
                if let Some(runs) = spec.runs {
                    while run_index < runs.len() && offset >= runs[run_index].end_byte as usize {
                        run_index += 1;
                    }
                    if let Some(run) = runs.get(run_index) {
                        style = run.style;
                    }
                }
                if let Some(transform) = spec.transform {
                    style =
                        interpolate_style(transform.from, transform.to, spec.transform_progress);
                }
                style.bold |= markup[0] != 0;
                style.italic |= markup[1] != 0;
                style.underline |= markup[2] != 0;
                style.strikeout |= markup[3] != 0;
                if ![
                    style.font_size.unwrap_or(20.0),
                    style.scale_x,
                    style.scale_y,
                    style.spacing,
                    style.border_x,
                    style.border_y,
                    style.shadow_x,
                    style.shadow_y,
                ]
                .iter()
                .all(|n| n.is_finite())
                    || style.font_size.is_some_and(|size| size <= 0.0)
                    || style.scale_x < 0.0
                    || style.scale_y < 0.0
                {
                    return Err(UiError::Subtitle("invalid static ASS metrics"));
                }
                let font_size = style.font_size.unwrap_or(20.0);
                let height = (font_size * spec.scale[1] * (style.scale_y / 100.0).min(8.0))
                    .clamp(0.0, 512.0);
                let pixels = height.round().clamp(8.0, 96.0) as u16;
                let sy = height / pixels as f32;
                let sx = (font_size * spec.scale[0] * (style.scale_x / 100.0).min(8.0)
                    / pixels as f32)
                    .clamp(0.0, 64.0);
                if character == '\r' {
                    continue;
                }
                if character == '\n' {
                    self.caption_lines[line].height =
                        self.caption_lines[line].height.max(height * 1.25);
                    if self.caption_lines.len() >= 64 {
                        return Err(UiError::TextLimit);
                    }
                    self.caption_lines.push(CaptionLine::default());
                    line += 1;
                    continue;
                }
                let name = style
                    .font
                    .and_then(|id| spec.arena.and_then(|arena| arena.get(id)));
                let glyph = fonts.glyph_for_style(
                    if character == '\t' { ' ' } else { character },
                    pixels,
                    name,
                    style.bold,
                )?;
                retained_pixels = retained_pixels
                    .checked_add(glyph.alpha.len())
                    .ok_or(UiError::TextLimit)?;
                if retained_pixels > 2 * 1024 * 1024 {
                    return Err(UiError::TextLimit);
                }
                let advance = (glyph.advance * sx * if character == '\t' { 4.0 } else { 1.0 }
                    + style.spacing.clamp(-128.0, 128.0) * spec.scale[0])
                    .max(0.0);
                if spec.layout.wrap_style != 2
                    && self.caption_lines[line].width > 0.0
                    && self.caption_lines[line].width + advance > max_width
                {
                    if self.caption_lines.len() >= 64 {
                        return Err(UiError::TextLimit);
                    }
                    self.caption_lines.push(CaptionLine::default());
                    line += 1;
                }
                let line_data = &mut self.caption_lines[line];
                let x = line_data.width;
                line_data.width += advance;
                line_data.height = line_data.height.max(height * 1.25);
                line_data.ascent = line_data.ascent.max(glyph.ascent * sy);
                let border_scale = if spec.scaled_border {
                    spec.scale
                } else {
                    [1.0, 1.0]
                };
                self.caption_glyphs
                    .try_reserve(1)
                    .map_err(|_| UiError::Subtitle("caption geometry allocation failed"))?;
                self.caption_glyphs.push(CaptionGlyph {
                    bitmap: glyph,
                    style,
                    x,
                    line,
                    sx,
                    sy,
                    advance,
                    border: [
                        (style.border_x * border_scale[0]).clamp(0.0, 16.0),
                        (style.border_y * border_scale[1]).clamp(0.0, 16.0),
                    ],
                    shadow: [
                        (style.shadow_x * border_scale[0]).clamp(-64.0, 64.0),
                        (style.shadow_y * border_scale[1]).clamp(-64.0, 64.0),
                    ],
                });
            }
            let total_height: f32 = self.caption_lines.iter().map(|line| line.height).sum();
            let alignment = spec.layout.alignment.clamp(1, 9) - 1;
            let column = (alignment % 3) as f32 * 0.5;
            let row = alignment / 3;
            let left = spec.video.x + margins.left as f32 * spec.scale[0];
            let right = spec.video.x + spec.video.w - margins.right as f32 * spec.scale[0];
            let anchor_x = if let Some(position) = spec.layout.position {
                spec.video.x + position.x * spec.scale[0]
            } else {
                left + (right - left) * column
            };
            let anchor_y = if let Some(position) = spec.layout.position {
                spec.video.y + position.y * spec.scale[1]
            } else {
                match row {
                    0 => spec.video.y + spec.video.h - margins.vertical as f32 * spec.scale[1],
                    1 => spec.video.y + spec.video.h * 0.5,
                    _ => spec.video.y + margins.vertical as f32 * spec.scale[1],
                }
            };
            if !anchor_x.is_finite() || !anchor_y.is_finite() {
                return Err(UiError::Subtitle("invalid ASS position"));
            }
            let top = anchor_y
                - match row {
                    0 => total_height,
                    1 => total_height * 0.5,
                    _ => 0.0,
                };
            let paint_clip = spec
                .clip
                .map_or(spec.video, |clip| spec.video.intersection(clip));
            self.caption_effect = [
                spec.rotation[0].clamp(-1.55, 1.55),
                spec.rotation[1].clamp(-1.55, 1.55),
                spec.blur.clamp(0.0, 8.0),
                if spec.inverse_clip { 1.0 } else { 0.0 },
            ];
            self.caption_transform = [
                self.caption_effect[0],
                self.caption_effect[1],
                spec.style.rotation_z.to_radians(),
                1.0,
            ];
            self.caption_origin = spec.layout.origin.map_or([-1.0, -1.0], |origin| {
                [
                    spec.video.x + origin.x * spec.scale[0] + spec.offset[0],
                    spec.video.y + origin.y * spec.scale[1] + spec.offset[1],
                ]
            });
            self.caption_clip = spec.clip.map_or([0.0; 4], |clip| {
                [clip.x, clip.y, clip.x + clip.w, clip.y + clip.h]
            });
            self.scissor(if spec.inverse_clip {
                spec.video
            } else {
                paint_clip
            });
            if let Some(vector) = spec.vector {
                self.draw_vectors(
                    vector,
                    vector.style.primary,
                    spec.video,
                    spec.scale,
                    spec.offset,
                    spec.opacity,
                )?;
            }
            unsafe {
                glBindTexture(TEXTURE, self.glyph_texture);
            }
            let rgba = |color: tvbox_subtitle::ass::Rgba| {
                let karaoke = spec
                    .karaoke_progress
                    .map_or(1.0, |progress| 0.35 + progress * 0.65);
                [
                    color.r as f32 / 255.0,
                    color.g as f32 / 255.0,
                    color.b as f32 / 255.0,
                    color.a as f32 / 255.0 * spec.opacity * karaoke,
                ]
            };
            for record in &self.caption_glyphs {
                let line = &self.caption_lines[record.line];
                let y = top
                    + self.caption_lines[..record.line]
                        .iter()
                        .map(|line| line.height)
                        .sum::<f32>()
                    + spec.offset[1];
                let x = anchor_x - line.width * column + record.x + spec.offset[0];
                let glyph = &record.bitmap;
                let rect = Rect {
                    x: x + glyph.left as f32 * record.sx,
                    y: y + line.ascent + glyph.top as f32 * record.sy,
                    w: glyph.width as f32 * record.sx,
                    h: glyph.height as f32 * record.sy,
                };
                if record.style.border_style == 3 {
                    self.raw_quad(
                        Rect {
                            x: x - record.border[0],
                            y,
                            w: record.advance + record.border[0] * 2.0,
                            h: line.height,
                        },
                        rgba(record.style.outline),
                        0,
                        1.0,
                        1.0,
                        0.0,
                    );
                }
                if !glyph.alpha.is_empty() && rect.w > 0.0 && rect.h > 0.0 {
                    unsafe {
                        glTexSubImage2D(
                            TEXTURE,
                            0,
                            0,
                            0,
                            glyph.width as i32,
                            glyph.height as i32,
                            ALPHA,
                            BYTE,
                            glyph.alpha.as_ptr().cast(),
                        );
                    }
                    let uv = [
                        glyph.width as f32 / GLYPH_SIDE as f32,
                        glyph.height as f32 / GLYPH_SIDE as f32,
                    ];
                    let slant = if record.style.italic {
                        rect.h * 0.20
                    } else {
                        0.0
                    };
                    if record.shadow != [0.0, 0.0] {
                        self.raw_quad(
                            Rect {
                                x: rect.x + record.shadow[0],
                                y: rect.y + record.shadow[1],
                                ..rect
                            },
                            rgba(record.style.background),
                            1,
                            uv[0],
                            uv[1],
                            slant,
                        );
                    }
                    if record.style.border_style == 1 && record.border != [0.0, 0.0] {
                        for [dx, dy] in [
                            [-1.0, -1.0],
                            [0.0, -1.0],
                            [1.0, -1.0],
                            [-1.0, 0.0],
                            [1.0, 0.0],
                            [-1.0, 1.0],
                            [0.0, 1.0],
                            [1.0, 1.0],
                        ] {
                            self.raw_quad(
                                Rect {
                                    x: rect.x + dx * record.border[0],
                                    y: rect.y + dy * record.border[1],
                                    ..rect
                                },
                                rgba(record.style.outline),
                                1,
                                uv[0],
                                uv[1],
                                slant,
                            );
                        }
                    }
                    let primary = spec
                        .karaoke_progress
                        .map(|progress| {
                            if record.x + record.advance * 0.5 <= line.width * progress {
                                record.style.primary
                            } else {
                                record.style.secondary
                            }
                        })
                        .unwrap_or(record.style.primary);
                    self.raw_quad(rect, rgba(primary), 1, uv[0], uv[1], slant);
                }
                let thickness = (line.height / 24.0).clamp(1.0, 3.0);
                if record.style.underline {
                    self.raw_quad(
                        Rect {
                            x,
                            y: y + line.ascent + thickness,
                            w: record.advance,
                            h: thickness,
                        },
                        rgba(record.style.primary),
                        0,
                        1.0,
                        1.0,
                        0.0,
                    );
                }
                if record.style.strikeout {
                    self.raw_quad(
                        Rect {
                            x,
                            y: y + line.ascent * 0.60,
                            w: record.advance,
                            h: thickness,
                        },
                        rgba(record.style.primary),
                        0,
                        1.0,
                        1.0,
                        0.0,
                    );
                }
            }
            unsafe {
                glDisable(SCISSOR);
            }
            self.caption_glyphs.clear();
            Ok(total_height)
        }
        fn rectangle(&self, rect: Rect, color: [f32; 4]) {
            if rect.w <= 0.0 || rect.h <= 0.0 {
                return;
            }
            unsafe {
                glDisable(SCISSOR);
            }
            self.quad(rect, color, false, 1.0, 1.0);
        }
        fn quad(&self, rect: Rect, color: [f32; 4], textured: bool, uv_w: f32, uv_h: f32) {
            self.raw_quad(rect, color, i32::from(textured), uv_w, uv_h, 0.0);
        }
        /// Fill ASS contours with the even odd rule. Building trapezoids
        /// between consecutive vertex scanlines handles concave contours and
        /// holes without relying on winding direction or a convex fan.
        fn triangulate_ass_contours(contours: &[Vec<[f32; 2]>]) -> Vec<[f32; 2]> {
            let mut levels = Vec::new();
            for contour in contours {
                for point in contour {
                    if point[0].is_finite() && point[1].is_finite() {
                        levels.push(point[1]);
                    }
                }
            }
            levels.sort_by(|a, b| a.total_cmp(b));
            levels.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
            if levels.len() < 2 || levels.len() > 4096 {
                return Vec::new();
            }
            let intersections = |y: f32| {
                let mut values = Vec::new();
                for contour in contours {
                    if contour.len() < 3 {
                        continue;
                    }
                    for index in 0..contour.len() {
                        let a = contour[index];
                        let b = contour[(index + 1) % contour.len()];
                        if (a[1] <= y && b[1] > y) || (b[1] <= y && a[1] > y) {
                            let denominator = b[1] - a[1];
                            if denominator.abs() > 1e-6 {
                                let t = (y - a[1]) / denominator;
                                let x = a[0] + (b[0] - a[0]) * t;
                                if x.is_finite() {
                                    values.push(x);
                                }
                            }
                        }
                    }
                }
                values.sort_by(|a, b| a.total_cmp(b));
                values
            };
            let mut result = Vec::new();
            for band in levels.windows(2) {
                let y0 = band[0];
                let y1 = band[1];
                if y1 - y0 <= 1e-5 {
                    continue;
                }
                let epsilon = (y1 - y0) * 1e-4;
                let top = intersections(y0 + epsilon);
                let bottom = intersections(y1 - epsilon);
                let pair_count = top.len().min(bottom.len()) / 2;
                for pair in 0..pair_count {
                    let left_top = top[pair * 2];
                    let right_top = top[pair * 2 + 1];
                    let left_bottom = bottom[pair * 2];
                    let right_bottom = bottom[pair * 2 + 1];
                    if right_top - left_top <= 1e-5 && right_bottom - left_bottom <= 1e-5 {
                        continue;
                    }
                    result.extend_from_slice(&[
                        [left_top, y0],
                        [right_top, y0],
                        [right_bottom, y1],
                        [left_top, y0],
                        [right_bottom, y1],
                        [left_bottom, y1],
                    ]);
                    if result.len() > 1_000_000 {
                        return Vec::new();
                    }
                }
            }
            result
        }

        fn draw_vectors(
            &self,
            path: &VectorPath,
            color: tvbox_subtitle::ass::Rgba,
            video: Rect,
            scale: [f32; 2],
            offset: [f32; 2],
            opacity: f32,
        ) -> Result<(), UiError> {
            let rgba = [
                color.r as f32 / 255.0,
                color.g as f32 / 255.0,
                color.b as f32 / 255.0,
                color.a as f32 / 255.0 * opacity,
            ];
            let mut contours = Vec::with_capacity(path.polygons.len().min(256));
            for polygon in path.polygons.iter().take(256) {
                if polygon.len() < 3 {
                    continue;
                }
                let mut points = Vec::with_capacity(polygon.len().min(4096));
                for point in polygon.iter().take(4096) {
                    let x = video.x + point.x * scale[0] + offset[0];
                    let y = video.y + point.y * scale[1] + offset[1];
                    if !x.is_finite() || !y.is_finite() {
                        return Err(UiError::Subtitle("invalid ASS vector point"));
                    }
                    points.push([x, y]);
                }
                if points.len() > 1 && points.first() == points.last() {
                    points.pop();
                }
                if points.len() < 3 {
                    continue;
                }
                contours.push(points);
            }
            let triangles = Self::triangulate_ass_contours(&contours);
            if triangles.is_empty() {
                return Ok(());
            }
            let min_x = triangles
                .iter()
                .map(|point| point[0])
                .fold(f32::INFINITY, f32::min);
            let max_x = triangles
                .iter()
                .map(|point| point[0])
                .fold(f32::NEG_INFINITY, f32::max);
            let min_y = triangles
                .iter()
                .map(|point| point[1])
                .fold(f32::INFINITY, f32::min);
            let max_y = triangles
                .iter()
                .map(|point| point[1])
                .fold(f32::NEG_INFINITY, f32::max);
            if max_x <= min_x || max_y <= min_y {
                return Ok(());
            }
            let vertices: Vec<[f32; 2]> = triangles
                .iter()
                .map(|point| {
                    [
                        (point[0] - min_x) / (max_x - min_x),
                        (point[1] - min_y) / (max_y - min_y),
                    ]
                })
                .collect();
            unsafe {
                glBindBuffer(0x8892, self.quad);
                glBufferData(
                    0x8892,
                    (vertices.len() * std::mem::size_of::<[f32; 2]>()) as isize,
                    vertices.as_ptr().cast(),
                    0x88E4,
                );
                glUniform4f(
                    self.uniforms.rect,
                    min_x,
                    min_y,
                    max_x - min_x,
                    max_y - min_y,
                );
                glUniform4f(self.uniforms.color, rgba[0], rgba[1], rgba[2], rgba[3]);
                glUniform2f(self.uniforms.uv, 1.0, 1.0);
                glUniform1i(self.uniforms.textured, 0);
                glUniform1f(self.uniforms.slant, 0.0);
                glUniform4f(self.uniforms.effect, 0.0, 0.0, 0.0, 0.0);
                glUniform4f(self.uniforms.clip, 0.0, 0.0, 0.0, 0.0);
                glUniform4f(
                    self.uniforms.transform,
                    self.caption_transform[0],
                    self.caption_transform[1],
                    self.caption_transform[2],
                    self.caption_transform[3],
                );
                glUniform2f(
                    self.uniforms.origin,
                    self.caption_origin[0],
                    self.caption_origin[1],
                );
                glDrawArrays(0x0004, 0, vertices.len() as i32);
            }
            let quad: [f32; 12] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0];
            unsafe {
                glBindBuffer(0x8892, self.quad);
                glBufferData(
                    0x8892,
                    std::mem::size_of_val(&quad) as isize,
                    quad.as_ptr().cast(),
                    0x88E4,
                );
            }
            Ok(())
        }
        fn raw_quad(
            &self,
            rect: Rect,
            color: [f32; 4],
            mode: i32,
            uv_w: f32,
            uv_h: f32,
            slant: f32,
        ) {
            unsafe {
                glUniform1f(self.uniforms.slant, slant);
                glUniform4f(self.uniforms.rect, rect.x, rect.y, rect.w, rect.h);
                glUniform4f(self.uniforms.color, color[0], color[1], color[2], color[3]);
                glUniform2f(self.uniforms.uv, uv_w, uv_h);
                glUniform1i(self.uniforms.textured, mode);
                glUniform4f(
                    self.uniforms.effect,
                    self.caption_effect[0],
                    self.caption_effect[1],
                    self.caption_effect[2],
                    self.caption_effect[3],
                );
                glUniform4f(
                    self.uniforms.clip,
                    self.caption_clip[0],
                    self.caption_clip[1],
                    self.caption_clip[2],
                    self.caption_clip[3],
                );
                glUniform4f(
                    self.uniforms.transform,
                    self.caption_transform[0],
                    self.caption_transform[1],
                    self.caption_transform[2],
                    self.caption_transform[3],
                );
                glUniform2f(
                    self.uniforms.origin,
                    self.caption_origin[0],
                    self.caption_origin[1],
                );
                glDrawArrays(0x0004, 0, 6);
            }
        }
        fn text(
            &self,
            fonts: &mut FontCache,
            text: &str,
            clip: Rect,
            size: f32,
            color: [f32; 4],
            budget: &mut usize,
        ) -> Result<(), UiError> {
            if text.is_empty() || clip.w <= 0.0 || clip.h < 8.0 {
                return Ok(());
            }
            let pixels = size.round().clamp(8.0, 96.0) as u16;
            let line = pixels as f32 * 1.32;
            let mut x = clip.x;
            let mut y = clip.y;
            unsafe {
                glEnable(SCISSOR);
                glScissor(
                    clip.x.floor().max(0.0) as i32,
                    clip.y.floor().max(0.0) as i32,
                    clip.w.floor().max(0.0) as i32,
                    clip.h.floor().max(0.0) as i32,
                );
            }
            for character in text.chars() {
                if y + pixels as f32 > clip.y + clip.h {
                    break;
                }
                if *budget == 0 {
                    return Err(UiError::TextLimit);
                }
                *budget -= 1;
                if character == '\n' {
                    x = clip.x;
                    y += line;
                    continue;
                }
                if character == '\r' {
                    continue;
                }
                // Unsupported controls/glyphs use the font cache's visible
                // replacement; only newline/CR/tab have layout semantics here.
                let glyph = fonts.glyph(if character == '\t' { ' ' } else { character }, pixels)?;
                let advance = glyph.advance * if character == '\t' { 4.0 } else { 1.0 };
                if x + advance > clip.x + clip.w && x > clip.x {
                    x = clip.x;
                    y += line;
                    if y + pixels as f32 > clip.y + clip.h {
                        break;
                    }
                }
                if !glyph.alpha.is_empty() {
                    unsafe {
                        glTexSubImage2D(
                            TEXTURE,
                            0,
                            0,
                            0,
                            glyph.width as i32,
                            glyph.height as i32,
                            ALPHA,
                            BYTE,
                            glyph.alpha.as_ptr().cast(),
                        );
                    }
                    // Pixel centers sample only the uploaded glyph region; the
                    // scratch texture is NEAREST, so stale neighboring data is
                    // never sampled. Uploads/draws are ordered in this GL context.
                    self.quad(
                        Rect {
                            x: x.round() + glyph.left as f32,
                            y: y.round() + glyph.ascent.round() + glyph.top as f32,
                            w: glyph.width as f32,
                            h: glyph.height as f32,
                        },
                        color,
                        true,
                        glyph.width as f32 / GLYPH_SIDE as f32,
                        glyph.height as f32 / GLYPH_SIDE as f32,
                    );
                }
                x += advance;
            }
            unsafe { glDisable(SCISSOR) };
            Ok(())
        }
    }
    unsafe fn texture_parameters() {
        unsafe {
            glTexParameteri(TEXTURE, 0x2801, 0x2600); // min/mag NEAREST
            glTexParameteri(TEXTURE, 0x2800, 0x2600);
            glTexParameteri(TEXTURE, 0x2802, 0x812F);
            glTexParameteri(TEXTURE, 0x2803, 0x812F);
        }
    }
    impl Drop for Gl {
        fn drop(&mut self) {
            // Safe Rust cannot move UiRenderer to another thread. Defensive
            // handling of an unsafe caller violation avoids wrong-thread GL;
            // leaking native GPU handles is preferable to corrupting a context.
            if thread::current().id() != self.thread {
                return;
            }
            if self.initialized {
                let current =
                    !self.context.is_null() && !self.surface.is_null() && self.current().is_ok();
                for slot in &self.slots {
                    if current {
                        unsafe {
                            glDeleteFramebuffers(1, &slot.framebuffer);
                            glDeleteTextures(1, &slot.texture);
                        }
                    }
                    if let Some(ext) = &self.ext {
                        if !slot.image.is_null() {
                            unsafe {
                                (ext.destroy_image)(self.display, slot.image);
                            }
                        }
                    }
                }
                if current {
                    unsafe {
                        glDeleteTextures(1, &self.glyph_texture);
                        glDeleteTextures(1, &self.bitmap_texture);
                        for entry in &self.poster_textures {
                            glDeleteTextures(1, &entry.texture);
                        }
                        glDeleteBuffers(1, &self.quad);
                        glDeleteProgram(self.program);
                        eglMakeCurrent(
                            self.display,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        );
                    }
                }
                unsafe {
                    if !self.surface.is_null() {
                        eglDestroySurface(self.display, self.surface);
                    }
                    if !self.context.is_null() {
                        eglDestroyContext(self.display, self.context);
                    }
                    release_display(self.display);
                }
            }
            // Slots' AHB refs are released after EGL images/context cleanup;
            // callbacks/framework refs independently keep in-use buffers alive.
        }
    }

    fn format_time(ms: u64) -> String {
        let seconds = ms / 1000;
        if seconds >= 3600 {
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        } else {
            format!("{:02}:{:02}", seconds / 60, seconds % 60)
        }
    }
    struct Shader(u32);
    impl Drop for Shader {
        fn drop(&mut self) {
            unsafe { glDeleteShader(self.0) }
        }
    }
    fn shader(kind: u32, source: &[u8]) -> Result<Shader, UiError> {
        let shader = Shader(unsafe { glCreateShader(kind) });
        let pointer = source.as_ptr().cast();
        let length = source.len() as i32;
        unsafe {
            glShaderSource(shader.0, 1, &pointer, &length);
            glCompileShader(shader.0);
        }
        let mut status = 0;
        unsafe { glGetShaderiv(shader.0, 0x8B81, &mut status) };
        if status == 0 {
            let mut log = [0u8; 2048];
            let mut length = 0;
            unsafe {
                glGetShaderInfoLog(
                    shader.0,
                    log.len() as i32,
                    &mut length,
                    log.as_mut_ptr().cast(),
                )
            };
            return Err(UiError::Shader(
                String::from_utf8_lossy(&log[..(length.max(0) as usize).min(log.len())])
                    .into_owned(),
            ));
        }
        Ok(shader)
    }
    fn create_program() -> Result<u32, UiError> {
        // AHardwareBuffer row zero is the compositor's top row. Map logical
        // y-down coordinates to GL's bottom row rather than flipping the child
        // SurfaceControl (which would also flip the source crop).
        let vertex = shader(0x8B31, b"attribute vec2 position; uniform vec2 screen; uniform vec4 rect; uniform vec2 uv_size; uniform float slant; uniform vec4 effect; uniform vec4 caption_transform; uniform vec2 caption_origin; varying mediump vec2 uv; varying mediump vec2 screen_pos; void main(){vec2 q=position-vec2(0.5); float cx=cos(caption_transform.y); float cy=cos(caption_transform.x); float sx=sin(caption_transform.y); float sy=sin(caption_transform.x); q.x=q.x*cy+q.y*sx*0.25; q.y=q.y*cx+q.x*sy*0.25; vec2 p=rect.xy+rect.zw*(q+vec2(0.5)); p.x+=(1.0-position.y)*slant; vec2 center=caption_origin; if(center.x < -0.5){center=rect.xy+rect.zw*0.5;} vec2 d=p-center; float cz=cos(caption_transform.z); float sz=sin(caption_transform.z); p=center+vec2(d.x*cz-d.y*sz,d.x*sz+d.y*cz); screen_pos=p; gl_Position=vec4(p/screen*2.0-1.0,0.0,1.0); uv=position*uv_size;}")?;
        let fragment = shader(0x8B30, br#"
precision mediump float;
uniform vec4 color;
uniform vec4 bottom_color;
uniform vec4 shape;
uniform vec4 appearance;
uniform vec4 effect;
uniform vec4 clip_rect;
uniform sampler2D glyph;
uniform int textured;
varying mediump vec2 uv;
varying mediump vec2 screen_pos;
float rounded(vec2 p,vec2 size,float r){vec2 q=abs(p-size*0.5)-(size*0.5-vec2(r));return length(max(q,0.0))+min(max(q.x,q.y),0.0)-r;}
vec4 over(vec4 base,vec3 rgb,float alpha){return vec4(rgb*alpha+base.rgb*(1.0-alpha),alpha+base.a*(1.0-alpha));}
void main(){
 if(effect.w>0.5 && screen_pos.x>=clip_rect.x && screen_pos.x<=clip_rect.z && screen_pos.y>=clip_rect.y && screen_pos.y<=clip_rect.w){discard;}
 if(textured==6){float a=texture2D(glyph,uv).a*color.a;gl_FragColor=vec4(color.rgb*a,a);return;}
 if(textured==2||textured==5){vec4 s=texture2D(glyph,uv);float coverage=1.0;
  if(textured==5){coverage=1.0-smoothstep(-0.6,0.6,rounded(uv*shape.xy,shape.xy,shape.z));}
  gl_FragColor=vec4(s.rgb*color.rgb*color.a,s.a*color.a)*coverage;return;}
 if(textured==3||textured==4){
  vec4 c=mix(color,bottom_color,clamp(uv.y,0.0,1.0));vec4 outc=vec4(c.rgb*c.a,c.a);
  float d=rounded(uv*shape.xy,shape.xy,shape.z);float coverage=1.0-smoothstep(-0.6,0.6,d);
  if(textured==4){
   float f=appearance.x;float p=appearance.y;float unit=appearance.z;float pressure=appearance.w;float boost=f*58.0*p;
   float optics=mix(0.20,1.0,f)*(1.0-pressure*0.16);
   float phase=mix(0.26,0.16+p*0.64,f);
   float highlight=1.0-clamp((uv.x*shape.x+uv.y*shape.y)/(shape.x*0.94+min(shape.y*0.58,74.8*unit)),0.0,1.0);
   outc=over(outc,vec3(1.0),highlight*(36.0+f*8.0+boost*0.5)*optics/255.0);
   vec2 center=vec2(0.08+phase*0.92,mix(0.2,0.24+p*0.1,f));
   float radial=length((uv-center)*(shape.xy/max(shape.x,shape.y)))/mix(0.5,0.44+p*0.22,f);
   float radialAlpha=mix(40.0+f*14.0+boost,16.0+f*8.0+boost*0.5,clamp(radial/0.38,0.0,1.0));
   radialAlpha*=1.0-smoothstep(0.38,1.0,radial);outc=over(outc,mix(vec3(1.0),vec3(214.0,236.0,255.0)/255.0,clamp(radial/0.38,0.0,1.0)),radialAlpha*optics/255.0);
   vec2 ellipse=(uv-vec2(0.5,0.46))/vec2(0.46,0.28);float caustic=1.0-smoothstep(0.9,1.0,length(ellipse));
   outc=over(outc,vec3(214.0,237.0,255.0)/255.0,caustic*(12.0+f*6.0+boost/3.0)*(1.0-uv.x*0.6)*optics/255.0);
   float ripple=1.0-smoothstep(0.92,1.0,length((uv-vec2(0.47+f*p*0.06,0.69))/vec2(0.39,0.22)));
   outc=over(outc,vec3(166.0,210.0,255.0)/255.0,ripple*(18.0+f*10.0+boost*0.5)*(1.0-uv.x)*optics/255.0);
   outc=over(outc,vec3(220.0,235.0,255.0)/255.0,f*(22.0+boost*0.5)/255.0);
   float edge=1.0-smoothstep(shape.w,shape.w+0.6,abs(d+shape.w*0.5));
   outc=over(outc,vec3(242.0,247.0,255.0)/255.0,edge*(54.0+f*(30.0+p*42.0)+pressure*16.0)/255.0);
   float inner=1.0-smoothstep(0.7*unit,1.2*unit,abs(d+2.0*unit));outc=over(outc,vec3(1.0),inner*mix(16.0,34.0,f)/255.0);
  }
  gl_FragColor=outc*coverage;return;
 }
 float a=color.a;if(textured==1){
  float coverage=texture2D(glyph,uv).a;
  if(effect.z>0.01){vec2 d=vec2(effect.z*0.0015);coverage=(coverage+texture2D(glyph,uv+d).a+texture2D(glyph,uv-d).a+texture2D(glyph,uv+vec2(d.x,-d.y)).a+texture2D(glyph,uv+vec2(-d.x,d.y)).a)/5.0;}
  a*=coverage;
 }gl_FragColor=vec4(color.rgb*a,a);
}"#)?;
        let program = unsafe { glCreateProgram() };
        unsafe {
            glAttachShader(program, vertex.0);
            glAttachShader(program, fragment.0);
            glBindAttribLocation(program, 0, b"position\0".as_ptr().cast());
            glLinkProgram(program);
        }
        let mut status = 0;
        unsafe { glGetProgramiv(program, 0x8B82, &mut status) };
        if status == 0 {
            let mut log = [0u8; 2048];
            let mut length = 0;
            unsafe {
                glGetProgramInfoLog(
                    program,
                    log.len() as i32,
                    &mut length,
                    log.as_mut_ptr().cast(),
                );
                glDeleteProgram(program);
            }
            return Err(UiError::Shader(
                String::from_utf8_lossy(&log[..(length.max(0) as usize).min(log.len())])
                    .into_owned(),
            ));
        }
        Ok(program)
    }

    /// Small Send+Sync retirement token: no EGL/GL/font owner or track borrows.
    /// Pending callbacks retain native refs and at most the three original AHBs
    /// (~24 MiB plus driver/native padding) until their completion. Keep a bounded
    /// queue (for example two); Android provides no callback cancellation API.
    pub struct UiRetirement {
        refs: Arc<NativeRefs>,
    }
    impl UiRetirement {
        pub fn is_detached(&self) -> bool {
            self.refs.pending.load(Ordering::Acquire) == 0
        }
    }

    /// Render-thread-local owner. Lifetime is independent from asynchronous
    /// callbacks, which retain native refs but have no pointer back to this type.
    pub struct UiRenderer {
        thread: ThreadId,
        gl: Gl,
        fonts: FontCache,
        refs: Arc<NativeRefs>,
        current: Option<Arc<SharedBuffer>>,
        teardown: Option<Transaction>,
        physical_width: u32,
        physical_height: u32,
        viewport: UiViewport,
        _render_thread_only: PhantomData<Rc<()>>,
    }
    impl UiRenderer {
        /// # Safety
        /// `window` must be a valid, live ANativeWindow reference, not a raw Java
        /// Surface or an unreferenced lifecycle callback pointer. The caller must
        /// construct/use/drop on its render thread and recreate for size changes.
        pub unsafe fn new(
            window: Handle,
            physical_width: u32,
            physical_height: u32,
        ) -> Result<Self, UiError> {
            let (width, height) = raster_size(physical_width, physical_height)?;
            let refs = unsafe { NativeRefs::new(window) }?;
            // Reserve detach transaction up front, so shutdown does not depend
            // on another native transaction allocation succeeding under load.
            let teardown = Transaction::new()?;
            let gl = Gl::new(width, height)?;
            let fonts = FontCache::new()?;
            Ok(Self {
                thread: thread::current().id(),
                gl,
                fonts,
                refs,
                current: None,
                teardown: Some(teardown),
                physical_width,
                physical_height,
                viewport: UiViewport::new(physical_width, physical_height),
                _render_thread_only: PhantomData,
            })
        }
        /// Update only the UI layout's available rectangle. No native video
        /// geometry, codec format, dataspace or display mode is changed.
        pub fn set_content_rect(&mut self, content: Option<UiRect>) -> Result<(), UiError> {
            if thread::current().id() != self.thread {
                return Err(UiError::WrongThread);
            }
            self.viewport =
                UiViewport::new(self.physical_width, self.physical_height).with_content(content);
            Ok(())
        }
        pub fn raster_dimensions(&self) -> (u32, u32) {
            (self.gl.width, self.gl.height)
        }
        pub fn needs_animation_frame(&self) -> bool {
            self.gl.animating
        }
        /// True = submitted. False = all buffers or bounded callback slots busy;
        /// no UI pixels or primary-window producer state are changed in that case.
        pub fn draw(&mut self, scene: &UiScene) -> Result<bool, UiError> {
            self.draw_internal(scene, None)
        }
        /// Paint selected borrowed subtitle DTOs without retaining track/pixel
        /// references. Clock generation is independent of scene.generation.
        pub fn draw_with_subtitles(
            &mut self,
            scene: &UiScene,
            subtitles: &SubtitleOverlay<'_>,
        ) -> Result<bool, UiError> {
            self.draw_internal(scene, Some(subtitles))
        }
        fn draw_internal(
            &mut self,
            scene: &UiScene,
            subtitles: Option<&SubtitleOverlay<'_>>,
        ) -> Result<bool, UiError> {
            if thread::current().id() != self.thread {
                return Err(UiError::WrongThread);
            }
            if self.teardown.is_none() {
                return Err(UiError::Reset);
            }
            if !scene.validate() {
                return Err(UiError::InvalidScene);
            }
            if self.refs.pending.load(Ordering::Acquire) >= 3 {
                return Ok(false);
            }
            let mut slot_index = None;
            for (index, slot) in self.gl.slots.iter().enumerate() {
                if slot.buffer.reusable()? {
                    slot_index = Some(index);
                    break;
                }
            }
            let Some(index) = slot_index else {
                return Ok(false);
            };
            // No compositor-owned slot is ever attached for writing. Failed
            // paints are not submitted; subsequent GL writes remain ordered.
            let overlay = subtitles
                .map(|overlay| {
                    super::subtitle_bounds(
                        overlay,
                        (self.physical_width, self.physical_height),
                        (self.gl.width, self.gl.height),
                    )
                    .map(|video| (overlay, video))
                })
                .transpose()?;
            self.gl.viewport = self.viewport.mapped_to(self.gl.width, self.gl.height);
            self.gl.paint(index, scene, &mut self.fonts, overlay)?;
            let fence = self.gl.acquire_fence()?;
            let transaction = Transaction::new()?;
            let buffer = self.gl.slots[index].buffer.clone();
            let source = ARect {
                left: 0,
                top: 0,
                right: self.gl.width as i32,
                bottom: self.gl.height as i32,
            };
            let destination = ARect {
                left: 0,
                top: 0,
                right: self.physical_width as i32,
                bottom: self.physical_height as i32,
            };
            // Lock BEFORE handing the fence to native code, so a poisoned mutex
            // cannot leave a populated but unapplied transaction/current buffer.
            {
                let mut state = buffer
                    .state
                    .lock()
                    .map_err(|_| UiError::Fence("buffer state poisoned"))?;
                if !matches!(*state, BufferState::Free) {
                    return Err(UiError::Fence("selected buffer is not free"));
                }
                *state = BufferState::InUse;
            }
            unsafe {
                ASurfaceTransaction_setGeometry(
                    transaction.0,
                    self.refs.control,
                    &source,
                    &destination,
                    0,
                );
                ASurfaceTransaction_setZOrder(transaction.0, self.refs.control, 100);
                ASurfaceTransaction_setBufferDataSpace(transaction.0, self.refs.control, 142671872); // ADATASPACE_SRGB
                ASurfaceTransaction_setBufferTransparency(
                    transaction.0,
                    self.refs.control,
                    // API 29 defines TRANSLUCENT=1 for player overlays and
                    // OPAQUE=2 for the normal shell. The surface has real
                    // pixels in both modes, so do not use TRANSPARENT=0.
                    if scene.overlay { 1 } else { 2 },
                );
                ASurfaceTransaction_setBufferAlpha(transaction.0, self.refs.control, 1.0);
                ASurfaceTransaction_setVisibility(transaction.0, self.refs.control, 1);
                // setBuffer takes fence ownership, including eventual deletion
                // of the transaction. Never close/borrow this fd after transfer.
                ASurfaceTransaction_setBuffer(
                    transaction.0,
                    self.refs.control,
                    buffer.raw,
                    fence.map_or(-1, |fence| fence.into_raw_fd()),
                );
            }
            let previous = self.current.replace(buffer.clone());
            transaction.complete(&self.refs, previous, Some(buffer));
            transaction.apply();
            Ok(true)
        }
        /// Consume the owner on its render thread, immediately release GL/fonts,
        /// and return only native/callback lifetime state. Driver teardown calls
        /// are not forcibly cancellable, but this never waits/polls for callbacks
        /// or compositor release fences. The returned token is Send+Sync.
        pub fn retire(mut self) -> Result<UiRetirement, UiError> {
            self.reset()?;
            let retirement = UiRetirement {
                refs: self.refs.clone(),
            };
            drop(self);
            Ok(retirement)
        }
        /// Nonblocking acknowledgement for bounded retired-owner queues. True
        /// only after reset and every normal/detach completion callback returned.
        /// It does not wait for driver work or turn reset into a sync barrier.
        pub fn is_detached(&self) -> bool {
            self.teardown.is_none() && self.refs.pending.load(Ordering::Acquire) == 0
        }
        /// Asynchronously hide/detach the child and retire its current buffer.
        /// Idempotent, nonblocking; after success only drop/recreate is allowed.
        /// The primary MediaCodec window is neither disconnected nor mutated.
        pub fn reset(&mut self) -> Result<(), UiError> {
            if thread::current().id() != self.thread {
                return Err(UiError::WrongThread);
            }
            let Some(transaction) = self.teardown.take() else {
                return Ok(());
            };
            unsafe {
                ASurfaceTransaction_setVisibility(transaction.0, self.refs.control, 0);
                ASurfaceTransaction_setBuffer(
                    transaction.0,
                    self.refs.control,
                    ptr::null_mut(),
                    -1,
                );
                ASurfaceTransaction_reparent(transaction.0, self.refs.control, ptr::null_mut());
            }
            transaction.complete(&self.refs, self.current.take(), None);
            transaction.apply();
            Ok(())
        }
    }
    impl Drop for UiRenderer {
        fn drop(&mut self) {
            let _ = self.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_scene::{UiCard, UiScene};
    #[test]
    fn caps_only_the_ui_raster_not_the_native_video_output() {
        assert_eq!(raster_size(3840, 2160), Ok((1920, 1080)));
        assert_eq!(raster_size(4096, 2160), Ok((1920, 1012)));
        assert_eq!(raster_size(1080, 1920), Ok((607, 1080)));
        assert_eq!(raster_size(1280, 720), Ok((1280, 720)));
        assert_eq!(raster_size(0, 1080), Err(UiError::InvalidSize));
        assert_eq!(raster_size(u32::MAX, 1080), Err(UiError::InvalidSize));
    }
    #[test]
    fn controller_windows_use_the_actual_render_and_touch_geometry() {
        use crate::{
            ui::{Action, Item, Page, UiController},
            ui_layout::UiLayout,
            ui_scene::CardStyle,
        };
        for style in [CardStyle::Poster, CardStyle::GlassButton] {
            for count in [1, 4, 5, 17, 64, 128] {
                let mut controller = UiController::new();
                controller.open(
                    Page::Catalog,
                    "标题 Title",
                    (0..count)
                        .map(|n| Item {
                            card: UiCard::glass(n.to_string(), "").styled(style),
                            action: Action::Back,
                        })
                        .collect(),
                );
                for _ in 0..count * 2 {
                    let scene = controller.scene();
                    for (w, h) in [(400, 225), (1280, 720), (1920, 1080), (3840, 2160)] {
                        let layout = UiLayout::new(w, h, &scene);
                        let focused = layout
                            .rect(scene.focus_index)
                            .expect("focused card must be painted");
                        assert_eq!(
                            layout
                                .hit_test(focused.x + focused.w / 2.0, focused.y + focused.h / 2.0),
                            Some(scene.focus_index)
                        );
                        for index in 0..scene.items.len() {
                            let rect = layout.rect(index).unwrap();
                            assert!(rect.w > 0.0 && rect.h > 0.0);
                            assert!(rect.x >= 0.0 && rect.y >= 0.0);
                            assert!(
                                rect.x + rect.w <= w as f32 + 0.1
                                    && rect.y + rect.h <= h as f32 + 0.1
                            );
                            if style == CardStyle::Poster {
                                assert!((rect.h / layout.scale - 300.0).abs() < 0.01);
                            }
                        }
                    }
                    controller.key(22);
                }
            }
        }
    }
    #[test]
    fn subtitle_text_borrows_and_clock_generation_are_independent() {
        let track = tvbox_subtitle::TextTrack::load(
            b"1\n00:00:01,000 --> 00:00:02,000\n<b>Hello</b>",
            tvbox_subtitle::SubtitleFormat::Srt,
            tvbox_subtitle::Timeline::new(7, 0),
        )
        .unwrap();
        let dto = track.render(0, 7).unwrap().unwrap();
        let cues = [dto];
        let overlay = SubtitleOverlay {
            source_id: 1,
            track_id: 2,
            generation: 7,
            position_ms: 1000,
            video_rect: Some(SubtitleRect {
                x: 0.0,
                y: 280.0,
                width: 3840.0,
                height: 1600.0,
            }),
            font_scale: 1.0,
            content: SubtitleContent::Text(&cues),
        };
        let scene = UiScene::notice(99, "UI generation", "not a media clock");
        assert_ne!(scene.generation, overlay.generation);
        assert!(overlay.active(dto.generation, dto.start_ms, dto.end_ms));
        let rect = subtitle_bounds(&overlay, (3840, 2160), (1920, 1080)).unwrap();
        assert_eq!(
            (rect.x, rect.y, rect.w, rect.h),
            (0.0, 140.0, 1920.0, 800.0)
        );
        assert_eq!(
            cues[0].text.as_ptr(),
            track.subtitle().text(cues[0].cue).unwrap().as_ptr()
        );
        assert!(!overlay.active(8, dto.start_ms, dto.end_ms));
        assert!(!SubtitleOverlay {
            position_ms: 2000,
            ..overlay
        }
        .active(7, 1000, 2000));
        assert!(subtitle_bounds(
            &SubtitleOverlay {
                video_rect: Some(SubtitleRect {
                    x: f32::NAN,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0
                }),
                ..overlay
            },
            (3840, 2160),
            (1920, 1080)
        )
        .is_err());
    }
    #[test]
    fn borrowed_ass_fixture_preserves_static_runs_and_rejects_bad_ranges() {
        let source = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n[Events]\nFormat: Start,End,Text\nDialogue: 0:00:01.00,0:00:03.00,{\\b1\\i1\\u1\\s1\\an7\\1c&HFF0000&\\1a&H80&}中😀 End\n";
        let track = tvbox_subtitle::parse_ass_track(source.as_bytes()).unwrap();
        let dto = track.render(0, 0).unwrap().unwrap();
        let cues = [dto];
        let overlay = SubtitleOverlay {
            source_id: 1,
            track_id: 1,
            generation: 0,
            position_ms: 1500,
            video_rect: None,
            font_scale: 1.0,
            content: SubtitleContent::Ass {
                header: track.header(),
                cues: &cues,
            },
        };
        assert!(subtitle_bounds(&overlay, (1920, 1080), (1920, 1080)).is_ok());
        assert_eq!(dto.cue.layout.alignment, 7);
        assert!(
            dto.runs[0].style.bold
                && dto.runs[0].style.italic
                && dto.runs[0].style.underline
                && dto.runs[0].style.strikeout
        );
        assert_eq!(
            (dto.runs[0].style.primary.b, dto.runs[0].style.primary.a),
            (255, 127)
        );
        let bad_run = [tvbox_subtitle::ass::StyledRun {
            start_byte: 1,
            ..dto.runs[0]
        }];
        let bad_cues = [StyledCueDto {
            runs: &bad_run,
            ..dto
        }];
        let bad = SubtitleOverlay {
            content: SubtitleContent::Ass {
                header: track.header(),
                cues: &bad_cues,
            },
            ..overlay
        };
        assert!(subtitle_bounds(&bad, (1920, 1080), (1920, 1080)).is_err());
    }
    #[test]
    fn pgs_borrowed_frame_and_cropped_plane_bounds() {
        use tvbox_subtitle::pgs::{BitmapPlaneDto, Rect as PgsRect, Track};
        let mut source = Vec::new();
        let mut segment = |pts: u32, kind: u8, body: &[u8]| {
            source.extend_from_slice(b"PG");
            source.extend_from_slice(&pts.to_be_bytes());
            source.extend_from_slice(&[0; 4]);
            source.push(kind);
            source.extend_from_slice(&(body.len() as u16).to_be_bytes());
            source.extend_from_slice(body);
        };
        segment(
            90000,
            0x16,
            &[
                0, 20, 0, 10, 0x10, 0, 1, 0x80, 0, 0, 1, 0, 1, 0, 0x40, 0, 4, 0, 6,
            ],
        );
        segment(90000, 0x14, &[0, 0, 1, 255, 128, 128, 128]);
        segment(90000, 0x15, &[0, 1, 0, 0xc0, 0, 0, 6, 0, 2, 0, 1, 1, 1]);
        segment(90000, 0x80, &[]);
        segment(180000, 0x16, &[0, 20, 0, 10, 0x10, 0, 2, 0, 0, 0, 0]);
        segment(180000, 0x80, &[]);
        let mut track = Track::load(&source, tvbox_subtitle::Timeline::new(8, 0)).unwrap();
        let frame = track.render(0, 8).unwrap();
        let overlay = SubtitleOverlay {
            source_id: 3,
            track_id: 4,
            generation: 8,
            position_ms: 1000,
            video_rect: None,
            font_scale: 1.0,
            content: SubtitleContent::Bitmap(&frame),
        };
        assert!(subtitle_bounds(&overlay, (1920, 1080), (1920, 1080)).is_ok());
        let plane = frame.planes().next().unwrap();
        assert_eq!(plane.pixels, &[128; 8]);
        let crop = BitmapPlaneDto {
            source: PgsRect {
                x: 1,
                y: 0,
                width: 1,
                height: 1,
            },
            destination: PgsRect {
                x: 4,
                y: 6,
                width: 2,
                height: 2,
            },
            window: PgsRect {
                x: 5,
                y: 6,
                width: 1,
                height: 2,
            },
            ..plane
        };
        assert!(validate_bitmap_plane(&crop, 20, 10).is_ok());
        assert_eq!(crop.pixels.as_ptr(), plane.pixels.as_ptr());
        assert!(validate_bitmap_plane(
            &BitmapPlaneDto {
                stride: usize::MAX,
                height: 2,
                ..crop
            },
            20,
            10
        )
        .is_err());
        assert!(validate_bitmap_plane(
            &BitmapPlaneDto {
                source: PgsRect {
                    x: 2,
                    ..crop.source
                },
                ..crop
            },
            20,
            10
        )
        .is_err());
        let clipped = Rect {
            x: 4.0,
            y: 6.0,
            w: 2.0,
            h: 2.0,
        }
        .intersection(Rect {
            x: 5.0,
            y: 6.0,
            w: 1.0,
            h: 2.0,
        });
        assert_eq!((clipped.x, clipped.w), (5.0, 1.0));
    }
    #[test]
    fn empty_scene_and_small_geometry_are_bounded() {
        let scene = UiScene::notice(0, "TVBox", "正在启动");
        let layout = crate::ui_layout::UiLayout::new(320, 180, &scene);
        assert!(layout.rect(0).is_none());
        assert_eq!(layout.hit_test(160.0, 90.0), None);
        assert!((layout.scale - 0.25).abs() < 0.0001);
        assert_eq!(
            Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0
            }
            .inset(3.0)
            .w,
            0.0
        );
    }
}

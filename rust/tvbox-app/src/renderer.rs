//! Rust NativeActivity RGBA_8888 UI framebuffer renderer.
//!
//! Renders the Rust-owned TVBox shell pages (Boot / Home / Player / Settings / Error)
//! with clear TV-remote D-pad focus highlights directly into a pixel buffer (and
//! posts to `ANativeWindow` on `target_os = "android"`), with zero Java View/Canvas
//! involvement.

use crate::shell::{
    TvboxShellSnapshot, TVBOX_SHELL_PAGE_BOOT, TVBOX_SHELL_PAGE_ERROR, TVBOX_SHELL_PAGE_HOME,
    TVBOX_SHELL_PAGE_PLAYER, TVBOX_SHELL_PAGE_SETTINGS,
};

/// Render the current `TvboxShellSnapshot` into an `RGBA_8888` pixel buffer.
///
/// `stride_pixels` is the row stride in 32-bit pixels (must be `>= width`).
pub fn render_shell_rgba(
    snapshot: &TvboxShellSnapshot,
    pixels: &mut [u8],
    width: usize,
    height: usize,
    stride_pixels: usize,
) -> bool {
    if width == 0 || height == 0 || stride_pixels < width {
        return false;
    }
    let Some(required) = stride_pixels
        .checked_mul(height)
        .and_then(|v| v.checked_mul(4))
    else {
        return false;
    };
    if pixels.len() < required {
        return false;
    }

    // Validate bounded scalar inputs BEFORE changing the caller's framebuffer.
    let count = (snapshot.focus_count as usize).max(1);
    if count > 64 {
        return false;
    }
    let bg = match snapshot.page {
        TVBOX_SHELL_PAGE_BOOT => [12u8, 16, 26, 255],
        TVBOX_SHELL_PAGE_HOME => [16, 22, 34, 255],
        TVBOX_SHELL_PAGE_PLAYER => [6, 8, 12, 255],
        TVBOX_SHELL_PAGE_SETTINGS => [20, 24, 38, 255],
        TVBOX_SHELL_PAGE_ERROR => [44, 14, 18, 255],
        _ => [16, 20, 28, 255],
    };

    fill_rect(pixels, stride_pixels, 0, 0, width, height, bg);

    // Top status bar
    let bar_h = (height / 10).max(4).min(height);
    fill_rect(pixels, stride_pixels, 0, 0, width, bar_h, [26, 36, 56, 255]);

    // Render focusable TV cards for the active page
    let cols = count.min(4);
    let rows = (count + cols - 1) / cols;
    let pad_x = (width / 24).max(2);
    let pad_y = (height / 24).max(2);
    let usable_w = width.saturating_sub(pad_x * (cols + 1));
    let usable_h = height
        .saturating_sub(bar_h)
        .saturating_sub(pad_y * (rows + 1));
    let card_w = (usable_w / cols).max(2);
    let card_h = (usable_h / rows).max(2);

    for idx in 0..count {
        let col = idx % cols;
        let row = idx / cols;
        let x = pad_x + col * (card_w + pad_x);
        let y = bar_h + pad_y + row * (card_h + pad_y);
        let focused = idx == snapshot.focus_index as usize;
        let color = if focused {
            [56, 152, 255, 255]
        } else {
            [36, 46, 66, 255]
        };
        let draw_w = card_w.min(width.saturating_sub(x));
        let draw_h = card_h.min(height.saturating_sub(y));
        fill_rect(pixels, stride_pixels, x, y, draw_w, draw_h, color);
    }

    true
}

fn fill_rect(
    pixels: &mut [u8],
    stride_pixels: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    rgba: [u8; 4],
) {
    for row in y..y.saturating_add(h) {
        let start = (row * stride_pixels + x) * 4;
        let end = start + w * 4;
        if end > pixels.len() {
            break;
        }
        for px in pixels[start..end].chunks_exact_mut(4) {
            px.copy_from_slice(&rgba);
        }
    }
}

fn render_shell_rgb565(
    snapshot: &TvboxShellSnapshot,
    pixels: &mut [u8],
    width: usize,
    height: usize,
    stride_pixels: usize,
) -> bool {
    let Some(pixel_count) = stride_pixels.checked_mul(height) else {
        return false;
    };
    // The temporary source remains RGBA8888 before conversion to RGB565.
    let Some(byte_len) = pixel_count.checked_mul(4) else {
        return false;
    };
    // RGB565 is still used by several Android TV NativeActivity themes. Keep
    // the existing bounded scene rasterizer and convert its small shell frame
    // once, instead of rejecting the only producer format and leaving a black
    // window when the SurfaceControl overlay is unavailable.
    let mut rgba = vec![0u8; byte_len];
    if !render_shell_rgba(snapshot, &mut rgba, width, height, stride_pixels) {
        return false;
    }
    for y in 0..height {
        for x in 0..width {
            let src = (y * stride_pixels + x) * 4;
            let dst = (y * stride_pixels + x) * 2;
            if dst + 1 >= pixels.len() || src + 3 >= rgba.len() {
                return false;
            }
            let r = (rgba[src] as u16 >> 3) << 11;
            let g = (rgba[src + 1] as u16 >> 2) << 5;
            let b = rgba[src + 2] as u16 >> 3;
            let value = r | g | b;
            pixels[dst] = value as u8;
            pixels[dst + 1] = (value >> 8) as u8;
        }
    }
    true
}

#[cfg(target_os = "android")]
pub mod android {
    use super::{render_shell_rgb565, render_shell_rgba};
    use crate::ndk::{ANativeWindow_lock, ANativeWindow_unlockAndPost, NativeWindowBuffer};
    use crate::shell::{tvbox_shell_snapshot, TvboxShellSnapshot};
    use std::ffi::c_void;

    struct LockedWindow(*mut c_void);
    impl Drop for LockedWindow {
        fn drop(&mut self) {
            unsafe { ANativeWindow_unlockAndPost(self.0) };
        }
    }

    /// Lock the given `ANativeWindow`, draw the current Rust shell UI frame, and post it.
    ///
    /// # Safety
    /// `window` must be a valid referenced `ANativeWindow*` for the entire call.
    #[no_mangle]
    pub unsafe extern "C" fn tvbox_shell_render_window(window: *mut c_void) -> i32 {
        if window.is_null() {
            return 0;
        }
        let mut snapshot = TvboxShellSnapshot::default();
        if unsafe { tvbox_shell_snapshot(&mut snapshot) } == 0 {
            return 0;
        }
        i32::from(unsafe { render_window_snapshot(window, &snapshot) })
    }

    /// Draws only the submitted snapshot, not potentially newer global state.
    /// The NativeActivity render worker owns the window for this entire call.
    pub(crate) unsafe fn render_window_snapshot(
        window: *mut c_void,
        snapshot: &TvboxShellSnapshot,
    ) -> bool {
        if window.is_null() {
            return false;
        }
        let mut buffer = NativeWindowBuffer {
            width: 0,
            height: 0,
            stride: 0,
            format: 0,
            bits: std::ptr::null_mut(),
            reserved: [0; 6],
        };
        if unsafe { ANativeWindow_lock(window, &mut buffer, std::ptr::null_mut()) } != 0 {
            crate::ndk::android_log("CPU window lock failed");
            return false;
        }
        let _locked = LockedWindow(window);
        crate::ndk::android_log(&format!(
            "CPU window buffer {}x{} stride={} format={} bits={:p}",
            buffer.width, buffer.height, buffer.stride, buffer.format, buffer.bits
        ));
        if !buffer.bits.is_null()
            // Android TV devices commonly expose RGBX_8888 (format 2) even
            // when the activity requests an opaque fullscreen surface.  The
            // RGB channels have the same four byte layout as RGBA_8888, and
            // the unused X byte can safely receive the renderer's alpha.
            // Rejecting format 2 leaves a successfully locked window black
            // whenever the GPU child renderer is unavailable.
            && (buffer.format == 1 || buffer.format == 2 || buffer.format == 4)
            && buffer.width > 0
            && buffer.height > 0
            && buffer.stride >= buffer.width
        {
            let w = buffer.width as usize;
            let h = buffer.height as usize;
            let stride = buffer.stride as usize;
            let bytes_per_pixel = if buffer.format == 4 { 2 } else { 4 };
            if let Some(byte_len) = stride
                .checked_mul(h)
                .and_then(|v| v.checked_mul(bytes_per_pixel))
                .filter(|len| *len <= isize::MAX as usize)
            {
                let slice =
                    unsafe { std::slice::from_raw_parts_mut(buffer.bits.cast::<u8>(), byte_len) };
                if buffer.format == 4 {
                    render_shell_rgb565(snapshot, slice, w, h, stride)
                } else {
                    render_shell_rgba(snapshot, slice, w, h, stride)
                }
            } else {
                false
            }
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unbounded_focus_count_before_writing() {
        let snap = TvboxShellSnapshot {
            focus_count: u32::MAX,
            ..TvboxShellSnapshot::default()
        };
        let mut pixels = vec![0x55; 160 * 90 * 4];
        assert!(!render_shell_rgba(&snap, &mut pixels, 160, 90, 160));
        assert!(pixels.iter().all(|byte| *byte == 0x55));
    }

    #[test]
    fn tiny_framebuffers_keep_stride_padding_untouched() {
        let snap = TvboxShellSnapshot {
            focus_count: 8,
            ..TvboxShellSnapshot::default()
        };
        for width in 1..=24 {
            for height in 1..=24 {
                let stride = width + 3;
                let mut pixels = vec![0x55; stride * height * 4];
                assert!(render_shell_rgba(&snap, &mut pixels, width, height, stride));
                for y in 0..height {
                    assert!(pixels[(y * stride + width) * 4..(y + 1) * stride * 4]
                        .iter()
                        .all(|b| *b == 0x55));
                }
            }
        }
    }

    #[test]
    fn renders_home_page_and_highlights_focused_card() {
        let mut snap = TvboxShellSnapshot::default();
        snap.page = TVBOX_SHELL_PAGE_HOME;
        snap.focus_count = 8;
        snap.focus_index = 0;

        let width = 160;
        let height = 90;
        let mut frame0 = vec![0u8; width * height * 4];
        assert!(render_shell_rgba(&snap, &mut frame0, width, height, width));

        snap.focus_index = 1;
        let mut frame1 = vec![0u8; width * height * 4];
        assert!(render_shell_rgba(&snap, &mut frame1, width, height, width));

        // Moving D-pad focus must visibly update the rendered framebuffer.
        assert_ne!(frame0, frame1);
    }
}

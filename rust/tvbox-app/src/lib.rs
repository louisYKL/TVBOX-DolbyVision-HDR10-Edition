#![deny(unsafe_op_in_unsafe_fn)]
//! Single static archive for Android during migration. The JNI layer owns its
//! byte arrays; no borrowed JVM memory escapes the calling thread.
pub mod api_source;
pub mod dom_host;
mod footprint;
pub mod gpu_ui;
pub mod host;
pub mod icons;
pub mod live;
pub mod management;
pub mod motion;
#[cfg(target_os = "android")]
mod native_activity;
#[cfg(any(target_os = "android", test))]
mod ndk;
pub mod play_resolver;
pub mod pointer;
#[cfg(any(target_os = "android", test))]
mod pointer_tap;
pub mod poster;
pub mod proxy;
pub mod python_host;
pub mod qr;
#[cfg(any(target_os = "android", test))]
mod render_worker;
pub mod renderer;
pub mod runtime;
pub mod shell;
pub mod special_download;
pub mod subtitle;
pub mod subtitle_search;
pub mod ui;
pub mod ui_address_history;
pub mod ui_form;
pub mod ui_layout;
pub mod ui_scene;
#[cfg(any(target_os = "android", test))]
mod ui_text;
#[cfg(any(target_os = "android", test))]
mod ui_theme;
pub mod ui_webdav;
pub mod webdav;

pub use tvbox_network as network;
pub use tvbox_player::output;
pub use tvbox_player::range_cache;
pub use tvbox_subtitle as subtitle_core;

use std::{slice, str};

/// # Safety
/// `data` points to `len` readable bytes for this call.
#[no_mangle]
pub unsafe extern "C" fn tvbox_engine(data: *const u8, len: usize) -> i32 {
    if data.is_null() || len > 65536 {
        return 0;
    }
    str::from_utf8(unsafe { slice::from_raw_parts(data, len) })
        .ok()
        .and_then(tvbox_compat::engine)
        .map_or(0, |e| e as i32)
}

/// # Safety
/// JNI pins two readable buffers of their respective lengths, and provides a
/// writable length. Release a non-null result once using tvbox_free_config.
#[no_mangle]
pub unsafe extern "C" fn tvbox_config_paths(
    base: *const u8,
    n: usize,
    data: *const u8,
    len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    if base.is_null()
        || data.is_null()
        || out_len.is_null()
        || n > tvbox_config::MAX_BASE
        || len > tvbox_config::MAX_DOCUMENT
    {
        return std::ptr::null_mut();
    }
    let Ok(url) = str::from_utf8(unsafe { slice::from_raw_parts(base, n) }) else {
        return std::ptr::null_mut();
    };
    let Ok(bytes) = tvbox_config::resolve(url, unsafe { slice::from_raw_parts(data, len) }) else {
        return std::ptr::null_mut();
    };
    unsafe {
        *out_len = bytes.len();
    }
    Box::into_raw(bytes.into_boxed_slice()).cast()
}

/// # Safety
/// Exactly one call with the original pointer and size from tvbox_config_paths.
#[no_mangle]
pub unsafe extern "C" fn tvbox_free_config(data: *mut u8, len: usize) {
    if !data.is_null() {
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(data, len)));
        }
    }
}

/// # Safety
/// `input` points to `input_len` readable bytes, `palette` points to 256 readable
/// `u32` ARGB entries, and `output` points to `stride * height` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn tvbox_rust_decode_pgs(
    input: *const u8,
    input_len: usize,
    palette: *const u32,
    output: *mut u8,
    stride: usize,
    width: usize,
    height: usize,
) -> bool {
    if input.is_null() || palette.is_null() || output.is_null() || width == 0 || height == 0 {
        return false;
    }
    let Some(output_len) = stride.checked_mul(height) else {
        return false;
    };
    let input_slice = unsafe { slice::from_raw_parts(input, input_len) };
    let palette_slice = unsafe { slice::from_raw_parts(palette, 256) };
    let Ok(palette_arr): Result<&[u32; 256], _> = palette_slice.try_into() else {
        return false;
    };
    let output_slice = unsafe { slice::from_raw_parts_mut(output, output_len) };
    tvbox_subtitle::pgs::decode_pgs_rgba(
        input_slice,
        palette_arr,
        output_slice,
        stride,
        width,
        height,
    )
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TvboxTopologyInfo {
    pub logical_cores: u32,
    pub is_64bit: u32,
    pub worker_stack_bytes: u32,
    pub cpu_workers: u32,
    pub network_workers: u32,
    pub compat_workers: u32,
    pub quickjs_workers: u32,
    pub python_workers: u32,
    pub local_server_workers: u32,
}

/// # Safety
/// `out` must point to writable storage for one `TvboxTopologyInfo`.
#[no_mangle]
pub unsafe extern "C" fn tvbox_device_topology(out: *mut TvboxTopologyInfo) -> i32 {
    if out.is_null() {
        return 0;
    }
    let topo = tvbox_compat::DeviceTopology::detect();
    let info = TvboxTopologyInfo {
        logical_cores: topo.logical_cores as u32,
        is_64bit: u32::from(topo.is_64bit),
        worker_stack_bytes: topo.worker_stack_bytes as u32,
        cpu_workers: topo.cpu_workers as u32,
        network_workers: topo.network_workers as u32,
        compat_workers: topo.compat_workers as u32,
        quickjs_workers: topo.quickjs_workers as u32,
        python_workers: topo.python_workers as u32,
        local_server_workers: topo.local_server_workers as u32,
    };
    unsafe {
        *out = info;
    }
    1
}

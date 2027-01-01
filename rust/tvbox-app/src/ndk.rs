//! Minimal ABI declarations verified against Android NDK 26 native_activity.h,
//! input.h, looper.h and native_window.h. No app Java/JNI calls are made here.

use std::ffi::{c_char, c_int, c_void};

#[cfg(target_os = "android")]
pub(crate) fn android_log(message: &str) {
    use std::ffi::CString;
    let Ok(message) = CString::new(message) else {
        return;
    };
    // Keep the tag short because several Android TV builds truncate long tags.
    unsafe {
        __android_log_write(4, b"TVBoxRust\0".as_ptr().cast(), message.as_ptr());
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) fn android_log(_: &str) {}

#[repr(C)]
pub(crate) struct NativeActivity {
    pub callbacks: *mut NativeActivityCallbacks,
    pub vm: *mut c_void,
    pub env: *mut c_void,
    pub clazz: *mut c_void,
    pub internal_data_path: *const c_char,
    pub external_data_path: *const c_char,
    pub sdk_version: i32,
    pub instance: *mut c_void,
    pub asset_manager: *mut c_void,
    pub obb_path: *const c_char,
}

pub(crate) type ActivityCallback = Option<unsafe extern "C" fn(*mut NativeActivity)>;
pub(crate) type WindowCallback = Option<unsafe extern "C" fn(*mut NativeActivity, *mut c_void)>;

#[repr(C)]
pub(crate) struct NativeActivityCallbacks {
    pub on_start: ActivityCallback,
    pub on_resume: ActivityCallback,
    pub on_save_instance_state:
        Option<unsafe extern "C" fn(*mut NativeActivity, *mut usize) -> *mut c_void>,
    pub on_pause: ActivityCallback,
    pub on_stop: ActivityCallback,
    pub on_destroy: ActivityCallback,
    pub on_window_focus_changed: Option<unsafe extern "C" fn(*mut NativeActivity, c_int)>,
    pub on_native_window_created: WindowCallback,
    pub on_native_window_resized: WindowCallback,
    pub on_native_window_redraw_needed: WindowCallback,
    pub on_native_window_destroyed: WindowCallback,
    pub on_input_queue_created: WindowCallback,
    pub on_input_queue_destroyed: WindowCallback,
    pub on_content_rect_changed: Option<unsafe extern "C" fn(*mut NativeActivity, *const Rect)>,
    pub on_configuration_changed: ActivityCallback,
    pub on_low_memory: ActivityCallback,
}

#[repr(C)]
pub(crate) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub(crate) struct NativeWindowBuffer {
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: i32,
    pub bits: *mut c_void,
    pub reserved: [u32; 6],
}

#[cfg(target_os = "android")]
#[link(name = "android")]
extern "C" {
    pub(crate) fn ALooper_forThread() -> *mut c_void;
    pub(crate) fn ALooper_addFd(
        looper: *mut c_void,
        fd: i32,
        ident: i32,
        events: i32,
        callback: Option<unsafe extern "C" fn(i32, i32, *mut c_void) -> i32>,
        data: *mut c_void,
    ) -> i32;
    pub(crate) fn ALooper_removeFd(looper: *mut c_void, fd: i32) -> i32;
    pub(crate) fn AInputQueue_attachLooper(
        queue: *mut c_void,
        looper: *mut c_void,
        ident: c_int,
        callback: Option<unsafe extern "C" fn(c_int, c_int, *mut c_void) -> c_int>,
        data: *mut c_void,
    );
    pub(crate) fn AInputQueue_detachLooper(queue: *mut c_void);
    pub(crate) fn AInputQueue_getEvent(queue: *mut c_void, event: *mut *mut c_void) -> i32;
    pub(crate) fn AInputQueue_preDispatchEvent(queue: *mut c_void, event: *mut c_void) -> i32;
    pub(crate) fn AInputQueue_finishEvent(queue: *mut c_void, event: *mut c_void, handled: i32);
    pub(crate) fn AInputEvent_getType(event: *const c_void) -> i32;
    pub(crate) fn AInputEvent_getSource(event: *const c_void) -> i32;
    pub(crate) fn AKeyEvent_getAction(event: *const c_void) -> i32;
    pub(crate) fn AKeyEvent_getKeyCode(event: *const c_void) -> i32;
    pub(crate) fn AKeyEvent_getMetaState(event: *const c_void) -> i32;
    pub(crate) fn AKeyEvent_getRepeatCount(event: *const c_void) -> i32;
    pub(crate) fn AMotionEvent_getAction(event: *const c_void) -> i32;
    pub(crate) fn AMotionEvent_getMetaState(event: *const c_void) -> i32;
    pub(crate) fn AMotionEvent_getPointerCount(event: *const c_void) -> usize;
    pub(crate) fn AMotionEvent_getPointerId(event: *const c_void, index: usize) -> i32;
    pub(crate) fn AMotionEvent_getX(event: *const c_void, index: usize) -> f32;
    pub(crate) fn AMotionEvent_getY(event: *const c_void, index: usize) -> f32;
    pub(crate) fn AMotionEvent_getEventTime(event: *const c_void) -> i64;
    pub(crate) fn AMotionEvent_getToolType(event: *const c_void, index: usize) -> i32;
    pub(crate) fn AMotionEvent_getButtonState(event: *const c_void) -> i32;
    pub(crate) fn AMotionEvent_getAxisValue(event: *const c_void, axis: i32, index: usize) -> f32;
    pub(crate) fn ANativeActivity_finish(activity: *mut NativeActivity);
    pub(crate) fn AAssetManager_open(
        mgr: *mut c_void,
        filename: *const c_char,
        mode: c_int,
    ) -> *mut c_void;
    pub(crate) fn AAsset_getLength64(asset: *mut c_void) -> i64;
    pub(crate) fn AAsset_read(asset: *mut c_void, buf: *mut c_void, count: usize) -> c_int;
    pub(crate) fn AAsset_close(asset: *mut c_void);
}

#[cfg(target_os = "android")]
#[link(name = "log")]
extern "C" {
    fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

#[cfg(target_os = "android")]
#[link(name = "nativewindow")]
extern "C" {
    pub(crate) fn ANativeWindow_acquire(window: *mut c_void);
    pub(crate) fn ANativeWindow_release(window: *mut c_void);
    pub(crate) fn ANativeWindow_getWidth(window: *mut c_void) -> i32;
    pub(crate) fn ANativeWindow_getHeight(window: *mut c_void) -> i32;
    pub(crate) fn ANativeWindow_lock(
        window: *mut c_void,
        buffer: *mut NativeWindowBuffer,
        dirty: *mut Rect,
    ) -> i32;
    pub(crate) fn ANativeWindow_unlockAndPost(window: *mut c_void) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    #[test]
    fn native_abi_matches_ndk_for_both_pointer_widths() {
        let pointer = size_of::<*mut c_void>();
        assert_eq!(size_of::<NativeActivityCallbacks>(), 16 * pointer);
        assert_eq!(
            size_of::<NativeActivity>(),
            if pointer == 8 { 80 } else { 40 }
        );
        assert_eq!(
            size_of::<NativeWindowBuffer>(),
            if pointer == 8 { 48 } else { 44 }
        );
        assert_eq!(align_of::<NativeActivity>(), pointer);
        assert_eq!(size_of::<Rect>(), 16);
    }
}

//! Rust lifecycle, Surface and initial page-navigation state.
//!
//! NativeActivity owns one `ShellState` per activity. The C ABI below retains a
//! separate compatibility instance; native callbacks do not depend on it. This
//! state is not yet the complete catalog/settings/player business UI.

use std::sync::{Mutex, OnceLock};

pub const TVBOX_SHELL_LIFECYCLE_CREATED: u32 = 1;
pub const TVBOX_SHELL_LIFECYCLE_STARTED: u32 = 2;
pub const TVBOX_SHELL_LIFECYCLE_RESUMED: u32 = 3;
pub const TVBOX_SHELL_LIFECYCLE_PAUSED: u32 = 4;
pub const TVBOX_SHELL_LIFECYCLE_STOPPED: u32 = 5;
pub const TVBOX_SHELL_LIFECYCLE_DESTROYED: u32 = 6;

pub const TVBOX_SHELL_INPUT_NONE: u32 = 0;
pub const TVBOX_SHELL_INPUT_KEY: u32 = 1;
pub const TVBOX_SHELL_INPUT_MOTION: u32 = 2;

pub const TVBOX_SHELL_PAGE_BOOT: u32 = 0;
pub const TVBOX_SHELL_PAGE_HOME: u32 = 1;
pub const TVBOX_SHELL_PAGE_PLAYER: u32 = 2;
pub const TVBOX_SHELL_PAGE_SETTINGS: u32 = 3;
pub const TVBOX_SHELL_PAGE_ERROR: u32 = 4;

// Android KeyEvent codes used by TV remotes and D-pads.
const KEY_BACK: i32 = 4;
const KEY_DPAD_UP: i32 = 19;
const KEY_DPAD_DOWN: i32 = 20;
const KEY_DPAD_LEFT: i32 = 21;
const KEY_DPAD_RIGHT: i32 = 22;
const KEY_DPAD_CENTER: i32 = 23;
const KEY_ENTER: i32 = 66;
const KEY_ACTION_DOWN: i32 = 0;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TvboxShellSnapshot {
    pub lifecycle: u32,
    pub page: u32,
    pub has_surface: u32,
    pub has_focus: u32,
    pub focus_index: u32,
    pub focus_count: u32,
    pub surface: usize,
    pub surface_width: i32,
    pub surface_height: i32,
    pub input_type: u32,
    pub input_action: i32,
    pub input_code: i32,
    pub input_meta: i32,
    pub input_x: f32,
    pub input_y: f32,
    pub generation: u64,
}

#[derive(Debug)]
pub(crate) struct ShellState {
    lifecycle: u32,
    page: u32,
    focus_index: u32,
    surface: usize,
    surface_width: i32,
    surface_height: i32,
    has_focus: bool,
    input_type: u32,
    input_action: i32,
    input_code: i32,
    input_meta: i32,
    input_x: f32,
    input_y: f32,
    generation: u64,
}

fn focus_count(page: u32) -> u32 {
    match page {
        TVBOX_SHELL_PAGE_HOME => 8,
        TVBOX_SHELL_PAGE_PLAYER => 5,
        TVBOX_SHELL_PAGE_SETTINGS => 6,
        TVBOX_SHELL_PAGE_ERROR => 1,
        _ => 1,
    }
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            lifecycle: TVBOX_SHELL_LIFECYCLE_DESTROYED,
            page: TVBOX_SHELL_PAGE_BOOT,
            focus_index: 0,
            surface: 0,
            surface_width: 0,
            surface_height: 0,
            has_focus: false,
            input_type: 0,
            input_action: 0,
            input_code: 0,
            input_meta: 0,
            input_x: 0.0,
            input_y: 0.0,
            generation: 0,
        }
    }
}

impl ShellState {
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn create() -> Self {
        let mut state = Self::default();
        state.reset();
        state
    }

    pub(crate) fn lifecycle(&mut self, lifecycle: u32) {
        if self.lifecycle == TVBOX_SHELL_LIFECYCLE_DESTROYED {
            return;
        }
        self.lifecycle = lifecycle;
        if lifecycle == TVBOX_SHELL_LIFECYCLE_DESTROYED {
            self.has_focus = false;
            self.clear_surface();
        }
    }

    pub(crate) fn focus(&mut self, focused: bool) {
        if self.lifecycle != TVBOX_SHELL_LIFECYCLE_DESTROYED {
            self.has_focus = focused;
        }
    }

    pub(crate) fn surface_created(&mut self, surface: usize, width: i32, height: i32) -> i32 {
        if self.lifecycle == TVBOX_SHELL_LIFECYCLE_DESTROYED || surface == 0 {
            return 0;
        }
        self.surface = surface;
        self.surface_width = width.max(0);
        self.surface_height = height.max(0);
        1
    }

    pub(crate) fn surface_resized(&mut self, surface: usize, width: i32, height: i32) {
        if surface != 0 && self.surface == surface {
            self.surface_width = width.max(0);
            self.surface_height = height.max(0);
        }
    }

    pub(crate) fn surface_destroyed(&mut self, surface: usize) {
        if surface == 0 || self.surface == surface {
            self.clear_surface();
        }
    }

    pub(crate) fn set_page(&mut self, page: u32) -> i32 {
        if self.lifecycle == TVBOX_SHELL_LIFECYCLE_DESTROYED || page > TVBOX_SHELL_PAGE_ERROR {
            return 0;
        }
        self.page = page;
        self.focus_index = 0;
        1
    }

    pub(crate) fn input(
        &mut self,
        input_type: u32,
        action: i32,
        code: i32,
        x: f32,
        y: f32,
        meta: i32,
    ) -> i32 {
        if self.lifecycle == TVBOX_SHELL_LIFECYCLE_DESTROYED {
            return 0;
        }
        self.input_type = input_type;
        self.input_action = action;
        self.input_code = code;
        self.input_meta = meta;
        self.input_x = x;
        self.input_y = y;
        if self.lifecycle != TVBOX_SHELL_LIFECYCLE_RESUMED
            || !self.has_focus
            || input_type != TVBOX_SHELL_INPUT_KEY
            || action != KEY_ACTION_DOWN
        {
            return 0;
        }
        let count = focus_count(self.page);
        match code {
            KEY_DPAD_UP | KEY_DPAD_LEFT => {
                self.focus_index = (self.focus_index + count - 1) % count;
                1
            }
            KEY_DPAD_DOWN | KEY_DPAD_RIGHT => {
                self.focus_index = (self.focus_index + 1) % count;
                1
            }
            KEY_BACK if self.page != TVBOX_SHELL_PAGE_HOME => {
                self.set_page(TVBOX_SHELL_PAGE_HOME);
                1
            }
            KEY_DPAD_CENTER | KEY_ENTER => match (self.page, self.focus_index) {
                (TVBOX_SHELL_PAGE_BOOT | TVBOX_SHELL_PAGE_ERROR, _) => {
                    self.set_page(TVBOX_SHELL_PAGE_HOME)
                }
                (TVBOX_SHELL_PAGE_HOME, 7) => self.set_page(TVBOX_SHELL_PAGE_SETTINGS),
                _ => 0, // No business action implemented: never pretend to execute one.
            },
            _ => 0,
        }
    }

    /// Versioned scalar navigation only: never persist pointers or live objects.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn save_navigation(&self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(b"TVRS");
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.page.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.focus_index.to_le_bytes());
        bytes
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn restore_navigation(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() != 16 || &bytes[..4] != b"TVRS" || bytes[4..8] != 1u32.to_le_bytes() {
            return false;
        }
        let Some(page) = bytes[8..12].try_into().ok().map(u32::from_le_bytes) else {
            return false;
        };
        let Some(index) = bytes[12..16].try_into().ok().map(u32::from_le_bytes) else {
            return false;
        };
        if self.lifecycle == TVBOX_SHELL_LIFECYCLE_DESTROYED
            || page > TVBOX_SHELL_PAGE_ERROR
            || index >= focus_count(page)
        {
            return false;
        }
        self.page = page;
        self.focus_index = index;
        true
    }

    fn reset(&mut self) {
        let generation = self.generation.wrapping_add(1).max(1);
        *self = Self {
            lifecycle: TVBOX_SHELL_LIFECYCLE_CREATED,
            generation,
            ..Self::default()
        };
    }

    fn clear_surface(&mut self) {
        self.surface = 0;
        self.surface_width = 0;
        self.surface_height = 0;
    }

    pub(crate) fn snapshot(&self) -> TvboxShellSnapshot {
        TvboxShellSnapshot {
            lifecycle: self.lifecycle,
            page: self.page,
            has_surface: u32::from(self.surface != 0),
            has_focus: u32::from(self.has_focus),
            focus_index: self.focus_index,
            focus_count: focus_count(self.page),
            surface: self.surface,
            surface_width: self.surface_width,
            surface_height: self.surface_height,
            input_type: self.input_type,
            input_action: self.input_action,
            input_code: self.input_code,
            input_meta: self.input_meta,
            input_x: self.input_x,
            input_y: self.input_y,
            generation: self.generation,
        }
    }
}

static SHELL: OnceLock<Mutex<ShellState>> = OnceLock::new();

fn shell() -> &'static Mutex<ShellState> {
    SHELL.get_or_init(|| Mutex::new(ShellState::default()))
}

fn with_shell<R>(f: impl FnOnce(&mut ShellState) -> R) -> R {
    // A panic in one callback must not leave every later Android callback
    // unusable. The process is still responsible for deciding whether to abort.
    let mut state = shell()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut state)
}

#[no_mangle]
pub extern "C" fn tvbox_shell_create() -> i32 {
    with_shell(|state| {
        state.reset();
        1
    })
}

#[no_mangle]
pub extern "C" fn tvbox_shell_on_start() {
    with_shell(|state| state.lifecycle(TVBOX_SHELL_LIFECYCLE_STARTED));
}

#[no_mangle]
pub extern "C" fn tvbox_shell_on_resume() {
    with_shell(|state| state.lifecycle(TVBOX_SHELL_LIFECYCLE_RESUMED));
}

#[no_mangle]
pub extern "C" fn tvbox_shell_on_pause() {
    with_shell(|state| state.lifecycle(TVBOX_SHELL_LIFECYCLE_PAUSED));
}

#[no_mangle]
pub extern "C" fn tvbox_shell_on_stop() {
    with_shell(|state| state.lifecycle(TVBOX_SHELL_LIFECYCLE_STOPPED));
}

#[no_mangle]
pub extern "C" fn tvbox_shell_on_destroy() {
    with_shell(|state| state.lifecycle(TVBOX_SHELL_LIFECYCLE_DESTROYED));
}

#[no_mangle]
pub extern "C" fn tvbox_shell_on_focus(has_focus: i32) {
    with_shell(|state| state.focus(has_focus != 0));
}

#[no_mangle]
pub extern "C" fn tvbox_shell_surface_created(surface: usize, width: i32, height: i32) -> i32 {
    with_shell(|state| state.surface_created(surface, width, height))
}

#[no_mangle]
pub extern "C" fn tvbox_shell_surface_resized(surface: usize, width: i32, height: i32) {
    with_shell(|state| state.surface_resized(surface, width, height));
}

#[no_mangle]
pub extern "C" fn tvbox_shell_surface_destroyed(surface: usize) {
    with_shell(|state| state.surface_destroyed(surface));
}

/// Records an Android key or motion event and applies the Rust-owned D-pad
/// navigation policy. Key events are consumed only when this state machine has
/// a meaningful action; unknown keys and motions remain available to a caller.
#[no_mangle]
pub extern "C" fn tvbox_shell_input(
    input_type: u32,
    action: i32,
    code: i32,
    x: f32,
    y: f32,
    meta: i32,
) -> i32 {
    with_shell(|state| state.input(input_type, action, code, x, y, meta))
}

#[no_mangle]
pub extern "C" fn tvbox_shell_set_page(page: u32) -> i32 {
    with_shell(|state| state.set_page(page))
}

/// Copies a stable, scalar snapshot to the caller. No Rust-owned memory crosses
/// the ABI and `surface` is only an opaque observation, never dereferenced here.
///
/// # Safety
/// `out` must point to writable storage for one `TvboxShellSnapshot`.
#[no_mangle]
pub unsafe extern "C" fn tvbox_shell_snapshot(out: *mut TvboxShellSnapshot) -> i32 {
    if out.is_null() {
        return 0;
    }
    let snapshot = with_shell(|state| state.snapshot());
    unsafe {
        *out = snapshot;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn native_activity_instances_have_independent_lifetimes() {
        let mut first = ShellState::create();
        let mut second = ShellState::create();
        first.set_page(TVBOX_SHELL_PAGE_SETTINGS);
        second.set_page(TVBOX_SHELL_PAGE_HOME);
        first.surface_created(42, 1920, 1080);
        second.surface_created(43, 1280, 720);
        first.lifecycle(TVBOX_SHELL_LIFECYCLE_DESTROYED);
        assert_eq!(first.snapshot().has_surface, 0);
        assert_eq!(second.snapshot().surface, 43);
        assert_eq!(second.snapshot().page, TVBOX_SHELL_PAGE_HOME);
    }

    #[test]
    fn restores_navigation_but_never_surface_or_focus() {
        let mut original = ShellState::create();
        original.lifecycle(TVBOX_SHELL_LIFECYCLE_RESUMED);
        original.focus(true);
        original.set_page(TVBOX_SHELL_PAGE_SETTINGS);
        original.surface_created(42, 1920, 1080);
        original.input(TVBOX_SHELL_INPUT_KEY, 0, KEY_DPAD_RIGHT, 0.0, 0.0, 0);
        let saved = original.save_navigation();
        let mut restored = ShellState::create();
        assert!(restored.restore_navigation(&saved));
        assert_eq!(restored.snapshot().focus_index, 1);
        assert_eq!(restored.snapshot().page, TVBOX_SHELL_PAGE_SETTINGS);
        assert_eq!(restored.snapshot().has_surface, 0);
        assert_eq!(restored.snapshot().has_focus, 0);
        for len in 0..16 {
            assert!(!restored.restore_navigation(&saved[..len]));
        }
        let mut invalid = saved;
        invalid[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert!(!restored.restore_navigation(&invalid));
        invalid = saved;
        invalid[12..16].copy_from_slice(&99u32.to_le_bytes());
        assert!(!restored.restore_navigation(&invalid));
        assert_eq!(restored.snapshot().focus_index, 1);
    }

    #[test]
    fn consumes_only_foreground_navigation_with_implemented_actions() {
        let mut state = ShellState::create();
        state.set_page(TVBOX_SHELL_PAGE_HOME);
        let press =
            |state: &mut ShellState, key| state.input(TVBOX_SHELL_INPUT_KEY, 0, key, 0.0, 0.0, 0);
        assert_eq!(press(&mut state, KEY_DPAD_RIGHT), 0);
        state.lifecycle(TVBOX_SHELL_LIFECYCLE_RESUMED);
        state.focus(true);
        assert_eq!(press(&mut state, KEY_DPAD_CENTER), 0); // No catalog action yet.
        assert_eq!(press(&mut state, KEY_BACK), 0); // Framework can close the activity.
        for _ in 0..7 {
            assert_eq!(press(&mut state, KEY_DPAD_RIGHT), 1);
        }
        assert_eq!(press(&mut state, KEY_DPAD_CENTER), 1);
        assert_eq!(state.snapshot().page, TVBOX_SHELL_PAGE_SETTINGS);
        state.lifecycle(TVBOX_SHELL_LIFECYCLE_PAUSED);
        assert_eq!(press(&mut state, KEY_DPAD_RIGHT), 0);
        assert_eq!(state.snapshot().focus_index, 0);
    }

    #[test]
    fn dpad_navigation_is_consumed_and_back_returns_home() {
        let _guard = TEST_LOCK.lock().unwrap();
        tvbox_shell_create();
        tvbox_shell_on_start();
        tvbox_shell_on_resume();
        tvbox_shell_on_focus(1);
        assert_eq!(tvbox_shell_set_page(TVBOX_SHELL_PAGE_SETTINGS), 1);
        assert_eq!(
            tvbox_shell_input(
                TVBOX_SHELL_INPUT_KEY,
                KEY_ACTION_DOWN,
                KEY_DPAD_RIGHT,
                0.0,
                0.0,
                0
            ),
            1
        );
        assert_eq!(
            tvbox_shell_input(
                TVBOX_SHELL_INPUT_KEY,
                KEY_ACTION_DOWN,
                KEY_DPAD_RIGHT,
                0.0,
                0.0,
                0
            ),
            1
        );
        let mut snapshot = TvboxShellSnapshot::default();
        assert_eq!(unsafe { tvbox_shell_snapshot(&mut snapshot) }, 1);
        assert_eq!(snapshot.page, TVBOX_SHELL_PAGE_SETTINGS);
        assert_eq!(snapshot.focus_index, 2);
        assert_eq!(snapshot.focus_count, 6);
        assert_eq!(
            tvbox_shell_input(
                TVBOX_SHELL_INPUT_KEY,
                KEY_ACTION_DOWN,
                KEY_BACK,
                0.0,
                0.0,
                0
            ),
            1
        );
        assert_eq!(unsafe { tvbox_shell_snapshot(&mut snapshot) }, 1);
        assert_eq!(snapshot.page, TVBOX_SHELL_PAGE_HOME);
        assert_eq!(snapshot.focus_index, 0);
        assert_eq!(
            tvbox_shell_input(TVBOX_SHELL_INPUT_KEY, KEY_ACTION_DOWN, 999, 0.0, 0.0, 0),
            0
        );
    }
    #[test]
    fn lifecycle_surface_and_page_are_bounded() {
        let _guard = TEST_LOCK.lock().unwrap();
        tvbox_shell_create();
        tvbox_shell_on_start();
        tvbox_shell_on_resume();
        assert_eq!(tvbox_shell_surface_created(42, 1920, 1080), 1);
        assert_eq!(tvbox_shell_set_page(TVBOX_SHELL_PAGE_HOME), 1);
        assert_eq!(tvbox_shell_set_page(TVBOX_SHELL_PAGE_ERROR + 1), 0);

        let mut snapshot = TvboxShellSnapshot::default();
        assert_eq!(unsafe { tvbox_shell_snapshot(&mut snapshot) }, 1);
        assert_eq!(snapshot.lifecycle, TVBOX_SHELL_LIFECYCLE_RESUMED);
        assert_eq!(snapshot.page, TVBOX_SHELL_PAGE_HOME);
        assert_eq!(snapshot.has_surface, 1);
        assert_eq!(snapshot.surface_width, 1920);

        tvbox_shell_surface_destroyed(42);
        tvbox_shell_on_destroy();
        assert_eq!(unsafe { tvbox_shell_snapshot(&mut snapshot) }, 1);
        assert_eq!(snapshot.lifecycle, TVBOX_SHELL_LIFECYCLE_DESTROYED);
        assert_eq!(snapshot.has_surface, 0);
    }
}

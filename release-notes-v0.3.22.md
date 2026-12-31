# TVBox 0.3.22

## Rust 重构版本

0.3.22 includes the completed Rust-side parity fixes added after the 0.3.21 build.

- Backup settings list bounded snapshots and support restoring or deleting a named snapshot with path and document validation.
- Android NativeActivity reads `Display.HdrCapabilities`, passes the supported output mask to Rust playback sessions, and shows the capability summary in settings.
- Wallpaper controls support refresh and reset while keeping poster memory bounded.
- ARM32 and ARM64 APKs are pure Rust NativeActivity packages with zero DEX files.

## Verification

- Workspace tests passed through `check-rust.ps1 -Targets host,armeabi-v7a,arm64-v8a -Tests -Format`.
- Final APK verification passed for `armeabi-v7a` and `arm64-v8a` with 16 KiB ELF load alignment, Rust NativeActivity exports, signature checks and zero DEX files.
- No emulator or physical device was started, as requested. Device playback, visual comparison, HDR output and runtime performance measurements remain maintainer checks after download.
- Build inputs, caches and intermediates are restricted to `E:\tools` and `E:\tools\toolscache`.

Kad DHT source discovery, encrypted eD2k handshakes, AICH, UDP reask and complex multi source recovery remain explicit protocol boundaries with bounded errors.

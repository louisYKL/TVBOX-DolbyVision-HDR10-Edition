# TVBox 0.3.23

## Startup stability fix

- Android HDR capability discovery now runs after NativeActivity receives a real window. Launchers that do not expose a Display during `onCreate` no longer risk terminating the app before the first frame.
- The Rust playback session still receives the capability mask after the window callback, and the settings page keeps the capability summary.

## Built-in subscription defaults

- A new installation without a saved runtime subscription starts with `http://www.饭太硬.cc/tv` for VOD and `http://tvlive.995116.xyz/` for live TV.
- Existing user addresses remain authoritative. Clearing an address remains a persistent clear operation.

## Verification

- The complete workspace test run passed with 477 tests and 0 failures using locked offline dependencies, including 239 `tvbox-app` tests. The host log is stored at `E:\tools\toolscache\tvbox\rust-parity-host-20261231-120519-6fcf5f8a.log`.
- ARM32 and ARM64 release checks passed without compiler warnings. The logs are stored at `E:\tools\toolscache\tvbox\rust-parity-armeabi-v7a-20261231-120519-6fcf5f8a.log` and `E:\tools\toolscache\tvbox\rust-parity-arm64-v8a-20261231-120519-6fcf5f8a.log`.
- The final APKs contain no DEX files, use the Rust NativeActivity entry, and pass ELF class, architecture, 16 KiB alignment, signature, zip alignment, and manifest checks.
- APK build artifacts are in `E:\tools\tvbox\artifacts\20261231-120630-d917de1cb3754c67a9f7f32146335ad0`.
- Device and emulator execution were not used for this release. The Windows x86_64 host cannot run the ARM64 AVD, and the remote ARM adb target remained offline.

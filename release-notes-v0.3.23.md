# TVBox 0.3.23

## Startup stability fix

- Android HDR capability discovery now runs after NativeActivity receives a real window. Launchers that do not expose a Display during `onCreate` no longer risk terminating the app before the first frame.
- The Rust playback session still receives the capability mask after the window callback, and the settings page keeps the capability summary.

## Built-in subscription defaults

- A new installation without a saved runtime subscription starts with `http://www.饭太硬.cc/tv` for VOD and `http://tvlive.995116.xyz/` for live TV.
- Existing user addresses remain authoritative. Clearing an address remains a persistent clear operation.

## Verification

- Host and ARM32/ARM64 Rust checks pass with locked offline dependencies.
- The x86_64 emulator cannot install the ARM only APKs because Android reports `INSTALL_FAILED_NO_MATCHING_ABIS`. An ARM64 system image is present but the Windows x86_64 emulator cannot run it. No emulator result is represented as an app pass.
- Final ARM32 and ARM64 APK verification remains required before release.

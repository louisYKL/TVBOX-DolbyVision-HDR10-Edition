# Local build environment — Rust parity restoration

Project build subprocesses redirect tools, SDKs, caches and intermediates to `E:\tools` / `E:\tools\toolscache\tvbox`, and run offline (`CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0`). This does not relocate the already running Claude executable/session storage; C-drive harness outputs remain a separate cleanup issue. Project `.claude/settings.json` sets E-drive temporary/cache environment defaults for subsequent sessions. Do not claim global C-drive cleanliness from build-script isolation.

Application entry and control code are Rust, but FFmpeg, QuickJS, CPython and Android framework/JVM dependencies are not Rust implementations. Current UI/feature parity is incomplete; see [PARITY.md](PARITY.md).

| Purpose | Location |
| --- | --- |
| Rust toolchain + Android std (`armv7-linux-androideabi`, `aarch64-linux-android`) | `E:\tools\rustup\toolchains\stable-x86_64-pc-windows-gnu` |
| Cargo offline registry | `E:\tools\cargo` (versions locked in `rust\Cargo.lock`) |
| Android SDK / NDK / Build Tools | `E:\tools\android-sdk` (API 34, NDK 26.3.11579264, Build Tools 34.0.0) |
| libclang (for `rquickjs-sys` Android bindgen) | `E:\tools\toolscache\tvbox\quickjs-build\libclang-18.1.1\clang\native` |
| FFmpeg 8 static Android SDK (`armeabi-v7a`, `arm64-v8a`) | `E:\tools\tvbox\ffmpeg-sdk` |
| Isolated Python 3.11 Android SDK (`libtvbox_python_worker.so`, `libpython3.11.so`, `python311.zip`) | `E:\tools\tvbox\python-sdk` |
| JDK 11 (only for `apksigner.jar` / `keytool.exe`) | `E:\tools\jdk-11` |
| Shared Cargo target cache & per-run temp | `E:\tools\toolscache\tvbox` |
| Historical signing keystore | `E:\tools\tvbox\signing\debug.keystore` |
| Final release APKs, `SHA256SUMS.txt`, logs & verification reports | `E:\tools\tvbox\artifacts\<run>` |

From the repository root in PowerShell 7 (`pwsh.exe -NoProfile`):

```powershell
.\scripts\check-rust.ps1 -Tests -Format
.\build-local.ps1
.\scripts\verify-local.ps1 -RunId '<run printed by build-local>'
```

`check-rust.ps1` tests the host workspace and checks both Android Rust configurations, writing one E-drive log per target. `build-local.ps1` runs formatting/tests, links both Android application libraries, packages and signs APKs, and removes only its own per-run intermediates. `verify-local.ps1` checks packaging/ELF/signature attributes, not runtime launch, GLSL compilation, UI parity, legacy-data migration, playback or HDR. Passing these scripts is necessary but insufficient for release.

For device/emulator acceptance, use only existing E-drive tooling and keep screenshots, logs and device profiles under `E:\tools\toolscache\tvbox`. Do not download an SDK image or dependency outside this tree.

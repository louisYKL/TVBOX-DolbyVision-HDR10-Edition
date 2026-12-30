# Local build environment — 0.3.16 pure-Rust edition

All build tools, SDKs, caches, and run intermediates stay strictly under `E:\tools` and `E:\tools\toolscache\tvbox`. Builds and tests are completely offline (`CARGO_NET_OFFLINE=true`, `RUSTUP_AUTO_INSTALL=0`). No Gradle, Java application code, or C++ JNI bridge is used.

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
.\build-local.ps1
.\scripts\verify-local.ps1 -RunId '<run printed by build-local>'
```

`build-local.ps1` runs `cargo fmt --all --check`, `cargo test --offline --locked --workspace`, cross-compiles `tvbox-app` (`cdylib`, release, 16 KiB LOAD alignment, FFmpeg static link with `--wrap=avio_find_protocol_name`) for both `armeabi-v7a` and `arm64-v8a`, packages single-ABI pure-Rust APKs (`android:hasCode="false"`, 0 DEX files) with `aapt2`, `zipalign`, and `apksigner`, and removes per-run temporary directories on exit.

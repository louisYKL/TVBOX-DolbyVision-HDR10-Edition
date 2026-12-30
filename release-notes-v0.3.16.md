# TVBox 0.3.16 (Pure Rust Edition)

## Highlights

- **100% Rust Rewrite**: Removed all legacy Java application code, ExoPlayer, Doikki, QuickJS-Java, Chaquopy/Pyramid-Java, C++ JNI bridges, and Gradle build files. Both release APKs ship with `android:hasCode="false"` and **0 DEX files**, launching directly into Rust via `android.app.NativeActivity` (`ANativeActivity_onCreate`).
- **Native Media & Playback (`tvbox-player`, `tvbox-media`, `tvbox-subtitle`)**:
  - Single-owner statically linked FFmpeg 8 demuxer (`--wrap=avio_find_protocol_name`) integrated with Rust HTTP/HTTPS (`reqwest` + `rustls`) and bounded 24 MiB Range caching.
  - Android NDK `AMediaCodec` video/audio decoding, `AAudio` PCM output, HEVC Dolby Vision RPU/EL filtering, PCM multi-channel downmix, strict HDR/DV/HLG/HDR10+ evidence matrix, and `ASurfaceControl` color-space/HDR metadata control.
  - Native SRT, WebVTT, ASS, and PGS bitmap subtitle parsing and timeline indexing.
- **Native Crawlers & Compatibility (`tvbox-compat`, `tvbox-app`)**:
  - Embedded `rquickjs` QuickJS worker pool (up to 3 bounded 16 MiB runtimes + single-core foreground mode), native AES/RSA/Hash/Base64 crypto host, and native HTML/CSS DOM host (`html5ever` / `scraper`).
  - Isolated Python 3.11 UDS subprocess pool with pure-Rust runner (`libtvbox_python_worker.so`) and automatic `python311.zip` stdlib provisioning from APK assets.
  - OpenGL ES 3 GPU UI with `AFontMatcher` + `ab_glyph` system CJK/Latin font rasterization, WebDAV browser, live TV, search, history/favorites/settings, and local management HTTP server.

## Artifacts (Signed with Historical TVBox Certificate)

- `TVBox_v0.3.16_arm32.apk` (`armeabi-v7a`, `ELF32 ARM`, `-C target-feature=+neon`, 16 KiB LOAD alignment, 0 DEX)
  - SHA-256: `328a1bfbf6d7404938fac57fe1968562e16d593e3b002d0b4be73d049ff9a13e`
- `TVBox_v0.3.16_arm64.apk` (`arm64-v8a`, `ELF64 AArch64`, NEON, 16 KiB LOAD alignment, 0 DEX)
  - SHA-256: `ec0de0b23e7c997d1d4877cd687810b2274ad7438ad36d030f7c8164f4017741`

## Multicore & Performance Highlights

- Topology-aware multicore scheduling (`DeviceTopology`, 1..=128 logical threads, compact 256 KiB / 512 KiB worker stacks) with lock-free atomic work-stealing across parallel source searches, eliminating chunk tail-latency blocking.
- Dedicated video decode, audio decode, demux, GPU render, and native service threads with generation-fenced cancellation and zero-copy / slab-pooled Range and subtitle buffers.
- ARMv7 NEON (`+neon`) and AArch64 NEON SIMD auto-vectorization enabled for release builds, plus 3-byte skip-scan optimization in HEVC Annex-B start-code filtering.

## Verification

- `cargo fmt --all --manifest-path rust/Cargo.toml -- --check`: passed
- `cargo test --offline --locked --workspace --manifest-path rust/Cargo.toml`: **238 passed, 0 failed, 0 warnings**
- `scripts/verify-local.ps1`: verified both single-ABI APKs (`com.github.tvbox.osc`, `versionCode=30016`, `versionName=0.3.16`, `minSdk=29`, historical certificate, 0 DEX, `0x4000` LOAD alignment, exported `ANativeActivity_onCreate` and `__wrap_avio_find_protocol_name`)

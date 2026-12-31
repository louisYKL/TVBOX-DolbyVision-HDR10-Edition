# TVBox 0.3.21

## Rust 重构版本

0.3.21 consolidates the Rust application path for the legacy TVBox feature set. NativeActivity, page state, playback, live TV, script compatibility, legacy storage migration, local management, subtitles, history, favorites, backup and settings remain in the Rust workspace.

- Thunder URLs use bounded HTTP resolution.
- magnet supports BEP9 metadata, HTTP and UDP trackers, and IPv4/IPv6 compact peers.
- torrent supports HTTP/UDP trackers, peer wire pieces, SHA-1 verification, single file tasks and selected files from multi file tasks.
- eD2k supports direct peers, classic server `GETSOURCES`, peer `OP_REQUESTSOURCES2` source exchange, packed zlib frames, part MD4 and final ED2K hash verification with bounded cancellation and retries.
- ASS subtitle effects, GPU UI transitions, legacy Hawk2 AES-GCM migration and the live byte rate window were hardened.

## Verification

- `check-rust.ps1 -Targets host,armeabi-v7a,arm64-v8a -Tests -Format` passed using the locked offline dependencies.
- Host workspace tests passed with 237 `tvbox-app` tests and all other workspace suites passing.
- ARM32 and ARM64 Rust release checks passed.
- No emulator or physical device was started. Device playback, visual comparison, HDR output and runtime performance measurements remain maintainer checks after download.
- Build inputs, caches and intermediates are restricted to `E:\tools` and `E:\tools\toolscache`.

Kad DHT source discovery, encrypted eD2k handshakes, AICH, UDP reask and complex multi source recovery are explicit protocol boundaries. The application returns bounded errors when those optional network capabilities are required.

# TV BOX Dolby Vision / HDR10 Support Edition

A TVBox branch for Android TV, phones, and tablets.

[简体中文](README.md) · [Migration status](rust/MIGRATION.md) · [Legacy parity checklist](PARITY.md) · [Changelog](CHANGELOG.md)

## Status: full-feature Rust restoration in progress

**The goal is to reproduce the original application's UI, design, interactions, and all features in Rust, not to ship a simplified replacement. That goal has not been completed.**

Previous statements that 0.3.16 completed a “100% Rust rewrite” and all performance optimization were unsupported. Zero DEX files, host tests, cross-compilation, and signing checks do not establish UI/functional equivalence, legacy-data migration, or device performance.

- Reference baseline: the original source and resources in Git commit `c78a174`.
- Current restoration includes the seven original Home actions and category rail, detail metadata and separate playback lines/episodes/reversal, a search screen that retains its keyboard, live groups and multiple URLs, shared drawing/touch geometry, and basic Liquid Glass painting.
- Poster loading uses bounded Rust HTTP/cache code and Android framework `BitmapFactory` JPEG/PNG/WebP decoding, including API 29 support. The shipped FFmpeg SDK does not supply these image decoders.
- Exact visual matching, the complete settings/dialog inventory, full live/player behavior, subscription history/legacy formats, SQLite/Hawk migration, backup/restore, local file management, and full subtitle presentation remain incomplete.

See [PARITY.md](PARITY.md). No new build is considered a functionally equivalent release until the checklist and device acceptance are complete.

## Existing release

The ARM32/ARM64 APKs on the [0.3.16 release page](https://github.com/louisYKL/TVBOX-DolbyVision-HDR10-Edition/releases/tag/v0.3.16) are from the earlier Rust migration. **They are not APKs of this restoration work and have not passed legacy parity acceptance.** Their UI and features differ from the original.

A matching package name and signing certificate do not migrate old SQLite/Hawk settings, favorites, or history. Preserve old application data and backups before upgrading. The current Rust JSON store is not equivalent to the original storage.

## Architecture and dependency boundary

Rust implements application entry, screen/input state, services, and native rendering control. This does **not** mean Android, FFmpeg, QuickJS, CPython, or the JAR compatibility runtime has been reimplemented in Rust.

| Crate | Responsibility |
| --- | --- |
| `tvbox-app` | NativeActivity, screens/input, EGL/GLES, fonts, subscription runtime, WebDAV, management |
| `tvbox-player` | FFmpeg demux, AMediaCodec, AAudio, media clock, Range sources, HEVC/PCM paths |
| `tvbox-media` | HDR/Dolby Vision/HLG/HDR10+ classification and video output metadata |
| `tvbox-network` | Shared reqwest/rustls pool, bounded HTTP/Range, local HTTP server |
| `tvbox-compat` | QuickJS, Python UDS, JAR, crypto/DOM hosts, resource budgets |
| `tvbox-config` | Subscription model and atomic JSON settings/history/favorites |
| `tvbox-subtitle` | SRT/WebVTT/ASS/PGS parsing and timelines; full presentation is incomplete |

The APK uses `android.app.NativeActivity` and `android:hasCode="false"`. The renderer requests an **OpenGL ES 2** context; linking a GLES library does not verify ES 3 rendering.

## Playback, HDR, and performance

- Hardware decoding, AAudio, HDR evidence classification, and video producer color-space control exist. Correct physical HDR/DV output still needs device/content/display-chain validation.
- Full transport controls, passthrough, external player compatibility, and subtitle effects have not all been ported. A menu entry or parser is not evidence of a completed feature.
- Rendering, services, demux, and decode use separate owners with bounded queues/caches and topology-aware thread budgets.
- Parallel source search uses an atomic task index, not a full work-stealing queue. NEON build flags do not prove every hot path is vectorized or optimal.
- No completed device frame-time, PSS/peak-memory, startup-time, multicore-scaling, or HDR acceptance report exists. “Fully optimized” is not a supported claim.

## Offline Windows builds

Source edits stay in this repository; tools, dependencies, caches, and artifacts stay under `E:\tools`.

From the repository root in PowerShell 7:

```powershell
.\scripts\check-rust.ps1 -Tests -Format
.\build-local.ps1
.\scripts\verify-local.ps1 -RunId '<build-run-id>'
```

`check-rust.ps1` runs offline workspace tests and ARM32/ARM64 checks with separate E-drive logs. `build-local.ps1` saves APKs/checksums/logs under `E:\tools\tvbox\artifacts\<run>`. The verifier checks packaging, ELF, and signing, not application launch, shaders, UI equivalence, or playback.

See [BUILD_ENV.md](BUILD_ENV.md). The active Claude session's own C-drive runtime/cache is a separate unresolved environment issue; subprocess redirection alone does not establish complete C-drive cleanup.

## Design references and community

`1.jpg` and `2.webp` are design references, not current Rust application screenshots or legacy-parity evidence.

[Contributing](CONTRIBUTING.md) · [Support](SUPPORT.md) · [Security](SECURITY.md)

No media catalog, live playlist, or subscription is bundled. Use content you are authorized to access. `tvOS`, `iOS`, `Apple TV`, `Dolby Vision`, `HDR10`, and `HDR10+` belong to their respective owners.

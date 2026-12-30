# TVBox 0.3.16 — migration build, not a parity release

**Correction (2026-12-30): the previously published 0.3.16 APKs do not reproduce the original application's complete UI and functionality. The “100% complete” and “fully optimized” descriptions were unsupported.**

This local document corrects the earlier release description. The GitHub release's assets and metadata have not been silently replaced or deleted. Current restoration changes are not included in those APKs.

## What the existing artifacts establish

- ARM32/ARM64 APK packaging with `android.app.NativeActivity`, `android:hasCode="false"`, zero DEX, and the historical signing certificate.
- Native Rust application/playback/compatibility foundations, using Android framework, FFmpeg, QuickJS, CPython and other non-Rust dependencies.
- Earlier host regression and packaging/ELF/signature checks. The visible earlier host suite totaled 240 tests, not the previously quoted 238.

They do **not** establish legacy UI/functional equivalence, SQLite/Hawk migration, complete subtitle/player behavior, device HDR output, or optimal frame-time/memory/multicore performance. The renderer requests ES 2, not a verified ES 3 context.

## Existing assets (unchanged)

- `TVBox_v0.3.16_arm32.apk` (`armeabi-v7a`)
  - SHA-256: `328a1bfbf6d7404938fac57fe1968562e16d593e3b002d0b4be73d049ff9a13e`
- `TVBox_v0.3.16_arm64.apk` (`arm64-v8a`)
  - SHA-256: `ec0de0b23e7c997d1d4877cd687810b2274ad7438ad36d030f7c8164f4017741`

These hashes describe the old published migration artifacts, not current source builds. Preserve old application data and backups: matching signatures do not import legacy storage into the new JSON store.

## Work toward a full restoration

The original source/resources in commit `c78a174` are the baseline. See [PARITY.md](PARITY.md) and [rust/MIGRATION.md](rust/MIGRATION.md) for implemented portions, remaining gaps, and release gates. A new complete release requires feature-by-feature and real-device acceptance, not only a successful build.

# TVBox 0.3.23 源码变更记录（未发布）

## Startup stability fix

- Android HDR capability discovery now runs after NativeActivity receives a real window. Launchers that do not expose a Display during `onCreate` no longer risk terminating the app before the first frame.
- The Rust playback session still receives the capability mask after the window callback, and the settings page keeps the capability summary.

## Built-in subscription defaults

- A new installation without a saved runtime subscription starts with the official 饭太硬 configuration mirror `https://qist.wyfc.qzz.io/fty.json` for VOD and `http://193.123.86.190:14888/TV/iptv.php` for live TV. Rust supplies Chinese groups when upstream metadata is empty.
- The built-in live entry uses one maintained China playlist. A custom live address replaces it.
- Live line switching now stays on the native live player path and preserves the selected channel's remaining fallback URLs. EPG loading is auxiliary and lazy, with DIYP JSON aliases, unavailable-title filtering, and overnight programme windows handled.
- Existing user addresses remain authoritative. Clearing an address remains a persistent clear operation.

## 当前源码检查

- `cargo fmt --all` 和 `cargo check --offline --locked --workspace --all-targets` 已通过，`git diff --check` 已通过。
- 本轮没有构建 APK、签名、安装、设备/模拟器运行或 GitHub 发布。不能把静态检查写成运行验收。
- 播放、HDR、画面、触摸、遥控器和真实直播源仍需后续源码排查及维护者实际验证。

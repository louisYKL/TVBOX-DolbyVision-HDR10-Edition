# TVBox 0.3.10

`versionName 0.3.10` · `versionCode 30010`

## 中文

- 点播和 WebDAV 的 Range 缓存引入 C++。Java 继续负责播放生命周期，视频通过系统硬件解码输出。缓存优化的目标是减少低内存设备上的 Java 堆压力。
- 三端最低安装版本为 Android 10（API 29）。Android 17 的实际播放表现仍需在对应设备上验证。对于要求原生库支持 16 KiB 页面且关闭兼容模式的设备，部分既有原生依赖仍需更新。
- 三端沿用既有正式签名。更新时请选择与已安装应用相同的变体。安装包的校验值见 `SHA256SUMS.txt`。

## English

- On-demand and WebDAV playback integrate C++ into the Range cache. Java manages the playback lifecycle, and the system hardware decoder handles video output. The cache work aims to reduce Java heap pressure on devices with limited memory.
- All three variants require Android 10 (API 29) or later. Playback on Android 17 still needs device validation. Several existing native dependencies require updates for devices that enforce 16 KiB page support with compatibility mode disabled.
- All three variants use the existing release certificate. Select the same variant as your installed app to update. See `SHA256SUMS.txt` for package checksums.

| 安装包 / Package | ABI |
| --- | --- |
| `TVBox_v0.3.10_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.10_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.10_hisense32.apk` | `armeabi-v7a` |

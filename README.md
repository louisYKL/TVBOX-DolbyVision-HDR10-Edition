<div align="center">

# TV BOX-杜比视界/HDR10支持版

> 面向 Android TV、手机和平板的 TVBox 分支，重点维护设备硬解、HDR、字幕和有界流式缓存。

<p>
  <a href="https://github.com/louisYKL/TVBOX-DolbyVision-HDR10-Edition/releases/tag/v0.3.16"><img alt="Release" src="https://img.shields.io/badge/release-v0.3.16-white?style=for-the-badge&labelColor=111111&color=F5F5F5"></a>
  <img alt="Platform" src="https://img.shields.io/badge/platform-Android%20TV%20%2F%20Android-white?style=for-the-badge&labelColor=111111&color=F5F5F5">
  <img alt="HDR" src="https://img.shields.io/badge/HDR-HDR10%20%7C%20HDR10%2B%20%7C%20Dolby%20Vision-white?style=for-the-badge&labelColor=111111&color=F5F5F5">
</p>

<p>
  <a href="https://github.com/louisYKL/TVBOX-DolbyVision-HDR10-Edition/releases/tag/v0.3.16">下载 0.3.16</a> ·
  <a href="README.en.md">English</a> ·
  <a href="CHANGELOG.md">更新日志</a>
</p>

</div>

## 下载

32 位和 64 位版本使用共同的播放器代码和缓存策略，正式发布包沿用既有签名；覆盖安装同一变体可保留设置与播放记录。

| 安装包 | ABI | 适用设备 |
| --- | --- | --- |
| [TVBox_v0.3.16_arm32.apk](https://github.com/louisYKL/TVBOX-DolbyVision-HDR10-Edition/releases/download/v0.3.16/TVBox_v0.3.16_arm32.apk) | `armeabi-v7a` | 32 位 Android TV、智慧屏与盒子 |
| [TVBox_v0.3.16_arm64.apk](https://github.com/louisYKL/TVBOX-DolbyVision-HDR10-Edition/releases/download/v0.3.16/TVBox_v0.3.16_arm64.apk) | `arm64-v8a` | 64 位手机、平板与盒子 |

版本号为 `0.3.16`，`versionCode` 为 `30016`。发布页同时提供 `SHA256SUMS.txt` 校验文件，完整历史更新保留在 [CHANGELOG](CHANGELOG.md)。

## 0.3.16 100% Rust 重构架构

- **纯 Rust 原生应用**：移除全部旧 Java 应用代码、ExoPlayer、Doikki、QuickJS-Java、Chaquopy/Pyramid-Java、C++ JNI 桥接与 Gradle 构建。两个正式 APK 均采用 `android:hasCode="false"`（0 个 DEX 文件），由 `android.app.NativeActivity` 直接进入 Rust（`ANativeActivity_onCreate`），并通过 OpenGL ES 3 与 `AFontMatcher` + `ab_glyph` 渲染界面。
- **原生播放与字幕**：静态链接 FFmpeg 8 解复用（`--wrap=avio_find_protocol_name`）+ `reqwest`/`rustls` HTTP/HTTPS 与 24 MiB 有界 Range 缓存、NDK `AMediaCodec`、AAudio、HEVC RPU/EL 过滤、PCM 下混、严格 HDR/DV/HLG/HDR10+ 证据判定、`ASurfaceControl` 输出控制，以及原生 SRT/VTT/ASS/PGS 字幕引擎。
- **订阅与脚本兼容**：内置 `rquickjs` 多核 QuickJS 池（最多 3 个 16 MiB Runtime + 原生加解密/DOM 宿主）、隔离 Python 3.11 UDS 子进程池与独立 Rust 引导器（`libtvbox_python_worker.so`，自动从 APK assets 释放 `python311.zip`），以及 JAR 兼容调度与 WebDAV / 本地管理服务。

完整更新与验证详情见 [发布说明](release-notes-v0.3.16.md)、[架构状态](rust/MIGRATION.md) 与 [CHANGELOG](CHANGELOG.md)。

## 界面预览

<p align="center">
  <img src="1.jpg" alt="TVBOX preview 1" width="48%">
  <img src="2.webp" alt="TVBOX preview 2" width="48%">
</p>

## 播放、HDR 与音频

- 视频使用设备暴露的 Android `MediaCodec` 硬件解码器；不能由软件设置补齐设备不支持的解码能力。
- HDR 判断结合视频轨道、PQ/HLG、HDR 元数据和 Dolby Vision/HDR10+ 标记，避免仅凭标题、位深或广色域猜测。播放控制栏显示时，角标显示当前已识别的视频分辨率与 HDR/SDR 状态。
- 具备相应解码与显示能力的设备保留原生 Dolby Vision；其他设备仅在源视频具备实际兼容基础层时使用 HDR10/HLG/SDR 路径。应用请求相应输出模式，是否实际输出仍受系统、解码器、显示设备和格式配置限制。
- HDR 播放亮度由设备控制。无自定义样式的 HDR 文本字幕使用浅灰字与黑色描边；ASS/SSA、带样式的文本和 PGS/VobSub 位图保留源设计，SDR 保留原字幕样式。
- 音频在 FFmpeg 扩展可用时优先解码，格式不支持时回退到系统解码器。PCM 下混通过 Rust 播放核心执行，并保留 Java 回退和原有 16 位双声道输出算法。
- 触屏单击显示或隐藏播放栏，双击切换播放/暂停；播放栏按钮和电视遥控器也可操作播放。

## WebDAV 与外挂字幕

在设置中保存 WebDAV 地址、账号和密码，随后从首页“本地”入口浏览远程目录并播放。AList HTTP 地址可使用 `http://设备地址:5244/dav/`；HTTPS 域名或 IP 可使用 `https://服务器地址/dav/`（未写端口时默认 `443`）。

同目录同名字幕可自动加载；播放中的外挂字幕选择窗也可浏览其他本地或 WebDAV 文件夹。支持 SRT、ASS/SSA、VTT、TTML、SCC 和 STL，读取上限为 `8 MiB`。选择外挂字幕后切换到该字幕，避免内置字幕与外挂字幕同时渲染；选择记录可用于再次播放。

本地文件只显示 Android 允许应用读取的目录。若系统限制访问，请先在设置的存储权限入口授权；文件浏览不会绕过系统权限。

## 9978 网页输入

应用主进程启动时启动管理服务。使用同一局域网的浏览器打开 `http://设备IP:9978/api`；端口占用时以软件显示的实际地址为准。

1. 在网页中填写订阅源、直播源、WebDAV 地址、账号或密码中的一项。
2. 点击这一项旁边的确认。已打开的对应软件输入框会更新；尚未打开时暂存在内存，打开相应设置框后填入。
3. 在软件自己的设置弹窗中确认保存，才会保存并应用这次修改。网页确认和回车都不会代替软件确认、重启应用或自动播放。

五项互不覆盖。空值可以清空对应字段；尚未保存的网页输入不会跨应用重启保留。

## 进程与内存边界

独立全屏播放页和直播页使用 `:player` 进程。32 位电视的详情页保留内嵌预览，该播放器仍在详情页所属的主进程中，不能把它算作另一个独立堆。

Range 原始数据、解封装后的样本队列、字幕、图片与界面都会占用资源。同一播放器进程中的已缓存数据、元数据和在途块共享按堆大小确定的上限：32 位与低堆设备最高 `192 MiB`；高堆 64 位设备为 `192/288/384 MiB`。后台预取同时保留堆余量，低堆通常为 `96 MiB`、高堆为 `128 MiB`；补齐最小连续缓冲时按更紧的播放余量准入。若实际内存无法容纳所需窗口，播放页显示可重试的内存不足提示，保留页面供用户操作。增大视频文件体积不会按比例申请整个文件的内存。应用内部日志只记录错误，总量限制为 `512 KiB` 并自动轮转。

## 本地构建

Windows 构建只使用 `E:\tools` 下已有工具与离线依赖，Cargo 使用 `E:\tools\cargo`，中间文件位于 `E:\tools\toolscache\tvbox`。历史签名文件保留在 `E:\tools\tvbox\signing\debug.keystore`，在仓库根目录运行：

```powershell
.\build-local.ps1
```

脚本一次构建 32 位和 64 位正式包，将 APK、SHA-256、日志与验证报告保存到 `E:\tools\tvbox\artifacts\<构建批次>`。每次结束时，包括失败后，清理本次缓存和中间文件。正式发布前需核对两个版本的版本号、ABI、历史签名与 SHA-256；仓库基础 GitHub Actions 为调试构建，不代替该签名核验。详细路径见 [构建环境说明](BUILD_ENV.md)。

```text
app/        主应用、界面、HDR、字幕、WebDAV 与管理服务
player/     播放器抽象、原生播放与 Range 缓存
quickjs/    JS 引擎模块
pyramid/    Python 扩展模块
```

## 协作与说明

- [贡献指南](CONTRIBUTING.md) · [支持与反馈](SUPPORT.md) · [安全策略](SECURITY.md) · [更新记录](CHANGELOG.md)
- 本项目不内置影视内容、直播源或订阅源；请使用你有权访问的内容。
- `tvOS`、`iOS`、`Apple TV`、`Dolby Vision`、`HDR10`、`HDR10+` 等名称归各自权利人所有。

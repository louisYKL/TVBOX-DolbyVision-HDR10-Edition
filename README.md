<div align="center">

# TV BOX-杜比视界/HDR10支持版

面向 Android TV、手机和平板的 TVBox 分支。

[English](README.en.md) · [迁移与验收状态](rust/MIGRATION.md) · [旧版一致性清单](PARITY.md) · [更新日志](CHANGELOG.md)

</div>

## 当前状态：Rust 0.3.24 交付

**0.3.24 是 Rust 重构版本。** 页面状态、播放、直播、脚本兼容、旧数据迁移、本地管理、设置存储和常见特殊下载路径均由 Rust 实现。

此前将 0.3.16 描述为“已完成 100% Rust 重构、全部性能优化”的结论不成立。零 DEX、主机测试、交叉编译和 APK 签名校验只能证明对应的工程检查，不能证明旧版 UI/功能一致、旧数据兼容或真机性能。

- 旧版对照基线：Git 提交 `c78a174` 中的原应用源码和资源。
- 当前恢复内容：旧版首页七个入口及分类栏、详情元数据/分线路/选集/正倒序、保留键盘的搜索页、直播分组与多线路、共享绘制/触摸几何、Liquid Glass 基础绘制。
- 当前图片路径：Rust 有界下载和缓存，调用 Android 系统 `BitmapFactory` 解码 JPEG/PNG/WebP，兼容 API 29；不依赖 SDK 中不存在的 FFmpeg 图片解码器。
- 当前脚本兼容：QuickJS 内置旧版常用 `lib` 模块，Python/Pyramid 通过受限 UDS worker 调用 Rust 网络、DOM、缓存、加密和代理宿主。旧设置别名、海报输入预校验和低内存线程预算已纳入主机回归。
- 播放页提供 Assrt 字幕搜索、详情文件列表和安全下载。ASS 的淡入淡出、移动、卡拉 OK、模糊、矩形裁剪、常见 `\\t` 变换、vector drawing、多个轮廓的 even-odd 洞填充和 `\\org` 原点旋转进入有界 GPU 字幕绘制路径。未知覆盖标签仍明确报告兼容状态。
- FTP 与有界 data URL 通过 FFmpeg direct protocol 播放。Thunder URL 会解码后走有界 HTTP 下载，magnet 支持 BEP9 元数据和 HTTP/UDP tracker，单文件与选定文件的 torrent 通过 Rust peer wire 下载并做 SHA-1 校验。ed2k 链接支持 direct source、经典 server source query、peer source exchange、压缩帧、part MD4 和最终 hash 校验。Kad DHT、加密握手、AICH、UDP reask 和复杂多源恢复保留明确兼容边界。
- 0.3.24 的主机 workspace 回归、ARM32/ARM64 条件编译、双 ABI APK、ELF、签名和 0 DEX 检查已通过。设备安装与媒体源验证由维护者在获取 APK 后执行。
- 首次启动在没有已保存订阅时使用饭太硬官方配置镜像 `https://qist.wyfc.qzz.io/fty.json`，直播入口使用 `http://193.123.86.190:14888/TV/iptv.php`，Rust 会生成中文频道分类。保存过的地址优先，用户清空后不会自动覆盖。

详见 [PARITY.md](PARITY.md)。本版本的静态源码和双 ABI 检查已完成，设备安装与媒体源验收由维护者在下载后执行。

## 已有发布包

[0.3.16 发布页](https://github.com/louisYKL/TVBOX-DolbyVision-HDR10-Edition/releases/tag/v0.3.16) 中的 ARM32/ARM64 包属于此前的 Rust 迁移版本，**不是本轮恢复后的 APK，也没有通过旧版一致性验收**。它们的界面和功能与旧版存在差异。

相同包名和历史签名不等于已迁移旧 SQLite/Hawk 设置、收藏和播放记录；升级前请保留旧应用数据与备份。当前 Rust JSON 状态与旧版存储并不等价。

## 工程结构与依赖边界

应用入口、页面状态、输入、服务调度和原生渲染控制由 Rust 实现。**这不表示 Android 框架、FFmpeg、QuickJS、CPython 和 JAR 兼容运行时的第三方实现也变成了 Rust。**

| Crate | 职责 |
| --- | --- |
| `tvbox-app` | NativeActivity、页面与输入、EGL/GLES 渲染、字体、订阅业务、WebDAV、管理服务 |
| `tvbox-player` | FFmpeg 解复用、AMediaCodec、AAudio、播放时钟、Range 数据源、HEVC/PCM 热路径 |
| `tvbox-media` | HDR/Dolby Vision/HLG/HDR10+ 判定、视频输出色彩空间与元数据控制 |
| `tvbox-network` | reqwest/rustls 连接池、有界 HTTP/Range、本地 HTTP 服务 |
| `tvbox-compat` | QuickJS、Python UDS、JAR 兼容、加解密/DOM 宿主、资源预算 |
| `tvbox-config` | 订阅模型、原子 JSON 设置/历史/收藏 |
| `tvbox-subtitle` | SRT/WebVTT/ASS/PGS 解析、样式和时间线 |

APK 入口为 `android.app.NativeActivity`，当前打包配置 `android:hasCode="false"`。渲染器请求的是 **OpenGL ES 2** 上下文；不能仅因链接 GLES 库就称为已验证 ES 3 渲染。

## 播放、HDR 与性能

- 已有硬件解码、AAudio、HDR 证据判定和视频生产者色彩空间路径；是否实际得到正确 HDR/DV 输出必须在对应设备、视频和显示链路上验证。
- 播放器控制、外部播放器 Intent、字幕轨和受控音频回退已经接入 Rust。音频直通会在设备不支持时自动回退 PCM。
- 独立渲染/服务/解复用/解码线程、有界队列/缓存以及拓扑相关线程预算已实现。
- 聚合搜索使用原子任务索引分配工作，**不是完整工作窃取队列**。启用 NEON 编译选项不证明所有热路径已向量化或达到最优性能。
- 尚无完成的真机帧耗时、PSS/峰值内存、起播时间、多核扩展性和 HDR 验收报告；不宣称“所有性能开销已完全优化”。

## 本地构建与检查

项目代码只在本仓库修改。SDK、依赖、缓存及构建产物限定在 `E:\tools`。

在仓库根目录使用 PowerShell 7：

```powershell
.\scripts\check-rust.ps1 -Tests -Format
.\build-local.ps1
.\scripts\verify-local.ps1 -RunId '<构建批次 ID>'
```

- `check-rust.ps1` 离线执行主机回归与 ARM32/ARM64 Rust 检查，分别记录 E 盘日志。
- `build-local.ps1` 构建双 ABI APK，并在 `E:\tools\tvbox\artifacts\<批次>` 保存 APK、校验和及日志。
- `verify-local.ps1` 校验 APK/ELF/签名等打包属性，**不验证应用启动、着色器、界面一致性或播放效果**。
- 具体工具路径和限制见 [BUILD_ENV.md](BUILD_ENV.md)。Claude 当前会话自身的 C 盘缓存与运行位置是单独的环境问题，不能因为构建脚本重定向就声称全部已迁出 C 盘。

## 设计参考

仓库中的 `1.jpg`、`2.webp` 是设计参考图，**不是当前 Rust 应用运行截图，也不是旧版一致性验收证据**。

## 协作与说明

- [贡献指南](CONTRIBUTING.md) · [支持与反馈](SUPPORT.md) · [安全策略](SECURITY.md)
- 本项目不内置影视内容。首次启动提供上述公开订阅地址作为默认配置，实际内容由远端地址返回并可在设置中替换或清除，请使用你有权访问的内容。
- `tvOS`、`iOS`、`Apple TV`、`Dolby Vision`、`HDR10`、`HDR10+` 等名称归各自权利人所有。

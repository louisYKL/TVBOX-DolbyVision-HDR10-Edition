# TVBox 0.3.16 纯 Rust 架构迁移状态

本项目已完成 **100% Rust 重构**，移除了全部旧 Java 应用代码、ExoPlayer、Doikki、QuickJS-Java、Chaquopy/Pyramid-Java、C++ JNI 桥接与 Gradle 构建体系。

## 架构总览（7 个 Rust Workspace Crates）

- **`tvbox-app`**：Android `NativeActivity` 入口（`ANativeActivity_onCreate`）、独立渲染线程与 OpenGL ES 3 GPU UI、系统字体光栅化（`AFontMatcher` + `ab_glyph`）、业务逻辑运行时（订阅/点播/直播/搜索/历史/收藏/设置/WebDAV/本地管理服务/代理桥/DOM 解析宿主）与内置 Python SDK 自动释放。
- **`tvbox-player`**：原生播放管线（单所有权 FFmpeg 8 静态解复用 + `--wrap=avio_find_protocol_name`、NDK `AMediaCodec` 编解码、AAudio 音频输出、Range 分片缓存与 HTTP 数据源、HEVC RPU/EL 过滤、PCM 下混、字节标记扫描、播放时钟与代际栅栏）。
- **`tvbox-media`**：严格 HDR / Dolby Vision / HLG / HDR10+ 证据矩阵判定与 `ASurfaceControl` 色彩空间 / 静态元数据输出控制。
- **`tvbox-network`**：`reqwest` + `rustls` 共享连接池、有界请求/响应体与 24 MiB Range 池、本地管理 HTTP 服务、严格重定向与取消策略。
- **`tvbox-compat`**：`rquickjs` 原生 QuickJS 引擎池（最多 3 个 16 MiB Runtime + 单核前台模式）、隔离 Python UDS 子进程池与独立 Rust 引导器（`libtvbox_python_worker.so`，最多 2 worker）、JAR 兼容调度与缓存、AES/RSA/Hash/Base64 原生加解密宿主、跨池 CPU/内存有界治理与 1..128 核拓扑适配。
- **`tvbox-config`**：单文档订阅解析、结构化 `ext` 与坏源诊断、原子 JSON 持久化与用户状态（历史/收藏/设置）。
- **`tvbox-subtitle`**：原生 SRT / VTT / ASS（样式与覆盖标签）/ PGS（完整段流与 RLE 位图解码）字幕解析与时间线索引。

## 打包与本地验收记录

- **APK 形态**：`android:hasCode="false"`，启动入口为 `android.app.NativeActivity`（`android.app.lib_name = tvbox_app`），包内 **0 个 `classes*.dex` 文件**。
- **双 ABI 输出**：
  - `TVBox_v0.3.16_arm32.apk`（`armeabi-v7a`，`ELF32 ARM`，4 个 `0x4000` 16 KiB 对齐 LOAD 段）
  - `TVBox_v0.3.16_arm64.apk`（`arm64-v8a`，`ELF64 AArch64`，4 个 `0x4000` 16 KiB 对齐 LOAD 段）
- **测试覆盖**：`cargo fmt --all -- --check` 通过；`cargo test --offline --locked --workspace` 全部 238 项单元测试与集成测试 0 警告、0 失败通过；`verify-local.ps1` 校验包名、版本 30016/0.3.16、minSdk 29、资源表、历史签名证书、0 DEX、ELF 架构/16 KiB 对齐与导出符号全部通过。
- **说明**：上述验证为主机回归测试、双 ABI 交叉编译与 APK/ELF/签名校验结果，不包含真机 HDMI HDR/DV 硬件输出实测。

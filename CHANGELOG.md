# Changelog

## 0.3.24

- 订阅成功后直接进入与原版一致的首页来源栏，保留顶部分类、七个快捷入口、推荐海报、历史推荐和来源切换。
- 补齐首页分类筛选、搜索入口和搜索源全选/逐源切换语义，修复旧空搜索源配置和空点播 ID 的搜索回退。
- 首页历史推荐支持原版长按进入删除模式，删除后自动刷新首页，返回键先退出删除模式。
- 构建检查固定串行 UI 回归测试，避免共享动画时钟造成发布门禁竞态。双 ABI APK 通过 0 DEX、ELF 16 KiB 对齐、签名和清单校验。

## 0.3.23

- Delayed Android HDR capability probing until a real window exists to avoid startup crashes on launchers with no Display during NativeActivity creation.

## 0.3.22

- Restored named backup snapshot restore/delete actions with bounded path validation.
- Added Android HDR capability discovery to Rust playback sessions and restored wallpaper refresh/reset controls.
- Rebuilt ARM32 and ARM64 APKs from the pure Rust NativeActivity path.

## 0.3.21

- 完成 Rust 特殊下载路径收尾，支持 Thunder、magnet、torrent 和 eD2k 的 direct source、经典 server source query、peer source exchange、压缩帧、分块传输与 hash 校验。
- 修复 IPv4/IPv6 tracker compact peers、FTP 多行响应 EOF、直播 HUD 字节速率滚动窗口和 eD2k 来源解析边界。
- 主机 workspace 237 项 tvbox-app 测试与全部 workspace 回归通过，ARM32/ARM64 Rust release 检查通过。按要求未启动模拟器或真机。

## 0.3.20

- Rust 应用路径继续完善默认解析器选择、解析服务兼容、FTP/data 播放和 ASS GPU 字幕效果状态。
- 旧 Hawk2 偏好迁移现在通过 Android Keystore 按原版 AES-GCM envelope、AAD 和序列化格式解密后导入 Rust 设置。
- 主机 workspace 回归与 ARM32/ARM64 Rust 条件编译检查通过。未启动模拟器或真机。
- magnet、thunder、torrent 和 ed2k 已使用 Rust 下载路径。ed2k 支持 direct source、经典 server `GETSOURCES`、`OP_REQUESTSOURCES2` source exchange、压缩帧解码、分块传输与 MD4/hash 校验。Kad DHT、加密握手、AICH、UDP reask 和复杂多源恢复仍保留显式兼容边界。
## 0.3.19

- 恢复旧版 JS 兼容资源 `cat.js`、`cheerio`、`crypto-js`、`gbk`、`net`、`similarity`、`utils` 和模板模块，QuickJS 通过 Rust 宿主按来源预算加载这些模块。
- 补齐 Hawk/SharedPreferences 旧设置别名，恢复快速搜索默认值、M3U8 净化、字幕、直播和搜索源配置导入。
- 海报解码在 JNI 分配前拒绝截断 PNG/WebP，详情和海报卡片缺图时使用有界视频占位图。
- Python 兼容层支持受限 Basic Auth 和显式代理端口，ASS `\\move` 保留经过校验的起始坐标。
- 播放页接入 Assrt 字幕搜索、详情文件列表和安全下载，ASS `fad`/`fade`/`move`/karaoke/矩形 clip 的有界时间和几何参数进入 GPU 字幕绘制路径。
- 64 位网络线程上限为 16，ARM32 网络线程上限为 8，渲染线程栈按 ABI 采用有界大小。
- 双 ABI APK 使用版本号 `0.3.19` / `versionCode 30019`。设备安装、真实媒体、画面对照、HDR 和性能记录按要求留给维护者下载 APK 后验证。

## 0.3.18

- 发布最终 Rust 重构交付版本，补齐 Python/Pyramid 有界 XPath/JSONPath、常用 requests 兼容、`isVideoFormat` 以及 RTMPS、RTSPS、SRT、UDP、TCP、RTP 直播路由。
- 双 ABI APK 使用版本号 `0.3.18` / `versionCode 30018`，发布前通过 workspace 回归、ARM32/ARM64 检查和 APK/ELF/签名验收。
- 设备安装、真实媒体、画面对照、HDR 和性能记录按要求留给维护者下载 APK 后验证。


## 0.3.17

- 完成 Rust 应用路径的功能收尾并加入直播页设置、HLS/DASH/RTSP 解复用路由、旧 Room 辅助表恢复、搜索/筛选交互和本地管理安全加固。
- 主机 workspace 测试与 ARM32/ARM64 条件编译检查通过，详见 [发布说明](release-notes-v0.3.17.md)。

## 未发布：旧版全功能 Rust 复现

- 纠正此前“完成 100% 重构/全部优化”的结论：0.3.16 未通过旧版 UI、功能或旧数据一致性验收。
- 以 `c78a174` 的旧应用为对照，恢复首页七个入口、详情分线路/选集、搜索键盘与直播分组多线路；其他功能仍在迁移。
- 增加页面角色和共享绘制/输入几何、有界海报缓存与 Android API 29 BitmapFactory 图片路径、焦点动画和真实播放 HUD 状态。
- 修复详情页超过分页限制的收藏查询与收藏按钮无法取消的问题。
- 恢复 `Spider` 基类的原版默认 ABI 语义。未覆盖的方法返回空字符串、`false` 或 `null`，不再错误抛出 `UnsupportedOperationException`。XMLTV 现在按当前时间窗口选择节目，旧 Hawk/Hawk2 偏好也会进入迁移导出。
- 本轮完整 workspace 259 项测试通过，0 失败；ARM32/ARM64 Rust 检查通过。不等于新 APK、着色器、真机视觉/播放验收通过。
- 详细剩余工作见 [一致性清单](PARITY.md) 和 [迁移状态](rust/MIGRATION.md)。

## 0.3.16（此前迁移版本，未通过旧版等价验收）

> 更正 / Correction：下述原发布记录中的“完整重构”、ES 3、238 项测试和全性能优化声明不准确，不应作为验收结论。此前可见完整主机测试共 240 项；当前以每次日志为准。此前 APK 也不包含本轮恢复内容。Unsupported completion, ES 3, and test-count claims are superseded by the migration status above.

### 中文

- 引入 Rust 应用入口与双 ABI 构建，移除旧 Java 应用/Gradle 工程，但未完整移植原功能；`android:hasCode="false"`、0 DEX 仅说明打包形态，不说明功能等价。
- 原生播放管线（`tvbox-player`、`tvbox-media`、`tvbox-subtitle`）：集成单所有权静态 FFmpeg 8 解复用（`--wrap=avio_find_protocol_name`）、`reqwest`/`rustls` HTTP/HTTPS 与 24 MiB 有界 Range 缓存、NDK `AMediaCodec`、AAudio、HEVC RPU/EL 过滤、PCM 下混、严格 HDR/DV/HLG/HDR10+ 证据判定、`ASurfaceControl` 色彩空间与静态元数据控制，以及原生 SRT/VTT/ASS/PGS 字幕引擎。
- 原生应用与脚本兼容层（`tvbox-app`、`tvbox-compat`、`tvbox-config`、`tvbox-network`）：实现 EGL/GLES (current ES 2) GPU UI 与 `AFontMatcher` + `ab_glyph` 系统字体光栅化、嵌入式 `rquickjs` 多核 QuickJS 池与原生加解密/DOM 宿主、隔离 Python 3.11 UDS 子进程池（内置纯 Rust `libtvbox_python_worker.so` 与 APK `assets/python-sdk/python311.zip` 自动释放）、JAR 兼容调度、单文档订阅模型、原子 JSON 状态存储、WebDAV 与本地管理服务。
- 此前发布 `TVBox_v0.3.16_arm32.apk` 与 `TVBox_v0.3.16_arm64.apk`，沿用历史签名。可见主机测试共 240 项，APK/ELF/签名检查通过；未验证原版功能与视觉等价，也不是本轮恢复后的包。

### English

- Added Rust NativeActivity and dual-ABI builds, removing the legacy Java/Gradle application before all functionality was ported. `android:hasCode="false"` and zero DEX describe packaging, not functional equivalence.
- Native playback and subtitle stack (`tvbox-player`, `tvbox-media`, `tvbox-subtitle`): statically linked single-owner FFmpeg 8 demuxer (`--wrap=avio_find_protocol_name`) integrated with `reqwest`/`rustls` HTTP/HTTPS and bounded 24 MiB Range caching, Android NDK `AMediaCodec`, `AAudio`, HEVC RPU/EL filtering, PCM downmixing, strict HDR/DV/HLG/HDR10+ evidence matrix, `ASurfaceControl` output control, and native SRT/VTT/ASS/PGS subtitle engines.
- Native app and crawler compatibility (`tvbox-app`, `tvbox-compat`, `tvbox-config`, `tvbox-network`): EGL/GLES (current ES 2) GPU UI with `AFontMatcher` + `ab_glyph` system font rasterization, embedded `rquickjs` QuickJS worker pool with native crypto/DOM hosts, isolated Python 3.11 UDS subprocess pool with pure-Rust runner (`libtvbox_python_worker.so`) and automatic `python311.zip` provisioning from APK assets, JAR compatibility scheduler, single-document subscription model, atomic JSON user state store, WebDAV, and local management HTTP server.
- Previously published ARM32/ARM64 packages with the historical certificate. The visible host suite totaled 240 tests; packaging/ELF/signing checks passed, but legacy functional/visual parity was not accepted. These APKs do not contain the current restoration.

## 0.3.15

### 中文

- Native Range 24 MiB 窗口引入播放期复用池（最多复用 2 块 slab），减少连续滚窗淘汰时的 `mmap`/`munmap` TLB 刷新与 6,144 次零填充缺页中断；播放停止或释放最后一个窗口时立即全部 `munmap` 归还系统，不增加空闲内存占用。
- `HttpRangeMediaDataSource` 响应体读取循环按 64 KiB 批量上报网络传输进度，显著减少高码率视频缓冲期间的 `ThreadLocal`、`ConcurrentHashMap`、时钟与监听器调用开销。
- 新增 `PCM_FLOAT` 与 `PCM_32` 5.1/7.1 声道的 ARM NEON（ARMv7/ARM64）SIMD 下混，与原有标量浮点/整数舍入及 NaN 处理保持逐位一致，降低 FFmpeg 解码 AC3/EAC3/DTS/TrueHD/AAC 音频时的 CPU 占用。
- 优化 Native PGS 位图字幕 RLE 解码器：每帧预计算 256 项预乘 RGBA 调色板消除逐游程除法，并使用 NEON 16 字节向量存储加速大块像素填充。
- 新增 C++ Aho-Corasick 容器字节标记扫描器（`NativeStreamMarkers`），在起播探测阶段零 Java 堆状态表开销扫描 Dolby Vision / HDR10 / HDR10+ / HEVC / Matroska 标记并保留 Java 回退。
- 扩展 Native 字幕 Arena 支持 `.srt` 与 `.vtt` 外挂字幕（支持 UTF-8 BOM、CRLF、多行文本、WebVTT 短时间戳与 cue 参数），按当前播放时间按需生成字幕并保留无样式纯文本的 HDR 字幕策略及 Java 回退。
- 正式发布 Java32 与 Java64 两个版本，版本号为 `0.3.15` / `versionCode 30015`，沿用既有正式签名。全部 4 组 C++ 主机测试与 66 组 Java 单元测试及双架构构建均已通过。

### English

- Add an active-playback native 24 MiB Range slab pool (up to 2 recycled slabs) to eliminate repeated `mmap`/`munmap` TLB shootdowns and 6,144 zero-fill page faults per rolling window; all pooled slabs are unmapped immediately when active Range count returns to zero.
- Batch network transfer accounting in `HttpRangeMediaDataSource.readRangeBody` per 64 KiB (or short read/exit), reducing per-8 KiB `ThreadLocal`, `ConcurrentHashMap`, clock, and listener overhead during high-bitrate buffering.
- Vectorize 5.1/7.1 `PCM_FLOAT` and `PCM_32` downmixing with ARM NEON (ARMv7 & ARM64), preserving bit-exact rounding, NaN handling, and channel weights for FFmpeg-decoded AC3/EAC3/DTS/TrueHD/AAC audio.
- Optimize native PGS RLE decoding with a per-frame precomputed 256-entry premultiplied RGBA palette and NEON 16-byte run fills.
- Move container prefix byte-marker scanning (Dolby Vision / HDR10 / HDR10+ / HEVC / Matroska) to a flat C++ Aho-Corasick automaton (`NativeStreamMarkers`) with lazy Java fallback, avoiding permanent Java heap tables and accelerating startup stream probing.
- Extend the bounded native subtitle arena to parse `.srt` and `.vtt` external subtitles on demand while preserving unstyled HDR subtitle policy and Java fallback.
- Publish Java32 and Java64 under `0.3.15` / `versionCode 30015` with the existing release certificate. All 4 C++ host test suites, 66 Java unit test suites, and both release builds passed.
## 0.3.14

### 中文

- ExoPlayer 样本数据进入有界 Native 块池，复用 64 KiB 块并在裁剪与退出时归还内存。Range 使用直接缓冲区，保留设备预算、低堆 96 MiB 余量和续传校验。
- ARM32 显式启用 NEON，向量化 PCM16 5.1/7.1 下混与 HEVC 起始码扫描，保持原有音频矩阵和兼容层过滤校验。
- ASS/SSA 使用单个 Native Arena 保存时间轴与样式，按当前播放位置生成字幕。PGS 复用 Native RLE 缓冲并直接解码到最终 Bitmap。
- Native 路径保留 Java 回退。正式发布 Java32 与 Java64 两个版本，版本号为 `0.3.14` / `versionCode 30014`，沿用既有正式签名。
- 两个版本的构建及主机 Native 回归通过。A53 真机帧率、GC、峰值内存和 Android 10–17 逐版本兼容性待验证。详细范围与文件清单见 [发布说明](0.3.14/RELEASE_NOTES.md)。

### English

- Store ExoPlayer sample payloads in a bounded native pool, reusing 64 KiB blocks and returning memory during trimming and teardown. Use direct Range buffers while retaining device budgets, the 96 MiB low-heap reserve, and continuation validation.
- Explicitly enable ARM32 NEON for PCM16 5.1/7.1 downmixing and HEVC start-code scanning, preserving the audio matrix and compatible-base validation.
- Keep ASS/SSA timelines and styles in a native arena and materialize current cues on demand. Reuse native PGS RLE storage and decode into the final Bitmap.
- Retain Java fallbacks. Publish Java32 and Java64 as the two variants under `0.3.14` / `versionCode 30014`, using the existing release certificate.
- Both release builds and host native regressions passed. A53 frame rate, GC, peak memory, and individual Android 10–17 versions need device validation. Detailed coverage and file paths are in the [release notes](0.3.14/RELEASE_NOTES.md).

## 0.3.13

### 中文

- 收紧 Dolby Vision 判断到实际视频轨与有效 profile，修复弱 DV 提示影响普通 HEVC、音频和字幕轨道能力判断的问题。
- HEVC 兼容层 RPU/EL 过滤增加 C++ 直接缓冲区原地处理，保留 Java 回退，校验 Annex-B 与长度前缀后再修改数据。
- Range 响应体中断时保留已读数据，从断点续传并核对范围、长度和实体标识，取消任务时释放未提交缓冲。
- HLS 连续分片复用小型 HTTP/1.1 连接池，缓存前确认完整响应，限制读取内存。
- 未知文件长度且缓存已满时停止重复提交后台填充任务，暂停时停止字幕时钟与首帧轮询。
- TV32 减少正式下载前的重复解封装探测，增加视频轨选择错误与解码器、首帧状态诊断。
- 三端统一为 `0.3.13` / `versionCode 30013`，沿用既有正式签名。本地测试与构建通过，最终真机黑屏及长暂停回归待验证。

### English

- Constrain Dolby Vision detection to actual video tracks and valid profiles, fixing weak DV hints affecting ordinary HEVC, audio, and subtitle capability checks.
- Add C++ in-place RPU/EL filtering for compatible HEVC bases with Java fallback. Validate Annex-B and length-prefixed framing before modifying samples.
- Retain partial Range data across validated continuation, checking response offsets, lengths, and entity validators. Release uncommitted storage on cancellation.
- Reuse a small HTTP/1.1 pool for adjacent HLS segments, validate complete cached responses, and bound read memory.
- Park background refill when an unknown-length source fills the cache. Stop subtitle-clock and first-frame polling during pause.
- Remove duplicate TV32 preflight extraction and expand error diagnostics for video selection, decoder initialization, and first-frame state.
- Unify all three variants under `0.3.13` / `versionCode 30013` with the existing release certificate. Local tests and builds passed. Final device validation of black-screen and prolonged-pause behavior remains pending.

## 0.3.12

### 中文

- HLS、DASH 和 SmoothStreaming 使用独立 HTTP 数据源，避免音视频分片与密钥互相替换单文件 Range 会话。
- HLS 取消预取同步取消网络 Call，预取队列有界，刷新播放列表保留有效任务。密钥、初始化映射和 BYTERANGE 资源避开整段预取。
- Range 打开和短响应恢复采用有界重试，响应头超时后交回播放器恢复。健康且持续传输的响应保留读取超时机制。
- 停止、退出和切换视频先取消旧 Range 加载，再释放播放器和渲染资源，同时取消待执行的旧播放重试。
- 多声道 PCM 下混新增 C++ 批量处理，保留 Java 回退和原有输出算法。允许多声道音轨输入，并补充音轨选择与缓存错误诊断。
- 三端统一为 `0.3.12` / `versionCode 30012`，沿用既有正式签名。

### English

- Use independent HTTP sources for HLS, DASH, and SmoothStreaming so audio/video segments and keys cannot replace a shared single-file Range session.
- Cancel the actual network Call with HLS prefetch, bound the queue, and preserve valid tasks across playlist refreshes. Exclude keys, initialization maps, and BYTERANGE resources from whole-segment prefetch.
- Bound Range header and short-body recovery so persistent failures reach player recovery. Healthy continuous transfers retain their read inactivity timeout.
- Cancel old Range loading before player and surface teardown on stop, exit, and source switches, and remove pending retries from the old session.
- Add batch C++ PCM downmixing with Java fallback and the existing output algorithm. Accept multichannel audio input and add audio-selection and cache-error diagnostics.
- Unify all three variants under `0.3.12` / `versionCode 30012` with the existing release certificate.

## 0.3.11

### 中文

- `.mp3`、`.iso` 等伪装后缀交给容器字节嗅探，避免真实视频被提前按 MP3 音频路由。
- FFmpeg 音频扩展可用时优先解码压缩音频，系统 MediaCodec 作为不支持格式的回退。
- PCM 8/16/24/32 位和浮点多声道统一下混到 16 位立体声，避免低端电视因声道布局不匹配而无声。
- 三端统一为 `0.3.11` / `versionCode 30011`，沿用既有正式签名。

### English

- Route misleading `.mp3` and `.iso` suffixes through container byte sniffing so real video is not locked to the MP3 path.
- Prefer the bundled FFmpeg audio extension for compressed audio when available, with MediaCodec as the fallback for unsupported formats.
- Downmix PCM 8/16/24/32-bit and float multichannel audio to 16-bit stereo to avoid silent output on low-end stereo devices.
- Unify all three variants under `0.3.11` / `versionCode 30011` with the existing release certificate.

## 0.3.10

### 中文

- 点播和 WebDAV 的 Range 缓存引入 C++，与 Java 播放链协作。
- 三端使用 Android 10（API 29）作为最低安装版本。设备和系统验证范围见 [发布说明](0.3.10/RELEASE_NOTES.md)。

### English

- Integrate C++ into the Range cache for on-demand and WebDAV playback alongside the Java playback pipeline.
- Set Android 10 (API 29) as the minimum installation version for all three variants. See the [release notes](0.3.10/RELEASE_NOTES.md) for device and OS validation coverage.


## 0.3.9

### 中文

- 修复播放一段时间后真实重缓冲会关闭后台续填、但没有重新安排下一段 Range 的问题；在播放器没有继续发起前台读取时，也会自动恢复单一续填通道。
- 保留已提交的连续缓存和当前播放锚点，避免重缓冲时重复下载、错误释放或速度/进度永久归零；Seek 和切换视频仍会独立取消旧任务。
- 三端统一为 `0.3.9` / `versionCode 30009`，沿用既有正式签名。

### English

- Fix a post-startup rebuffer path that disabled the background refill lane without scheduling the next Range window. The single refill lane is now restored automatically even when the player does not issue another foreground read.
- Preserve committed contiguous data and the current playback anchor during rebuffering, avoiding duplicate downloads, incorrect eviction, and permanently zero speed/progress. Seek and source switches still cancel stale work independently.
- Unify all three variants under `0.3.9` / `versionCode 30009` with the existing release certificate.

## 0.3.8

### 中文

- 修复系统播放器首读与后台 Range 预取竞争导致的缓冲抖动：首个播放窗口改为前台连续填充，达到启播门槛后才开启单一、有界的后台续填通道。
- Seek、重新缓冲和切换视频时暂停旧续填任务，避免旧窗口与新播放位置争抢连接、重复下载或错误释放尚未播放的数据。
- 缓冲进度同时等待已提交的连续字节窗口和 Exo 播放器进入 READY，避免显示 `100%` 后速度归零但画面仍未开始；播放器释放时取消所有渲染轮询回调。
- 三端统一为 `0.3.8` / `versionCode 30008`，沿用既有正式签名。

### English

- Fix Range contention between the system player's first read and background prefetch. The initial playback runway is filled sequentially in the foreground; one bounded refill lane starts only after the startup gate is committed.
- Pause old refill work during seek, rebuffer, and source switches so stale windows cannot compete for the connection, download duplicate data, or evict the new playback runway.
- Buffer progress now waits for both a committed contiguous byte runway and ExoPlayer `READY`, preventing a zero-speed `100%` overlay before the first frame. Rendering poll callbacks are cancelled on player release.
- Unify all three variants under `0.3.8` / `versionCode 30008` with the existing release certificate.

## 0.3.7

### 中文

- 修复 Seek 后播放器状态标记滞留时 `100%` 加载提示持续覆盖画面的问题；保留最短展示时间，并在 30 秒上限强制清理。
- Activity 全屏播放器和详情页内嵌播放器共用 Seek 提示结束策略；完成回调会持续检查，避免短暂 loading 信号让清理任务永久退出。
- 保留现有系统硬件解码及 SurfaceView/HDR 路由。libdovi/libplacebo 帧映射未纳入本版：现有解码输出没有可交给映射器的帧接口，GPU/HDR 输出需单独原型和实机验证。
- 三端统一为 `0.3.7` / `versionCode 30007`，沿用既有正式签名。

### English

- Fix the Seek overlay that could remain at `100%` over video when vendor player state flags stayed latched. Keep a minimum visible duration and force cleanup at 30 seconds.
- Share the overlay finish policy between fullscreen Activity playback and embedded detail playback. The finish callback keeps checking state so a transient loading signal cannot permanently abandon cleanup.
- Preserve the existing system hardware decoder and SurfaceView/HDR route. libdovi/libplacebo frame mapping is not included: the current decoder output has no frame interface for a mapper, and GPU/HDR output requires a separate prototype and device validation.
- Unify all three variants under `0.3.7` / `versionCode 30007` with the existing release certificate.

## 0.3.6

### 中文

- 修复点播与 WebDAV 缓冲进度在连续缓存已满足启播条件后仍停留在 `99%`/`100%` 不播放的问题；进度完成后清理加载提示并放行播放。
- 修复恢复播放和向前/向后 Seek 的进度基准，短文件与尾部播放按当前位置之后的剩余字节计算，避免固定缓存目标造成错误百分比。
- 修复 Seek overlay 的旧 UI 回调竞态；新的播放代次会使旧的 `100%`、速度和加载提示失效，避免加载框覆盖已恢复画面。
- 三端统一为 `0.3.6` / `versionCode 30006`，沿用正式签名并支持同变体覆盖安装。

### English

- Fix VOD and WebDAV buffering that remained at `99%` or `100%` instead of starting after the committed contiguous runway satisfied the startup gate. The loading overlay is cleared when the episode completes.
- Correct the progress denominator for resume and forward/backward seeks. Short files and tail playback use the bytes remaining after the playback anchor instead of a fixed cache target.
- Fix stale Seek overlay callbacks. A new playback generation invalidates queued `100%`, speed, and loading updates so an old overlay cannot cover the resumed frame.
- Unify all three variants under `0.3.6` / `versionCode 30006` with the existing release certificate for in-place updates.

## 0.3.5

### 中文

- 完善电视端 Dolby Vision 兼容层路由：设备没有端到端 DV 解码能力时，只使用视频自身已验证的 HDR10、HLG 或 SDR 基础层；面板支持 DV 不再被当成芯片支持 DV。
- 识别普通 `video/hevc` 轨道中的 Dolby Vision codec、配置记录和有界探测证据，覆盖常见 HEVC DV profile/别名，不要求轨道必须声明 `video/dolby-vision`。
- RPU/EL 清理同时支持 Annex-B 和长度前缀 NAL 样本。清理前验证完整访问单元，解析失败保留原始字节，避免普通 HEVC 被破坏。
- 缺少 profile/level、视频轨道或兼容层证据的弱探测结果不再写入可复用缓存；后续播放会继续进行有界确认探测，避免错误不支持路由、黑屏或只有声音。
- 三端统一为 `0.3.5` / `versionCode 30005`，沿用正式签名并支持同变体覆盖安装。

### English

- Improve the TV Dolby Vision compatibility route: when no end-to-end DV decoder is available, use only the source's verified HDR10, HLG, or SDR base layer. A DV-capable panel is no longer treated as proof of chip-level DV decoding.
- Recognize Dolby Vision codec/configuration evidence in ordinary `video/hevc` tracks, including common HEVC DV profiles and aliases; the track no longer needs to advertise `video/dolby-vision`.
- Strip RPU/EL NAL units from both Annex-B and length-prefixed samples. Validate a complete access unit before compaction and preserve the original bytes if parsing fails, protecting ordinary HEVC samples.
- Do not persist weak probe results that lack a profile/level, video track, or compatibility-base evidence. A bounded confirmation probe resolves the actual route instead of retaining a false unsupported-DV decision, black video surface, or audio-only playback.
- Unify all three variants under `0.3.5` / `versionCode 30005` with the existing release certificate for in-place updates.

## 0.3.4

### 中文

- 修复旧播放器关闭后进程级 Range 缓存账目未及时释放的问题；切换视频、退出详情页或重新打开播放器时，旧源的已提交窗口会立即归还，取消中的网络响应只保留自己的有界预留，避免新视频在有效 Surface 创建后被错误判定为内存不足。
- 修复在途 Range 数据把缓冲进度提前显示为 `100%` 的问题。只有已提交且连续的缓存达到启播门槛后才显示 `100%` 并放行播放，避免进度到顶、速度归零但播放器仍等待未提交数据。
- 补齐 `dvav`/`dva1` AVC Dolby Vision codec 标识的 HDR/DV 识别；针对已确认会在 Dolby Vision 兼容设备上黑屏的 NVT/HiSilicon/MStar 原生 DV 解码器，改走实际兼容的 HDR10/HLG/SDR 基础层；真实可用的原生 DV 解码器仍保留原生路径。HDR 输出模式在首帧前按真实轨道和解码格式激活。
- 三端统一为 `0.3.4` / `versionCode 30004`，继续使用原正式签名，支持同变体覆盖安装。

### English

- Fix stale process-wide Range-cache accounting after a player is closed. Source switches, leaving a detail page, and reopening playback now return committed windows immediately; cancelled network responses retain only their bounded per-source reservations, so a new source is not rejected after a valid surface is ready.
- Prevent in-flight Range bytes from claiming `100%` buffering. The overlay reaches `100%` and playback is released only after committed contiguous bytes satisfy the startup gate, avoiding a zero-speed, never-starting player.
- Recognize the `dvav`/`dva1` AVC Dolby Vision codec aliases for HDR/DV routing. Route confirmed black-screen NVT/HiSilicon/MStar Dolby Vision decoder paths through the actual compatible HDR10/HLG/SDR base layer. Devices with a working native DV decoder keep the native route, and HDR output is activated from the real track and decoder format before the first frame.
- Unify all three variants under `0.3.4` / `versionCode 30004` with the existing release certificate for in-place updates.

## 0.3.3

### 中文

- 64 位高堆设备按 Java 堆分层使用 `192/288/384 MiB` 原始 Range 缓存：`<=640 MiB` 为 `192 MiB`，高于 `640 MiB` 为 `288 MiB`，达到 `1 GiB` 为 `384 MiB`。网络块仍为 `24 MiB`，直播/HLS 继续使用独立流式缓存策略。
- 32 位和低堆设备继续使用 `192 MiB` 上限、单预取通道和有界探测；关闭相邻并发预取，减少 GC 竞争和 OOM 风险。
- 高堆 64 位进程级缓存预算与分层同步，并为解码器、解封装器、字幕和界面保留 `128 MiB`；32 位/低堆设备继续保留更保守的 `96 MiB` 余量，大文件不会被整体分配到内存。
- Range payload 分片改为 `256 KiB`，减少对象数量和 GC 压力；6677 Range 路径继续复用 HTTP/1.1 连接。
- 错误日志增加每个 Range 窗口的有效字节、耗时、bytes/s、预取和有界重试信息，用于区分源站低速与设备调度压力；不记录正常播放噪声。
- 三端统一为 `0.3.3` / `versionCode 30003`，沿用正式签名，签名 SHA-256 为 `7c05de517bc51e22f782b2369704c74d459aa15d4e0074f1f2c3491cc76d6bbc`。

### English

- Tier the raw Range cache on high-heap 64-bit devices at `192/288/384 MiB`: `192 MiB` at or below `640 MiB`, `288 MiB` above `640 MiB`, and `384 MiB` at or above `1 GiB`. Network windows remain `24 MiB`; live/HLS keeps its separate streaming cache policy.
- Keep 32-bit and low-heap devices at a `192 MiB` ceiling with one prefetch lane and bounded probing. Disable sibling prefetch there to reduce GC contention and OOM risk.
- Align high-heap 64-bit process budgets with the cache tiers while reserving `128 MiB` for decoders, demuxers, subtitles, and UI; 32-bit/low-heap devices retain a conservative `96 MiB` headroom. A large source is never allocated in full.
- Use `256 KiB` Range payload slices to reduce object count and GC pressure; retain HTTP/1.1 connection reuse for the `6677` Range path.
- Add error-only Range diagnostics for effective bytes, elapsed time, bytes per second, prefetch, and bounded retries so source stalls can be separated from local scheduling pressure.
- Unify all three variants under `0.3.3` / `versionCode 30003` with the existing release certificate, SHA-256 `7c05de517bc51e22f782b2369704c74d459aa15d4e0074f1f2c3491cc76d6bbc`.

## 0.3.2

### 中文

- WebDAV 支持 HTTPS 域名、HTTPS IPv4 和 HTTPS IPv6 地址。HTTPS 未写端口时使用 `443`，HTTP/AList 仍使用 `5244`；显式端口保持不变。
- WebDAV 目录、视频和外挂字幕下载均保留 HTTPS 与认证信息，继续使用系统证书校验，不信任自签名证书。
- 三端版本统一为 `0.3.2` / `versionCode 30002`，沿用正式签名并支持覆盖安装。

### English

- WebDAV now supports HTTPS hostnames, IPv4 addresses, and IPv6 addresses. HTTPS without an explicit port uses `443`; HTTP/AList retains `5244`, and explicit ports are preserved.
- WebDAV listings, video playback, and external subtitle downloads retain HTTPS and authorization while using normal system certificate validation. Self-signed certificates are not trusted.
- All three variants use `0.3.2` / `versionCode 30002` with the existing release certificate for in-place updates.

## 0.3.1

### 中文

- 修复 HDR 已识别但色彩信号在探测到解码之间丢失的问题，保留源 PQ/HLG、色域、范围和真实静态元数据；不再将 HLG 强制写成 PQ，也不伪造固定 1000 nit 母版数据。
- 修复 Dolby Vision 配置记录和 codec 字符串中的 profile/level 解析；存在真实 DV 硬解码器时保留原生候选，再按实际 profile/level 决定；原生路径保留 RPU 动态数据。
- Dolby Vision 后备仅使用实际兼容基础层：Profile 7 / 8.1 为 HDR10，8.4 为 HLG，8.2 为 SDR；Profile 5 不再被误当成普通 HDR10 基础层。
- 显示能力跟随播放窗口所属显示器更新；窗口附着及焦点恢复时重申 HDR 请求，避免手机窗口生命周期使请求丢失。亮度继续由设备控制，不将格式识别或窗口接受状态误报为实测面板输出。
- 修复独立直播进程使用旧直播地址及空列表阻断加载的问题，使用最新已保存地址并按实际内容识别列表类型。
- 三端统一为 `0.3.1` / `versionCode 30001`，保留既有签名、24 MiB Range 块、96 MiB 点播启播目标、192 MiB 原始缓存上限和既有音频策略。实机覆盖与验证边界见 [发布说明](0.3.1/RELEASE_NOTES.md)。

### English

- Fix loss of HDR color signaling between probing and decoder setup. Preserve source PQ/HLG, color standard, range, and actual static metadata instead of forcing HLG to PQ or synthesizing a fixed 1000-nit mastering descriptor.
- Correct Dolby Vision configuration-record and codec-string profile/level parsing. Retain a native candidate when an actual DV hardware decoder exists, then select against the actual profile/level capabilities; native paths preserve dynamic RPU data.
- Use only real compatible Dolby Vision bases: Profile 7 / 8.1 for HDR10, 8.4 for HLG, and 8.2 for SDR. Profile 5 is not treated as an ordinary HDR10 base layer.
- Follow the playback window's current display and reassert HDR requests on attachment and focus restoration, addressing lost requests on phones. Brightness stays device-controlled; format detection or window acceptance is not reported as measured panel output.
- Fix stale live URLs and empty-list startup blocking in the standalone live process. Use the latest saved URL and detect playlist type from content.
- Unify all variants under `0.3.1` / `versionCode 30001`, retaining the existing certificate, 24 MiB Range chunks, 96 MiB VOD startup target, 192 MiB raw-cache ceiling, and existing audio policy. See the [release notes](0.3.1/RELEASE_NOTES.md) for verification scope.

## 0.3.0

### 中文

- 针对已确认的 Java 堆内存耗尽，统一约束同一进程的 Range 缓存、在途下载与播放资源；原始缓存配置上限为 192 MiB，点播正常启播目标为 96 MiB，网络块保持 24 MiB。实际缓存须为样本队列、界面、字幕等保留堆空间。
- 普通后台预取保留 96 MiB Java 堆余量，补齐最小连续缓冲时至少保留 48 MiB；若无法容纳最小缓冲，保留播放页并显示可重试内存提示，避免无限等待或自动换流。
- 首播、恢复、Seek 和真实重新缓冲根据当前视频位置之后的连续有效数据就绪状态放行；保留可复用缓存，避免探测尾部索引被计作播放缓冲或重新缓冲反复清空已有数据。直播保持单独流式策略。
- 退出播放与切源立即使旧回调失效并释放播放器、缓存和字幕任务；历史保存异常不再跳过资源释放。刷新首页数据源时清理旧页面堆栈，避免旧详情预览继续占用资源。
- 视频探测改为有界字节扫描，减少二进制大字符串分配；播放期间停止反复全页模糊截图；海报内存缓存限制为 4–16 MiB。错误日志总量限制为 512 KiB 并轮转。
- 9978 网页提供订阅、直播、WebDAV 地址、账号、密码五个独立确认项。网页只填入对应软件输入框，关闭的输入框在下次打开时填入；保存和启用仍须在软件内确认，回车不自动提交。
- 保留本地/WebDAV 文件夹式外挂字幕选择、字幕选择恢复与独占显示。HDR 仅调整没有源样式的纯文字字幕为浅灰字/黑色描边；保留 ASS/SSA、样式文本和位图字幕的设计。
- 保持硬件视频解码、HDR 能力路由和既有音频输出策略；独立全屏播放器使用 `:player`，32 位详情预览仍在主进程。三端统一为 `0.3.0`、`versionCode 30000`，沿用既有签名。

### English

- Address confirmed Java heap exhaustion by bounding Range data, in-flight downloads, and playback resources within the same process. The configured raw-cache ceiling is 192 MiB, normal VOD startup targets 96 MiB, and network chunks remain 24 MiB. The effective cache leaves heap room for sample queues, UI, subtitles, and other work.
- Normal background prefetch leaves 96 MiB of Java heap headroom; completing the minimum contiguous runway leaves at least 48 MiB. If memory cannot support that runway, keep a retryable memory message on the playback page instead of waiting indefinitely or switching sources.
- Gate startup, resume, seek, and genuine rebuffering on contiguous usable data ahead of the playback position. Retain reusable cache instead of counting tail-index probes as playback data or clearing downloaded data repeatedly. Live retains its separate streaming policy.
- Invalidate old callbacks and release player, cache, and subtitle work immediately on exit or source change. History-save failures no longer skip teardown. Home-source refresh clears old page stacks to avoid retaining detail previews.
- Replace large binary-string probes with bounded byte scans, suppress repeated full-page blur captures during playback, and bound poster memory caching to 4–16 MiB. Error-only internal logs rotate within 512 KiB total.
- Give subscription, live, WebDAV URL, username, and password separate confirmation controls on the port 9978 page. Browser confirmation fills only the matching application input, including a pending fill when its dialog opens later. Saving and activation require in-app confirmation; Enter does not submit.
- Retain local/WebDAV folder browsing, external-subtitle selection restoration, and exclusive subtitle rendering. HDR light-gray text/black outline applies only to unstyled text; ASS/SSA, styled text, and bitmap designs remain source-defined.
- Preserve hardware video decoding, HDR capability routing, and audio output policy. Standalone fullscreen playback uses `:player`; 32-bit detail previews remain in the main process. All variants use `0.3.0` (`versionCode 30000`) with the existing signing certificate.

## 0.2.9.4.1

### 中文

- 播放时可从 Android 系统文件选择器浏览内部存储及已挂载存储，手动选择外挂字幕不再要求与视频同名；支持解析器现有的 SRT、ASS/SSA、SCC、STL、TTML 和 VTT 格式。
- 持久化所选文档 URI 的读取授权，避免播放初始化把 `content://` 当作普通文件路径清除；本地字幕读取限制为 8 MiB，避免异常大文件占满内存。
- 对系统播放器设置有界的样本缓冲和 Range 滚动窗口，降低 32 位/低堆设备播放高码率大文件时的内存峰值；移除 Range 请求上的强制关闭连接，允许 HTTP 连接复用。
- 新增 WebDAV/AList 入口，可在设置中保存服务器地址、账号和密码，从首页浏览目录并直接播放；同目录同名字幕自动加载，手动选择字幕也会列出当前 WebDAV 目录内可识别的字幕文件。
- 修复 9978 网页提交点播订阅地址时字段映射错误，以及直播/订阅地址虽已保存却未刷新设置显示或仍使用旧配置的问题；提交后更新设置地址并重新加载配置，返回主页时也会应用新值。
- 三端版本统一为 `0.2.9.4.1`、`versionCode 20941`，沿用 `0.2.9.4` 签名证书，支持覆盖安装。

### English

- Open Android's system document picker to browse internal and mounted storage. Manually selected external subtitles no longer need to share the video's filename; supported formats are SRT, ASS/SSA, SCC, STL, TTML, and VTT.
- Persist read access to the selected document URI so playback initialization does not mistake `content://` for a filesystem path. Local subtitle reads are capped at 8 MiB.
- Bound sample buffering and rolling Range windows to reduce memory peaks on 32-bit and low-heap devices playing high-bitrate large files. Range requests can reuse HTTP connections.
- Added a WebDAV/AList entry with saved server credentials, directory browsing, direct playback, automatic same-name sibling subtitles, and manual subtitle selection from the current remote directory.
- Fixed port 9978 configuration submission and application: subscription fields are mapped correctly, setting values refresh, and updated subscription/live sources reload before returning to playback.
- Unified all variants under `0.2.9.4.1` (`versionCode 20941`) with the `0.2.9.4` signing certificate for in-place updates.

## 0.2.9.4

### 中文

- HDR 字幕仅对没有源样式的纯文字 cue 使用浅灰字和黑色描边；ASS/SSA、带 HTML/WebVTT 标记或样式 span 的文本字幕保留源颜色、字号和样式，PGS/VobSub 位图字幕不再染色。
- 将 9978 管理服务启动移至应用进程初始化阶段，首页 Activity 重建或关闭不再停止监听；端口占用时记录原因并尝试后续端口，启动结果写入运行日志。
- 补齐管理页 `/api` 路由；浏览器显式确认配置后只保存地址，不触发应用重启；输入框回车不再自动提交。
- 统一选择弹窗确认行为：新选项应用后关闭，确认当前选项也关闭；API 历史选择弹窗采用相同行为。
- 播放页字幕渲染增加异常隔离和空视图保护；字幕样式异常时回退到原始 cue，避免进入详情或播放页时被字幕视图带崩。
- 三端版本统一为 `0.2.9.4`、`versionCode 20940`，沿用原签名证书，支持覆盖安装。

### English

- Apply the light-grey HDR tone and black outline only to plain text cues without source styling. ASS/SSA, HTML/WebVTT-marked text and styled spans retain their source colors and presentation; PGS/VobSub bitmap subtitles remain untouched.
- Start the port 9978 management server during application-process initialization. Home activity recreation or exit no longer stops the listener; port conflicts are logged and the next available port is tried.
- Add the `/api` management route. Explicit browser confirmation saves configuration without restarting the app, and pressing Enter in an address field no longer submits it.
- Make selection dialogs close consistently after a new choice or confirming the already-selected option, including API history.
- Unified all variants under `0.2.9.4` (`versionCode 20940`) with the existing signing certificate.

## 0.2.9.3.8

### 中文

- 修复触摸、遥控器和手势拖动进度后，播放器在恢复播放前不显示缓冲百分比和网速的问题。Seek 会清除旧缓冲值，并持续显示统一的缓冲提示直到新的缓冲窗口结束或首帧真正渲染。
- 修复非中文 HDR 文本字幕仍走系统白色渲染路径的问题。所有文本轨道统一走应用字幕层，HDR 使用浅灰文字和黑色描边；字幕源颜色 span 不会覆盖 HDR 样式。
- 修复手机、平板及不同 DPI 下首页海报底部标题被裁切的问题，按实际卡片宽度测量底部信息区，并提升移动端字幕的自适应字号。
- 三端版本统一为 `0.2.9.3.8`、`versionCode 20938`，沿用原签名证书，支持覆盖安装。

### English

- Fixed seek buffering status disappearing after touch, remote, or gesture seeks. The stale range percentage is cleared and one shared percentage/speed overlay remains until the new buffer window ends or a real first frame is rendered.
- Fixed non-Chinese HDR text tracks falling back to the vendor's bright-white renderer. All text tracks use the app subtitle overlay, with light-grey HDR glyphs and a black outline independent of source color spans.
- Fixed homepage poster footer titles being clipped on phones, tablets, and different DPIs by measuring the footer against the actual card width; mobile subtitle sizing is now adaptive.
- Unified all variants under `0.2.9.3.8` (`versionCode 20938`) with the existing signing certificate.

## 0.2.9.3.7

### 中文

- 修复 HDR 非中文文本字幕仍被源文件白色颜色 span 覆盖的问题，HDR 字幕现在重建为无颜色 span 的浅灰文字并保留黑色描边。
- HDR 状态晚于字幕轨道初始化时，重新绑定应用字幕回调并压制原生白色字幕层。
- 三端版本统一为 `0.2.9.3.7`、`versionCode 20937`，沿用原签名证书。

### English

- Fixed non-Chinese HDR text captions retaining white source color spans; HDR captions are rebuilt as span-free light-grey text with a black outline.
- Rebinds the app subtitle callback and suppresses the native white subtitle layer when HDR is promoted after track initialization.
- Unified all variants under `0.2.9.3.7` (`versionCode 20937`) with the existing signing certificate.

## 0.2.9.3.6

### 中文

- 修复首页宽比例海报底部标题和播放信息被裁切的问题，动态海报为底部信息保留完整空间。
- 限制详情页播放地址和简介的显示高度，长地址仅显示省略预览，复制操作仍保留完整地址，避免遮挡下方操作按钮。
- HDR 下文本字幕统一经过应用侧浅灰色填充和黑色描边；PGS/VobSub 等位图字幕保留设备原生路径，避免因系统无位图回调导致字幕消失。
- 三端版本统一为 `0.2.9.3.6`、`versionCode 20936`，沿用原签名证书，支持覆盖安装。

### English

- Fixed clipped homepage poster footer text by reserving stable space for the title and playback metadata on wide poster ratios.
- Capped detail-page playback URL and description display so long parser output cannot cover the four action buttons; copying still uses the complete URL.
- HDR text subtitles now use the app overlay with a light-grey fill and black outline; PGS/VobSub bitmap subtitles retain the native path because Android MediaPlayer does not expose bitmap callbacks.
- Unified all variants under `0.2.9.3.6` (`versionCode 20936`) while retaining the existing signing certificate.

## 0.2.9.3.5

### 中文

- 修复首页海报底部标题被裁剪的问题：底部信息区增加稳定高度，标题支持两行显示并适配不同海报比例。
- 修复视频详情页右侧简介过长挤压四个操作按钮的问题；顶部信息区固定在可用面板高度内，简介限制为两行并保留按钮可见。
- 修复 HDR/Dolby Vision 下非中文文本字幕仍被系统渲染为纯白的问题。所有文本语言统一使用应用字幕层的浅灰字形和深色描边；PGS/VobSub 位图字幕保持独立渲染路径。
- 三端版本统一为 `0.2.9.3.5`、`versionCode 20935`，沿用原签名证书，支持覆盖安装。

### English

- Fixed homepage poster titles being clipped by giving the bottom information layer a stable height and allowing two-line titles across poster ratios.
- Fixed the detail-page description growing into the four action buttons. The top information panel now stays within the available height, with the description capped at two lines.
- Fixed non-Chinese HDR/Dolby Vision text subtitles being painted pure white by the vendor renderer. All text languages now use the app subtitle overlay with a light-grey glyph and dark outline; PGS/VobSub bitmap subtitles keep their bitmap path.
- Unified all variants under `0.2.9.3.5` with `versionCode 20935`, retaining the existing signing certificate for in-place updates.

## 0.2.9.3.3

### 中文

- 修复触摸进度条、遥控器快进/回退和手势 Seek 提交后只显示快进提示的问题：统一显示真实缓冲百分比与当前网速，直到播放器报告缓冲结束。
- 统一 HDR 文本字幕与 PGS/VobSub 位图字幕为淡灰色 `RGB 224` 字形和黑色描边；SDR 字幕保留字幕源颜色。
- 三端版本统一为 `0.2.9.3.3`、`versionCode 20933`，沿用原签名证书，支持覆盖安装。

### English

- Fixed touch-bar, remote, and gesture seek commits that only showed the seek hint. The shared real buffering monitor now keeps buffered percentage and current transfer speed visible until buffering ends.
- Unified HDR text and PGS/VobSub bitmap subtitles to a light-grey `RGB 224` glyph with a black outline; SDR subtitles retain source-provided colors.
- Unified all variants under `0.2.9.3.3` with `versionCode 20933`, retaining the existing signing certificate for in-place updates.

## 0.2.9.3.2

### 中文

- 彻底修复 HDR 字幕仍显示纯白的问题：HDR 文本字形固定为中性灰 `RGB 192`，描边固定为纯黑，不再使用字幕文件里的白色填充或白色描边。
- 修复播放开始后才识别 HDR 时的路径切换：已选文本字幕会从 Android 原生白色字幕渲染器迁移到应用灰字黑描边叠加层；PGS/VobSub 位图字幕继续使用位图渲染。
- SDR 字幕不改变字幕文件原有颜色和样式。
- 三端版本统一为 `0.2.9.3.2`、`versionCode 20932`，沿用 `0.2.9.3.1` 的签名证书，支持覆盖安装。

### English

- Fully fixed HDR subtitles remaining pure white: HDR glyphs now use neutral grey `RGB 192` and a pure black outline, independent of white colors from the subtitle file.
- When HDR is detected after playback starts, the selected text track is moved from Android's native white subtitle renderer to the app's grey-glyph/black-outline overlay. PGS/VobSub bitmap subtitles keep their bitmap path.
- SDR subtitles keep the file's original colors and styling.
- Unified all three variants under `0.2.9.3.2` with `versionCode 20932`, retaining the `0.2.9.3.1` signing certificate for in-place updates.

## 0.2.9.3.1

### 中文

- 修复 HDR 文本字幕绕过应用字幕层、由 Android 原生字幕渲染器显示为纯白的问题。HDR 文本轨道现在统一走带黑色描边的中性灰叠加层；PGS/VobSub 等位图轨道保持位图渲染路径。
- 三端版本统一为 `0.2.9.3.1`、`versionCode 20931`，沿用 `0.2.9.3` 的签名证书，支持覆盖安装。

### English

- Fixed HDR text subtitles bypassing the app subtitle overlay and being rendered as bright white by Android's native subtitle renderer. HDR text tracks now use the neutral-grey overlay with a black outline; PGS/VobSub bitmap tracks keep their bitmap path.
- Unified all three variants under `0.2.9.3.1` with `versionCode 20931`, retaining the `0.2.9.3` signing certificate for in-place updates.

## 0.2.9.3

### 中文

- 修复手机和小屏设备视频详情页右上角简介/操作按钮被遮挡或裁切的问题，按钮现在会在可用宽度内均分布局。
- HDR 预检扩展到所有三端，识别 HDR10、HDR10+、HLG、静态 HDR 元数据、杜比视界，以及厂商丢失 transfer 字段时的 HEVC Main10/BT.2020 HDR 轨道；带保存进度的视频在恢复播放前先请求 HDR 窗口模式。
- HDR 文本字幕和位图字幕统一为中性灰色（RGB 232），不再因 ASS/HTML 字体颜色或 Dolby Vision/HDR10 类型不同而出现亮度和颜色差异；SDR 字幕保持原设置。
- 底部播放菜单显示期间，在右上角显示 `HDR` 或 `SDR` 角标；菜单隐藏、退出全屏或回到嵌入式预览时角标同步消失。
- 三端版本统一为 `0.2.9.3`、`versionCode 2093`，沿用 `0.2.9.2` 的签名证书，支持覆盖安装。

### English

- Fixed clipped or covered description/action buttons in the upper-right area of phone and small-screen detail pages; the action row now divides its available width evenly.
- Extended HDR preflight to all three variants. HDR10, HDR10+, HLG, static HDR metadata, Dolby Vision, and vendor tracks that expose HEVC Main10/BT.2020 with an unspecified transfer are classified before playback; saved-progress playback requests HDR before resume.
- Text and bitmap subtitles use one neutral HDR tone (RGB 232) across Dolby Vision, HDR10, HDR10+, and HLG. SDR subtitles retain their configured color.
- While the bottom playback menu is visible, the upper-right badge shows `HDR` or `SDR`; it disappears with the menu, on fullscreen exit, or in embedded preview.
- Unified all three variants under `0.2.9.3` with `versionCode 2093`, retaining the `0.2.9.2` signing certificate for in-place updates.

## 0.2.9.2

### 中文

- 触屏播放时，视频画面只允许双击直接切换播放/暂停；单击画面只呼出或收起底部播放栏。
- 底部播放栏显示时，最左侧改为与其他控件一致的播放/暂停按钮，点击该按钮切换播放状态。
- 拖动进度条时，在同一提示中显示目标时间、缓冲状态/百分比和网络速度，并隐藏重复的缓冲提示。
- 修复手机和小屏设备详情页右侧操作按钮布局，并突出显示上次播放的剧集。
- HDR 运行时识别使用 PQ/HLG、静态 HDR 信息和明确的 HDR10+/DV 标记；Main10 位深或 BT.2020 色域本身不再误判为 HDR。
- 检测到 HDR 视频轨后请求系统 HDR 窗口模式；HDR 亮度继续由设备管理。
- 统一普通、聚焦和禁用状态的按钮明暗对比度，浅色背景使用深色文字，深色背景使用浅色文字。
- 三端版本统一为 `0.2.9.2`、`versionCode 2092`，沿用 `0.2.9.1` 的签名证书，支持覆盖安装。

### English

- On touch devices, double-tapping the video surface is the only direct play/pause gesture; a single tap only reveals or hides the bottom transport bar.
- The leftmost control in the visible transport bar is now a normal play/pause button and toggles playback when pressed.
- Seeking shows the target time, buffer state/percentage, and network speed in one overlay, with duplicate loading indicators suppressed.
- Fixed action-button visibility on phone and small-screen detail pages, and highlighted the last-played episode.
- Runtime HDR detection uses PQ/HLG, static HDR information, and explicit HDR10+/Dolby Vision markers; Main10 bit depth or BT.2020 gamut alone no longer causes false HDR classification.
- The system HDR window mode is requested when an HDR video track is detected; display brightness remains device-controlled.
- Button contrast is consistent across normal, focused, and disabled states: dark text on light backgrounds and light text on dark backgrounds.
- Unified all three variants under `0.2.9.2` with `versionCode 2092`, retaining the `0.2.9.1` signing certificate for in-place updates.

## 0.2.9.1

### 中文

- 触屏设备全屏播放时，单击先显示底部播放栏；仅在播放栏已显示时单击才切换播放/暂停；播放栏隐藏时双击可直接切换。Android TV 保留遥控器按键行为。
- HDR 播放字幕改为更明亮的中性灰白色，同时保持低于峰值白，文本和位图字幕显示一致。
- 修复设置相关弹窗在浅色按钮背景上仍使用浅色文字、深色面板上使用深色文字的问题，文字颜色现在随焦点状态匹配背景。
- 三端版本统一为 `0.2.9.1`、`versionCode 2091`，沿用 `0.2.9` 的签名证书，支持覆盖安装。

### English

- Touch controls now reveal the bottom bar on the first single tap, toggle playback only while the bar is visible, and allow a direct double-tap toggle while hidden. Android TV retains its remote-key behavior.
- HDR subtitles now use a brighter neutral grey-white tone while remaining below peak white; text and bitmap subtitles are aligned.
- Fixed contrast mismatches in settings-related dialogs so light button backgrounds use dark text and dark panels use light text, including focused states.
- Unified all three variants under `0.2.9.1` with `versionCode 2091`, retaining the `0.2.9` signing certificate for in-place updates.

## 0.2.9

### 中文

- 完善 HDR10、HDR10+、HLG、BT.2020、SMPTE 2084/2094 和杜比视界的运行时识别；播放器在可用时请求系统 HDR 色彩模式。
- HDR 播放期间不再修改窗口或系统亮度，亮度交由电视/手机系统和面板控制；播放控制层降低透明度，字幕使用不透明灰色调。
- 应用缓存统一限制为 64 MiB，写入后按最旧文件轮转；配置、JS、JAR 和播放器缓存均纳入预算。
- 修复厂商只返回部分字幕轨道时的合并逻辑，保留探测到的其他语言并去除重复轨道。
- 三端统一为 `0.2.9`、`versionCode 2090`，继续使用设备硬件解码和原有签名证书。

### English

- Improved runtime detection for HDR10, HDR10+, HLG, BT.2020, SMPTE 2084/2094, and Dolby Vision; the player requests the platform HDR color mode when available.
- HDR playback no longer changes window or system brightness. Brightness remains owned by the TV/phone system and panel; playback controls are dimmed and subtitles use an opaque grey tone.
- Unified the application cache budget at 64 MiB with oldest-first rotation after writes; configuration, JS, JAR, and player caches are included.
- Fixed subtitle-track merging when vendor players expose only part of the embedded list, preserving other detected languages and removing duplicates.
- All three variants are `0.2.9` with `versionCode 2090`, retaining hardware decoding and the existing signing certificate.

## 0.2.8

### 中文

- 受控应用内 `do=m3u8` / `proxyM3u8` 源统一通过 `go=live&type=m3u8` 路由 HLS 播放列表和媒体分片，避免本地 HLS 地址被错误当作普通直连流。
- URL 规范化保留嵌套签名 URL 的原始转义层级，避免 `%2B`、`%25` 等值被二次解码后破坏签名。
- HLS 分片采用独立 HTTP/1.1 连接，并按系统 DNS、配置 DNS、系统 DNS 的有限顺序恢复；无 `.m3u8` 后缀的子播放列表会正确识别为播放列表，不会被误当作媒体分片。
- 最终 HTTP 失败会受控结束当前 HLS 请求，防止系统播放器对同一地址无限重新 prepare；不改变既有大文件 Range、进度恢复、`416` 和连续拖动的恢复边界。
- 三端继续保留设备硬解、立体声 PCM、HDR 字幕、Java64 触控/手势/焦点链、海信独立包名/ABI 和原签名证书。统一为 `0.2.8`、`versionCode 2080`，可覆盖安装 `0.2.7` 及更早版本。

### English

- Controlled in-app `do=m3u8` / `proxyM3u8` sources now route HLS playlists and media segments through `go=live&type=m3u8`, preventing local HLS URLs from being mistaken for ordinary direct streams.
- URL normalization preserves the raw escaping level of nested signed URLs so values such as `%2B` and `%25` are not invalidated by a second decode pass.
- HLS segments use independent HTTP/1.1 connections with bounded system-DNS, configured-DNS, then system-DNS recovery. Child playlists without a `.m3u8` suffix are recognized as playlists instead of media segments.
- Terminal HTTP failures end the current controlled HLS request instead of making the system player prepare the same URL indefinitely; existing large-file Range, saved-progress, `416`, and repeated-scrub recovery boundaries remain unchanged.
- All variants retain device hardware decode, stereo PCM, HDR subtitles, the Java64 touch/gesture/focus chain, the independent Hisense package/ABI, and the existing signing certificate. Version `0.2.8` (`versionCode 2080`) installs over `0.2.7` and earlier releases.

## 0.2.7

### 中文

- 修复本地 `6677/proxy/play` 在恢复进度的非零 Range 请求中偶发返回“PNG 文件头 + EBML 视频头”的污染正文。数据源现在识别并丢弃整段错误响应后重试原始 Range，避免图片头进入 Matroska 解码器后造成缓冲 0%、黑屏或播放超时。
- 保持系统硬解单一前台 Range 读取链、`8 MiB` 首包/前台窗口、最大 `16 MiB` 窗口和大文件持续缓存；异常 Range 不会破坏正常首播、恢复进度或连续拖动。
- 收紧源重试次数和活动缓冲状态边界，避免异常响应无限重试，同时保留临时网络失败的自动恢复。
- Java32、Java64 和 Hisense 三端同步本次播放核心与回归测试，保留设备硬解、立体声 PCM、HDR 字幕、Java64 触控/手势/焦点链、海信独立包名/ABI 和原签名证书。三端统一为 `0.2.7`、`versionCode 2070`，可覆盖安装 `0.2.6`。

### English

- Fixed an intermittent non-zero Range response from local `6677/proxy/play` sources that returned a contaminated body consisting of a PNG signature followed by the video's EBML header. The data source now rejects the entire response and retries the original Range, preventing an image prefix from reaching the Matroska extractor and causing 0% buffering, black video, or playback timeouts.
- Preserved the single foreground system-codec Range lane, the `8 MiB` first/foreground window, the bounded `16 MiB` window, and sustained large-file caching; malformed responses cannot regress normal startup, resume, or repeated scrubbing.
- Bounded source retries and active-buffer handling so malformed responses cannot loop forever while recoverable transient network errors still retry.
- Synchronized the playback core and regression tests across Java32, Java64, and Hisense while retaining hardware video decoding, stereo PCM audio, HDR subtitles, the Java64 touch/gesture/focus chain, the independent Hisense package/ABI, and the existing signing certificate. All variants are `0.2.7` with `versionCode 2070`, installable over `0.2.6`.

## 0.2.6

### 中文

- 修复本地 `6677/proxy/play` 源的非标准 Range 响应：只有“请求起点 `+8`、请求终点 `-8`、正文连续且少 8 字节”这一已确认形态会兼容处理；普通短包、空包、错误偏移和 `416` 仍严格重试，不再把错误数据伪装成完整缓存窗口。
- 系统硬解播放器改为单一前台 Range 读取链，首包和前台窗口保持 `8 MiB`、最大窗口 `16 MiB`；系统解码路径不再与后台 Range 预读竞争，也不再被启动预读任务长时间阻塞，打开视频后立即开始真实读取。
- 保留大文件持续缓存、恢复进度和重复拖动保护；跨数据源重建传递已确认的文件长度，避免带进度视频因临时 `416` 被误判为加载失败或播放超时。
- 准备、缓冲和 seek 期间显示真实缓冲百分比与网速；首帧、缓冲结束或详情页小窗稳定后清理过期的加载文字、旋转图标和快进/回退提示。
- 修复位图字幕在 HDR 输出下透明或颜色异常的问题：HDR 使用不透明灰色字形和黑色描边，SDR 保持白色字形；保留字幕默认开启、全屏开关和轨道恢复能力。
- 播放核心、回归测试和版本配置同步到 Java64 与 Hisense；保留 Java64 触控/手势/焦点链、Hisense 独立包名 `com.github.tvbox.osc.hisense` 与 `armeabi-v7a` ABI。三端统一为 `0.2.6`、`versionCode 2060`，沿用原签名证书。

### English

- Fixed the confirmed non-standard Range response from local `6677/proxy/play` sources. Only the exact contiguous-body shape with request start `+8`, request end `-8`, and an eight-byte short body is accepted; ordinary short, empty, offset, and `416` responses still retry strictly instead of becoming false cache windows.
- The system-codec path now uses one foreground Range loading lane with an `8 MiB` first/foreground window and a bounded `16 MiB` maximum. It no longer competes with a background Range reader or waits behind a startup-prebuffer gate, so opening a video starts real I/O immediately.
- Preserved sustained large-file caching, resume positions, and repeated-scrub protection. A verified content length is carried across data-source recreation so a temporary `416` on a saved-position read cannot become a false load failure or timeout.
- Buffering percentage and transfer speed remain visible during prepare, rebuffer, and seek; stale loading text, spinners, and seek icons are cleared after the first frame, buffering end, or stable embedded preview.
- Normalized bitmap subtitles for HDR output: opaque grey glyphs with a black outline on HDR, white glyphs on SDR. Subtitle default-on behavior, fullscreen toggle, and track recovery remain intact.
- Synchronized the playback core, regression tests, and version configuration to Java64 and Hisense while preserving Java64 touch/gesture/focus behavior, the Hisense package `com.github.tvbox.osc.hisense`, and `armeabi-v7a`. All variants are `0.2.6` with `versionCode 2060` and the existing signing certificate.

## 0.2.5

### 中文

- 三端同步统一播放器核心：ExoPlayer 负责时钟、解封装和持续缓存，视频只从设备声明的硬件 `MediaCodec` 解码器中选择，不再走软件视频解码或 MPV 兼容播放器。
- 新增设备能力驱动的杜比视界路由。设备同时具备 `video/dolby-vision` 硬件解码器和 Dolby Vision 输出能力时保留完整杜比视界流并直接硬解；不具备端到端能力时，才对 DV 流剥离 RPU/EL、补齐 HDR10/HLG 元数据并解码基础层。
- 音频渲染器固定为系统 `MediaCodec` 优先、FFmpeg 后备。设备支持的 Dolby Atmos、AC-3、E-AC-3/JOC、DTS、TrueHD 等格式优先使用设备硬解；所有解码结果经过降混后以双声道 PCM 输出，避免光纤/ARC 音箱因多声道源码无声。
- 收紧硬件能力判定：DV、HEVC Main10、AVC High10 和音频候选不再把 Google/C2 软件解码器或仅有配置声明的能力误判为硬解；FFmpeg 扩展不可用时也不会阻断设备自身可用的 `MediaCodec` 播放链。
- 将 Java32 已验证的首播预缓冲、持续前向缓存、恢复进度前置 seek、无限次拖动保护、假播放完成保护、缓冲百分比和实时网速显示同步到 Java64 与 Hisense。
- 保留 Java64 的触控、手势、单击和焦点链，以及 Hisense 独立包名 `com.github.tvbox.osc.hisense` 和 `armeabi-v7a` ABI；内部日志轮转上限继续保持 1 MB。
- 版本统一为 `0.2.5`，`versionCode 2050`，沿用原签名证书，可覆盖安装 `0.2.4` 及更早版本。

### English

- Synchronized one playback core across all variants: ExoPlayer owns the clock, demuxer, and sustained buffering; video selects only device-declared hardware `MediaCodec` decoders, with no software video or MPV compatibility route.
- Added capability-driven Dolby Vision routing. Devices exposing both a `video/dolby-vision` hardware decoder and Dolby Vision output keep the complete DV stream for native hardware decode; devices without end-to-end capability strip DV RPU/EL and restore HDR10/HLG metadata only for the base-layer path.
- Audio renderer order is platform `MediaCodec` first and FFmpeg second. Device-supported Dolby Atmos, AC-3, E-AC-3/JOC, DTS, and TrueHD use platform hardware decode when available; every decoded result is downmixed to stereo PCM so optical/ARC speakers do not receive unsupported multichannel bitstreams.
- Tightened hardware capability detection so DV, HEVC Main10, AVC High10, and audio routing do not mistake Google/C2 software codecs or declaration-only flags for hardware support. A missing FFmpeg extension no longer blocks streams the device can decode with `MediaCodec`.
- Synchronized the verified Java32 startup prebuffer, sustained forward cache, pre-prepare resume seek, repeated-scrub protection, false-completion guard, buffering percentage, and live network speed display to Java64 and Hisense.
- Preserved Java64 touch, gesture, single-tap, and focus behavior, plus the independent Hisense package `com.github.tvbox.osc.hisense` and `armeabi-v7a` ABI. Internal log rotation remains capped at 1 MB.
- Unified all builds under `0.2.5` with `versionCode 2050` and the existing signing certificate for in-place updates from `0.2.4` and earlier.

## 0.2.4

### 中文

- 修复 64 位直播重试/切台时的渲染面释放竞争：先解除旧 `Surface` 与系统播放器的绑定，再移除渲染视图并释放播放器；重试链不会重复释放同一个播放器。系统播放器继续使用系统供流地址，兼容播放器才使用兼容供流地址，修复“有声音但黑屏”。
- 普通非杜比视界点播在 32 位主版和海信版强制使用 Android 系统 `MediaPlayer` 硬件解码；不再被旧兼容播放器配置或失败回退覆盖。真实杜比视界仍保留独立的原生/兼容路由。
- 恢复历史进度的首个 range seek 获得独立启动窗口；系统播放器处于活跃原生缓冲时，外层超时仅在 180 秒上限内延期，不会在解码首帧或连续快进后错误释放健康播放器。真正准备挂死、原生错误和超过上限仍会正常报错恢复。
- 三端继续保留字幕、音频输出、Java64 触控/手势/焦点链，以及海信独立包名和 32 位 ABI。

### English

- Fixed the Java64 live retry/channel-switch surface-release race: detach the old `Surface` from the system player before removing the render view and releasing the player; the retry path no longer releases the same player twice. System playback keeps the system URL route and only the compatibility player uses the compatibility URL, fixing audio-only black video.
- Ordinary non-Dolby-Vision VOD is pinned to Android `MediaPlayer` hardware decoding on the main 32-bit and Hisense variants, so stale compatibility-player settings and failure fallback cannot override it. Real Dolby Vision keeps its dedicated native/compatibility route.
- Saved-progress startup has its own initial range-seek allowance. While the native player is actively buffering, the outer watchdog defers only within a 180-second ceiling, so first-frame decoding and repeated seeks are not released prematurely. Genuine prepare hangs, native errors, and the ceiling still fail normally.
- All variants retain subtitle and audio behavior, the Java64 touch/gesture/focus chain, and the independent Hisense package and 32-bit ABI.

## 0.2.3

### 中文

- 修复本地代理流客户端继承 `ItvClient` 无限读超时的根因：源站接受连接后中途停发数据时，代理的 `read()` 会永久阻塞，已有的重开/重试恢复逻辑永远不会触发，原生播放器被饿死直到应用强制杀掉播放（"播放超时"/卡死）。现为本地代理流设置 20 秒每次读取的空闲超时（限制的是"连接卡死"，不是总下载时长），卡死连接被及时放弃并自动重开恢复。
- 将同一无限读超时根因扩展修复到另外三条同样在 NanoHTTPD 线程上直接给原生播放器供数的通路：HLS/直播 `ts` 分片转发、非本地 `go=stream` 透传、以及 m3u8 播放列表与分片预取抓取。这些通路此前全部继承无限读超时，源站中途卡住会导致 HLS 源快进/拖动后无限卡死、播放无法开始或直播列表刷新后卡住。现统一走带有限空闲读超时的流式客户端（保留连接复用），静默源被放弃而不是永久挂起。
- 外层缓冲超时把"原生播放器持续缓冲中"当作存活信号刷新（上限 180 秒），避免在代理"检测卡死-放弃-重开"恢复窗口内误杀健康的播放器；仅对缓冲态生效，真正的准备卡死仍会正常超时报错。
- 修复 64 位直播"有声音无画面"：系统播放器解码出音频却始终没有视频输出时，会上报 `MEDIA_INFO_VIDEO_NOT_PLAYING`（805）。此前 `0.2.3` 一度把 805 改为"交给首帧看门狗判定"，但当原生缓冲一直为真时看门狗会无限期推迟，导致直播永久停在有声音无画面。本版恢复到已验证的处理：805 直接触发 `onError`，驱动直播界面的自动换源/重播恢复（`shouldTreatAsVideoStartupFailure` 已排除启播瞬时 805 和纯音频轨，只有真正"有音频无视频"才会走到这里），不再永久黑屏。
- 修复点播全屏"画面比例"按钮点击无效：此前被写死为 `SCREEN_SCALE_DEFAULT`，永远停在默认比例、无法切换。现在按 默认→16:9→4:3→填充→原始→裁剪 循环切换并保存。
- 修复点播全屏切换到杜比视界/HDR 兼容（MPV）播放器时"切换音轨"始终显示"没有音轨"：全屏音轨逻辑此前只识别系统播放器，现在与小窗一致地同时支持系统播放器和 MPV 兼容播放器，多音轨影片可正常切换。
- 三端（java32、java64、Hisense）共用同一套修复。版本统一为 `0.2.3`（`versionCode 2030`），沿用原签名证书，可覆盖安装 `0.2.2` 及更早的 `0.2.1.x`。

### English

- Fixed the root cause where the local-proxy stream client inherited `ItvClient`'s infinite read timeout: when an origin accepts the connection then stalls mid-body, the proxy's `read()` blocks forever, the existing reopen/retry recovery never runs, and the native player is starved until the app force-kills playback (freeze / "播放超时"). The local-proxy stream now uses a 20s per-read inactivity timeout (bounding stall, not total download), so a wedged connection is abandoned and reopened.
- Extended the same infinite-read-timeout fix to three more paths that also feed the native player directly from a NanoHTTPD worker: HLS/live `ts` segment serving, foreign `go=stream` passthrough, and m3u8 playlist + segment-prefetch fetches. These previously all inherited the infinite read timeout, so a stalled origin caused indefinite freezes on HLS sources after seek/fast-forward, playback that never started, or hangs after a live-playlist refresh. They now share a bounded-read streaming client (keeping connection reuse) so a silent origin is abandoned instead of hanging.
- The outer buffer-stall safety-net now treats sustained native buffering as a liveness signal (bounded by a 180s ceiling), so it no longer kills a healthy player during the proxy's detect-stall/abandon/reopen recovery window; it applies only to the buffering state, and a genuine prepare hang still times out.
- Fixed 64-bit live "audio but no video": when the system player decodes audio but never produces video output, it reports `MEDIA_INFO_VIDEO_NOT_PLAYING` (805). An earlier `0.2.3` attempt changed 805 to "defer to the first-frame watchdog", but while native buffering stayed true the watchdog deferred indefinitely and the channel stayed audio-only with a black screen forever. This restores the proven handling: 805 fails into `onError`, driving the live UI's automatic source-switch / replay recovery (`shouldTreatAsVideoStartupFailure` already excludes transient startup 805 and audio-only track lists, so only genuine audio-without-video reaches here) instead of a permanent black screen.
- Fixed the VOD fullscreen "画面比例" (aspect-ratio) button, which was hardcoded to `SCREEN_SCALE_DEFAULT` and could never reach any other mode. It now cycles 默认 → 16:9 → 4:3 → 填充 → 原始 → 裁剪.
- Fixed the fullscreen audio-track switch for HDR / Dolby Vision playback routed to the compatibility player: `PlayActivity.selectMyAudioTrack` only handled the system player, so multi-audio files on the compat player showed "没有音轨". It now resolves and switches tracks for the compatibility player too, matching the embedded-preview behavior.
- Shipped across all three variants (java32, java64, Hisense). Unified under `0.2.3` (`versionCode 2030`) with the existing signing certificate for in-place updates from `0.2.2` and earlier `0.2.1.x`.

## 0.2.2

### 中文

- 同版本最终热修复修正首帧后停住的根因：当本地代理在缓存边界暂时返回空的 `206` Range 响应或响应体提前结束时，数据源会在可取消的时限内重开同一范围，不再向系统解码器误报 EOF；恢复已经验证的前台读取与后台预读交接，避免每次缺块都取消预读。
- 32 位端把单次预读块限制为 4 MB，同时保留 24 MB 启播目标、32 MB 前向缓存目标和 40 MB 总缓存上限，降低大对象 GC、首帧卡死和长时间界面无响应风险；真实首帧出现后，旧代际准备/缓冲任务不能重新显示详情页加载层。
- 收敛字幕轨道合并、连续 seek、播放器释放和进度落库顺序，修复空样式首页崩溃，并停止写入运行日志与磁盘日志文件；三端同步这些修复且不改变 java64 触控链和 Hisense 包名/ABI 边界。
- 重构系统播放器的启动与预读取流程：打开视频后立即开始读取，使用连续 Range 窗口和后台预取持续维持大缓存；预读取不再作为阻塞播放的门，也不会因自身超时进入错误状态，播放时机只由系统播放器真实的 prepared、缓冲和首帧事件决定。
- 初始历史进度恢复与普通拖动统一交给单一 `SeekCoordinator`：快速连续拖动时新目标立即覆盖旧目标，不再排队播放中间位置；prepared 阶段提交恢复进度后可以立即启动，暂停期间拖动仍保持暂停，避免多层 seek 状态机互相等待。
- 修复 seek 后的进度保存和假播放完成：seek 进行中优先保存最新目标位置，忽略旧位置回灌；对拖动后几秒内出现的厂商播放器错误完成回调直接忽略，不再重复 seek、重建数据源、误跳下一集、显示“最后一集”或黑屏。
- 新增准备/缓冲/拖动时的百分比和实时网速显示；百分比按当前读取窗口重新计算并限制在真实完成前不显示 100%，播放、暂停、完成或详情页小窗稳定后立即移除加载层，修复 0%/99% 假卡住和画面上残留网速的问题。
- 全屏底部菜单新增独立“字幕 开/关”按钮，字幕默认开启；关闭时只取消当前系统字幕、TimedText 或兼容播放器字幕轨道，不销毁字幕视图，重新开启或手动选字幕可以可靠恢复。
- 字幕初始化改为首帧/播放就绪后执行，系统轨道只允许一次补查，并避免逐轨取消后再选择；修复字幕时有时无、重复双层字幕以及轨道查询阻塞主线程的问题。
- 详情页在“播放地址”上方新增“正在播放”视频文件名，长文件名使用无限横向滚动；恢复历史集数、切换集数或线路时，文件名和地址始终跟随当前实际集数。
- 音频直通改为同时检查片源编码和 HDMI / ARC / eARC / 数字输出能力：设备支持的 AC-3、E-AC-3、E-AC-3 JOC、DTS、TrueHD 才直通，不支持的格式交给电视解码后仍由系统音频路由输出到外置设备；不再强制指定可能静音的内置扬声器设备。
- 修复准备、首帧、seek 和重建数据源期间的音频状态：保持媒体音频属性和满幅应用音量，保留已选音轨，并为 java64 缺失音轨信息提供一次受控的数据源恢复。
- 缩短并可取消播放前探测，复用探测到的首段数据，限制内存预热缓存；播放器释放、旧请求回调和全屏布局同步均按代际隔离，减少主线程阻塞、卡顿和掉帧，同时保留现有动画效果。
- 三端共享同一套播放、字幕和性能修复，并保留 java64 触控/手势/焦点链、Hisense 独立包名与 32 位 ABI。正式版本统一为 `0.2.2`（`versionCode 2026`），继续使用原签名，可覆盖安装 `0.2.1` 及 `0.2.1.x` 测试版。

### English

- The final in-version hotfix fixes playback freezing after the first frame. A transient empty `206` range response or prematurely-ended body at a cache boundary is now reopened within a cancellable deadline instead of being reported to the native decoder as EOF. Foreground reads and background prefetch use the previously validated handoff again rather than cancelling read-ahead on every cache miss.
- The 32-bit build now uses 4 MB prefetch chunks while retaining a 24 MB startup target, 32 MB forward target, and 40 MB total cache cap. This reduces large-object GC pressure and UI stalls, while a rendered first frame permanently suppresses stale detail-page loading overlays from older playback generations.
- Subtitle track merging, repeated seek handling, player teardown, and progress persistence were tightened; the empty-style home crash was fixed; runtime and disk log writing were disabled. The same fixes ship across all variants without changing java64 touch behavior or the Hisense package/ABI boundary.
- Rebuilt native-player startup and read-ahead so reads begin immediately while continuous range windows and background prefetch maintain a large forward buffer. Read-ahead no longer gates playback or raises its own timeout error; real prepared, buffering, and first-frame callbacks control playback state.
- Unified initial resume and normal timeline seeks under a single `SeekCoordinator`. A new scrub target immediately supersedes the previous target instead of queueing intermediate positions, prepared playback can start while its resume seek completes, and seeking while paused stays paused.
- Fixed progress persistence and false completion after seeking. The newest in-flight target takes precedence over stale native positions, while spurious vendor completion callbacks shortly after a seek are ignored without another seek or source rebuild.
- Added real buffering percentage plus network speed for prepare, rebuffer, and seek states. Progress is reset per range window, capped below 100 until actually complete, and removed immediately after stable playback, pause, completion, or embedded-preview recovery.
- Added a dedicated fullscreen subtitle on/off control, enabled by default. Disabling subtitles clears only the active native TimedText/subtitle or compatibility-player track and keeps the subtitle view reusable.
- Deferred subtitle discovery until the first frame or playback-ready state, limited native track discovery to one retry, and removed deselect-every-track behavior to prevent missing, duplicated, or main-thread-blocking subtitle initialization.
- Added a marquee “Now playing” filename above the playback URL on the detail page, kept in sync with restored history, episode changes, and source changes.
- Passthrough now checks both stream encoding and HDMI / ARC / eARC / digital-output capability. Supported AC-3, E-AC-3, E-AC-3 JOC, DTS, and TrueHD formats can pass through; unsupported formats are decoded while Android keeps routing audio to the active external output.
- Stabilized media audio attributes, app volume, selected audio tracks, and the prepare/first-frame/seek/source-rebuild lifecycle, including one controlled missing-audio-track recovery for java64.
- Made preflight probes shorter and cancellable, reused warmed probe bytes, bounded memory warmup caches, and isolated stale callbacks/layout sync by playback generation to reduce main-thread stalls without reducing animation effects.
- Shipped the same playback, subtitle, and performance core across all three variants while preserving java64 touch/gesture/focus behavior and the Hisense package/ABI boundary. All builds use `0.2.2` (`versionCode 2026`) with the existing signing certificate for in-place updates.

## 0.2.1

### 中文

- 修复“文采”等 HLS 视频源在 32 位电视系统播放器上出现黑屏有声音、假首帧、一直准备播放、误报播放出错的问题。
- HLS 空轨道/未知轨道现在按视频源处理，等待真实视频输出目标和系统首帧回调，不再提前伪造渲染开始。
- 播放链路统一收紧为 `SurfaceView` + 硬解优先，删除软解兜底；兼容播放器硬解启动失败时直接上报真实错误，不再在系统/兼容播放器之间来回切换。
- 对不支持硬解的 `H.264 High10` 片源，直接提示“此格式不支持硬件解码（H.264 High10）”。
- 降低 HLS 预取、Range 数据源缓存和运行日志压力，减少低端电视上的空转、卡顿和播放页启动等待，并为页面进入、返回和退出补充轻量级 Apple TV / iOS 风格动画。
- 三端统一版本为 `0.2.1`，继续支持从 `0.1.9.1` / `0.2.0` 覆盖安装。

### English

- Fixed 32-bit TV system-player HLS cases such as Wen Cai where playback could fall into black-screen-with-audio, fake first-frame success, endless prepare, or false playback errors.
- Empty or unknown HLS track lists now stay on the video path and wait for a real output target plus the system first-frame callback instead of faking render start.
- Tightened playback to `SurfaceView` and hardware decode only, removed software-decode fallback, and now surface compatibility-player hardware startup failures directly instead of bouncing between players.
- Unsupported `H.264 High10` streams now fail explicitly with a hardware-decode-not-supported message.
- Reduced HLS prefetch, range-source cache, and runtime-log pressure to avoid low-end TV stalls and slow playback-page startup, and added lightweight Apple TV / iOS-style transitions for page entry, back, and exit.
- Unified all three deliverables under version `0.2.1`, preserving in-place updates from `0.1.9.1` / `0.2.0`.

## 0.2.0

### 中文

- 修复 32 位 TV 系统播放器在 HDR/DV、本地代理 MKV 等场景下因 safe-pcm 音频属性导致的黑屏有声音、播放失败或播放出错风险。
- 网络直连播放保留外部 `User-Agent`、`Referer`、`Origin`、`Cookie` 等请求头，减少需要鉴权/防盗链的视频源失败。
- Surface/Display 销毁或重建时不再把非致命 detach 异常当成播放错误，降低切屏、全屏切换、Surface 重建时的误报错。
- 三端统一版本为 `0.2.0`，并用仓库内 `_runtime` 本地环境构建。

### English

- Fixed 32-bit TV system-player risk where HDR/DV or local-proxy MKV playback could hit black-screen-with-audio, playback failure, or player errors from the old safe-pcm audio attributes.
- Preserved external `User-Agent`, `Referer`, `Origin`, and `Cookie` headers for direct network playback to reduce failures on protected video URLs.
- Treated Surface/Display detach failures during surface teardown or rebuild as non-fatal, reducing false playback errors during fullscreen or surface transitions.
- Unified all three deliverables under version `0.2.0` and built them with the repo-local `_runtime` environment.

## 0.1.3

### 中文

- 修正 `java64` 非电视设备的系统播放器渲染层：系统硬解默认改走 `TextureView`，避免 `SurfaceView` 覆盖触控层导致全屏无法单击、菜单无法呼出或手势失效。
- 为 `PlayActivity` 增加全屏触控顶层分发兜底，并补齐 `BaseController` 的 `OnDoubleTapListener` 注册，收紧 64 位手机 / 平板全屏触控链路。
- 收紧 32 位杜比视界路由：真实支持原生 DV 的设备不再被本地代理 MKV 预探测误降级；不支持原生 DV 但支持 HDR10 的设备，对双层 / HDR10 基础层 DV 优先走系统硬解 HDR10 基础层，降低灰屏风险。
- 保留真实支持原生杜比视界的 64 位设备优先走系统链路，避免本地代理 MKV / DV 在预探测不完整时被误降级到兼容映射链。
- 补充系统播放器音轨选择与运行日志，以及 MPV 在 64 位触屏设备上的音频安全模式，继续收敛“有画面没声音 / 音轨未正确选中”的问题。
- 统一三套 Android 包的发布版本为 `0.1.3`：`java32`、`java64`、`hisense32`。

### English

- Fixed the `java64` non-TV system-player render path by preferring `TextureView`, preventing `SurfaceView` from swallowing fullscreen taps, menu gestures, and touch interaction.
- Added activity-level fullscreen touch dispatch in `PlayActivity` and completed `OnDoubleTapListener` registration in `BaseController` to stabilize fullscreen controls on 64-bit phones and tablets.
- Tightened the 32-bit Dolby Vision route: true native-DV devices are no longer downgraded by incomplete local-proxy MKV probes, and HDR-capable non-native-DV devices now prefer the system-player HDR10 base layer for dual-layer / base-layer DV streams to reduce gray-screen cases.
- Kept true native-Dolby-Vision 64-bit devices on the system playback path so local-proxy MKV / DV streams are not downgraded to the compatibility mapping chain too aggressively.
- Added stronger system-player audio-track selection/logging and an MPV audio safe-mode branch for 64-bit touch devices to further reduce silent-playback edge cases.
- Unified the three Android deliverables under release `0.1.3`: `java32`, `java64`, and `hisense32`.

## 0.1.1

### 中文

- 修复 `PlayActivity` 与 `PlayFragment` 的 `sourceKey / progressKey` 不一致问题，减少切源后 `key=null`、重播和进度恢复错误。
- 为本地 `proxy/play` MKV / HDR / DV 预探测补上更积极的字节级快速探测，降低探测超时后错误降级到 SDR 路径的概率。
- 收紧 Dolby Vision 本地代理识别条件，避免普通本地代理 MKV 被误判成原生 DV 路由。
- 补齐 `PlayActivity` 的 WebView / m3u8 代际隔离，避免旧回调在切源或重进播放页后回灌到新的播放请求。
- 重新构建并整理三套 Android 包：`java32`、`java64`、`hisense32`。

### English

- Fixed `sourceKey / progressKey` drift between `PlayActivity` and `PlayFragment`, reducing `key=null`, replay, and resume mismatches after source switching.
- Added a stronger byte-level fast probe for local `proxy/play` MKV / HDR / DV streams so timeout cases are less likely to fall back to an SDR route.
- Tightened Dolby Vision detection for local proxy playback to reduce false native-DV routing on plain MKV streams.
- Added generation-safe WebView and m3u8 callback isolation in `PlayActivity` so stale parse callbacks cannot overwrite a newer playback request.
- Rebuilt and packaged the three Android variants: `java32`, `java64`, and `hisense32`.

## 0.1

### 中文

- 整理为三个独立构建：`java32`、`java64`、`hisense`
- 版本号统一为 `0.1`
- 仓库首页改为中英文说明
- 增加适合公开仓库的基础 Android 构建工作流
- 播放架构保留系统播放器优先，并补充 MKV / Dolby Vision 的兼容链路

### English

- Consolidated into three build variants: `java32`, `java64`, and `hisense`
- Unified project version to `0.1`
- Reworked the repository front page with Chinese and English documentation
- Added a public-repo friendly Android build workflow
- Preserved the native system-player-first architecture and the MKV / Dolby Vision compatibility path


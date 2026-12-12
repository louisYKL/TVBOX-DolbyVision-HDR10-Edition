# TVBox 0.3.12

`versionName 0.3.12` · `versionCode 30012`

## 中文

- 修复 HLS、DASH 和 SmoothStreaming 音视频分片共用单文件 Range 会话的问题。自适应播放使用独立 HTTP 数据源，避免音频、视频和密钥请求互相取消。普通点播和 WebDAV 保留连续 Range 缓存。
- HLS 预取队列限制为 12 个待执行任务，取消时同步取消实际网络 Call。前台需要同一分片时先等待既有预取，超时则关闭旧连接后恢复请求。播放列表刷新保留有效任务，清理已移除任务。密钥、初始化映射和 BYTERANGE 资源避开整段预取。
- HLS 响应头恢复使用 12 秒预算。Range 打开和短响应恢复使用 30 秒重试预算，前台和预取另有限定次数。已发出的连接仍受连接和读取超时控制，健康且持续传输的响应可继续下载。
- 停止、退出和切换视频时先取消旧 Range 加载，再释放播放器与渲染资源，避免单独解绑画面时等待阻塞加载。待执行的旧播放重试会被取消。
- PCM 8/16/24/32 位和浮点下混新增 C++ 批量路径，每个解码缓冲区调用一次 JNI，保留原有混音系数、舍入和 Java 回退。现有双声道 PCM16 直接通过。
- 音轨选择允许多声道解码输入，继续使用 FFmpeg 优先、系统格式回退和 16 位立体声输出。有音轨但未选中可播放音轨时记录一次错误，卡顿快照补充当前音频格式、缓存续填开关和进程缓存占用。
- 保持 96 MiB 连续启播缓冲。32 位和低堆设备的原始缓存预算最高 192 MiB，高堆 64 位设备继续按现有策略使用更大的预算。三端共用代码，最低 Android 10，沿用原签名。

播放器和三端应用共 872 项单测，其中 871 项通过、1 项因 JVM 未加载 Android 原生库而跳过，覆盖真实 Socket 的响应头超时与慢响应体、预取取消。C++ 与 Java 的 245760 个 PCM 输出样本比较通过。三端正式包已核对版本、ABI、原签名、原生符号和 SHA-256。

已连接电视读取内部错误日志和音频状态，当前音轨菜单标注为 DDP 5.1。当前无声片段在新版上的实机播放尚未验证，音轨菜单标注不足以确定其实际解码失败原因。下载速度提升幅度和长时间连续播放也需要新版实测。

## English

- Give HLS, DASH, and SmoothStreaming independent HTTP sources so audio, video, and key requests cannot replace or cancel a shared single-file Range session. Progressive VOD and WebDAV retain the contiguous Range cache.
- Bound the HLS prefetch queue to 12 pending tasks and cancel the actual network Call with its task. Foreground requests wait for existing prefetch, then cancel the old connection on timeout before recovery. Playlist refreshes preserve valid tasks and remove obsolete work. Keys, initialization maps, and BYTERANGE resources bypass whole-segment prefetch.
- Apply a 12-second HLS header-recovery budget and a 30-second Range open/short-body retry budget with separate foreground and prefetch attempt limits. An active connection remains subject to connect/read timeouts, while healthy continuous bodies can continue downloading.
- Cancel old Range loading before player and surface teardown on stop, exit, and source switches. Remove pending retries from the old session to prevent delayed playback restarts.
- Add batch C++ downmixing for PCM 8/16/24/32-bit and float input, using one JNI call per decoder buffer with the existing matrix, rounding, and Java fallback. Existing stereo PCM16 passes through directly.
- Accept multichannel decoder input, retaining FFmpeg preference, platform format fallback, and 16-bit stereo output. Report unselected audio tracks once and include the selected audio format, refill state, and process cache ownership in stall diagnostics.
- Retain the 96 MiB contiguous startup target, the maximum 192 MiB raw-cache budget for 32-bit/low-heap devices, and existing larger budgets on high-heap 64-bit devices. All variants share these changes, require Android 10 or later, and keep the existing certificate.

Across the player and three application variants, 871 of 872 unit tests passed and one was skipped because the JVM did not load the Android native library. Coverage includes real socket header-timeout and slow-body cases and prefetch cancellation. All 245760 native PCM output comparisons against Java passed. All three release APKs passed version, ABI, certificate, native-symbol, and SHA-256 checks.

The TV's internal errors and audio state were inspected, and its audio menu labels the current track DDP 5.1. Playback of the reported silent segment on this version remains unverified, and that label alone does not establish its decoder failure cause. Throughput gains and sustained real-device playback also require validation with this version.

| 安装包 / Package | ABI |
| --- | --- |
| `TVBox_v0.3.12_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.12_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.12_hisense32.apk` | `armeabi-v7a` |

# TVBox 0.3.13

`versionName 0.3.13` · `versionCode 30013`

## 中文

- 视频解码路径按实际视频轨和 DV 配置决定。弱 Dolby Vision 文本提示需有有效 profile 才能改变普通 HEVC/AVC 的路由，视频渲染器的能力判断限于视频轨，避免误占音频和字幕轨道。
- 支持原生杜比视界的解码和输出路径按真实 profile、level 与设备能力选择。有兼容层的视频在兼容路径过滤 RPU/EL，增加 C++ 直接缓冲区原地处理，保留 Java 回退。过滤前校验 Annex-B 或 2/4 字节长度前缀，保留无法完整校验的数据与加密数据。
- Range 响应体传输中断时保留已读字节，从断点请求剩余范围。续传校验状态码、范围、总长度、响应长度、编码与 ETag/Last-Modified，确保已提交缓存属于同一资源。任务取消时释放在途缓冲。
- HLS 连续分片复用小型 HTTP/1.1 连接池，减少 TCP/TLS 重建。缓存前核对分片响应长度，使用分段存储限制读取期间的临时内存。
- 未知文件长度且缓存已满时，后台续填等待后续读取释放空间，修复填充任务不断结束并重新提交的空转。暂停时停止字幕时钟和首帧轮询，恢复播放时继续更新。
- TV32 保留有界头部和 Tracks 探测，正式播放通过实际解封装轨道完成音视频与 HDR 路由，减少启动前对同一代理的重复探测。
- 视频轨存在却未选中时记录一次错误，卡顿快照补充视频 MIME、codec、分辨率、首帧和解码器初始化状态。内部日志继续采用有界错误记录。
- 点播与 WebDAV 保留 96 MiB 连续启播目标和按设备内存确定的缓存预算，32 位与低堆设备上限为 192 MiB。三端共用修复，最低 Android 10，沿用既有正式签名。

本地播放器与三端应用共 892 项单测，891 项通过，1 项因 JVM 无 Android 原生库而跳过。C++ HEVC 过滤回归与 10000 组随机输入检查通过。三端 Release 构建通过，发布前核对 APK 版本、ABI、正式签名、原生 JNI 符号和 SHA-256。

电视测试反馈确认此前无声的视频已有声音，原先加载卡住的视频能够播放，另一个视频仍出现有声音无画面。保存的日志存在 Range 短响应和 Surface 解绑超时，但没有足够信息把最后一次黑屏唯一归因到具体解码器。本版针对代码中可确认的轨道判断与过滤问题完成修复，电视已关闭，最终黑屏、长暂停、HDR 输出和速度表现仍需新版真机验证。

## English

- Select decoder routes from actual video tracks and DV configuration. Weak Dolby Vision text hints require a valid profile before changing ordinary HEVC/AVC routing. Video-renderer capability checks stay within video tracks so audio and subtitle groups retain their proper renderers.
- Select native Dolby Vision decoding and output using actual profile, level, and device capabilities. Compatible-base playback filters RPU/EL using C++ in-place direct-buffer processing with Java fallback. Validate Annex-B or 2/4-byte length framing before rewriting samples, preserving unverifiable and encrypted inputs.
- Preserve downloaded bytes when a Range body fails and request the remaining suffix. Validate status, offsets, total size, body length, encoding, and ETag/Last-Modified before committing recovered data. Cancellation releases uncommitted storage.
- Reuse a small HTTP/1.1 pool across adjacent HLS segments to reduce TCP/TLS setup. Check complete response lengths before caching and use segmented temporary storage.
- Park refill work when an unknown-length source fills its cache, fixing repeated task exit and resubmission. Stop subtitle-clock and first-frame polling while paused and resume updates with playback.
- Keep bounded TV32 header and Tracks probes, then finalize audio/video and HDR routing from the actual playback extractor. Remove duplicate preflight extraction against the same proxy.
- Report a present but unselected video track once. Stall snapshots include video MIME, codec, resolution, first-frame state, and decoder initialization. Internal error logging remains bounded.
- Retain the 96 MiB contiguous startup target and device-based cache budgets, including the 192 MiB maximum for 32-bit and low-heap devices. All variants share the fixes, require Android 10 or later, and retain the existing release certificate.

Across the player and three application variants, 891 of 892 unit tests passed and one was skipped because the JVM lacked the Android native library. Native HEVC regression checks and 10000 randomized inputs passed. All three Release builds passed. APK version, ABI, release signature, native JNI symbols, and SHA-256 are checked before publication.

The TV test confirmed restored audio for the previously silent video and playback for a previously stalled video. Another video still produced audio with a black picture. Saved logs include short Range responses and a surface-detach timeout, but do not uniquely identify the decoder responsible for the final black-screen session. This release fixes reproducible code defects in track classification and filtering. The TV was switched off before final validation of black-screen behavior, prolonged pause, HDR output, and throughput.

| 安装包 / Package | ABI |
| --- | --- |
| `TVBox_v0.3.13_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.13_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.13_hisense32.apk` | `armeabi-v7a` |

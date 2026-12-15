# TVBox 0.3.14

`versionName 0.3.14` · `versionCode 30014`

## 中文

### Native 缓存与样本队列

- ExoPlayer 2.19.1 的 Allocation、DefaultAllocator 和 SampleDataQueue 使用有界 Native 数据存储。64 KiB 样本块复用一个 96 MiB 虚拟地址池，按写入提交物理页面，裁剪时归还页面，最后一个所有者释放时解除映射。现有 LoadControl 继续约束实际样本量。
- Range 数据保留 mmap 与直接缓冲区存储。JNI 接口传递直接缓冲区与句柄，Java 分片回退处理原生库不可用或分配失败的情况。Range 准入继续执行设备内存预算、低堆 96 MiB 余量和断点续传校验。
- Android MediaDataSource 与 ExoPlayer DataReader 的既有接口要求数组。MediaDataSource 在 Java 边界复制读出数据，DataReader 使用每轨复用的 32 KiB 临时缓冲写入 Native 样本块。实际路径仍包含这些接口复制。
- Native 内存有显式上限，同时消耗进程地址空间和设备 RAM。32 位地址空间、系统内存压力及解码器资源仍会约束可用容量。

### NEON 音频与 HEVC 过滤

- armeabi-v7a 构建显式启用 `-mfpu=neon`。PCM16 5.1/7.1 每批处理四帧，保持原中心、低频和环绕混音权重、舍入与饱和输出。其他编码、尾部帧与未对齐输入继续使用既有路径。
- HEVC 起始码扫描通过 NEON 跳过不含零字节的 16 字节窗口。Annex-B 与长度前缀校验完成后，在原样本指针上压缩兼容层数据，循环内无需动态分配。加密样本和无法验证的帧格式继续使用原有处理规则，Native 调用失败时执行 Java 回退。

### Native 字幕解析

- ASS/SSA 源文本、样式和时间轴进入单个有界 Arena，解析与查找复用缓冲。按当前播放时间生成字幕对象，支持 UTF-8、样式、Timer、重叠区间查找、Seek 和字幕延迟。切换、过期加载结果与播放器复位会释放 Arena。
- 每份 ASS/SSA 输入最多 8 MiB，Arena 最多 48 MiB，最多 100000 条时间轴记录与 2048 个样式。超出范围或 Native 路径不可用时调用原 Java 解析器。
- PGS 编码 RLE 数据使用每解码器复用的 8 MiB Native 缓冲，直接解码到最终 Android Bitmap，处理透明度、预乘 RGBA、行跨度与非法游程。回退路径保留有界 Java RLE 解码，解码线程退出后再释放 Native 缓冲。
- ASS/SSA 继续使用现有文本与样式渲染能力。完整 libass 动画、矢量绘制和全部特效的渲染仍超出当前实现范围。

## English

### Native cache and sample storage

- ExoPlayer 2.19.1 Allocation, DefaultAllocator, and SampleDataQueue use bounded native payload storage. Reusable 64 KiB sample blocks share a 96 MiB virtual mapping. Writes commit physical pages, trimming discards pages, and releasing the final owner unmaps the reservation. Existing LoadControl limits still bound actual sample storage.
- Range payloads retain mmap/direct-buffer storage. JNI passes direct buffers and handles. Java storage remains available when the native library or allocation is unavailable. Range admission retains device budgets, the 96 MiB low-heap reserve, and validated HTTP continuation.
- Android MediaDataSource and ExoPlayer DataReader require arrays in their existing APIs. MediaDataSource copies at its Java boundary. DataReader uses one reusable 32 KiB bridge per track to fill native sample blocks. These API-boundary copies remain part of the actual pipeline.
- Explicit limits bound native allocations. Native memory consumes process address space and device RAM, so 32-bit address space, system pressure, and decoder resources still constrain capacity.

### NEON audio and HEVC filtering

- Explicitly enable `-mfpu=neon` for armeabi-v7a. Process four PCM16 5.1/7.1 frames per batch while retaining the existing channel weights, rounding, and saturation. Other encodings, tail frames, and unaligned buffers use the existing paths.
- Use NEON to skip 16-byte HEVC scan windows containing no zero bytes. Validate Annex-B or length framing before in-place compatible-base compaction, with no allocation inside the filter loop. Preserve encrypted/unverifiable-input handling and Java fallback.

### Native subtitle parsing

- Keep ASS/SSA source text, styles, and the timeline in a bounded arena. Reuse parsing/lookup buffers and materialize cues for the current playback time. Support UTF-8, styles, Timer, overlapping interval lookup, seeking, and subtitle delay. Subtitle replacement, stale load results, and player reset release the arena.
- Bound each input to 8 MiB, its arena to 48 MiB, its timeline to 100000 records, and styles to 2048. Unsupported input, arena limits, or unavailable native support use the existing Java parser.
- Reuse an 8 MiB native encoded-RLE buffer per PGS decoder. Decode into the final Android Bitmap, validating runs and handling transparency, premultiplied RGBA, and row stride. Keep bounded Java RLE fallback and release native storage after the decoder thread exits.
- ASS/SSA uses the existing text/style renderer. Full libass animation, vector drawing, and complete effects rendering remain outside the current implementation.

## 修改文件 / Changed files

Paths below are relative to the repository root.

| 模块 / Module | 文件 / Files |
| --- | --- |
| 缓存 / Cache | `player/src/main/cpp/native_range_cache.cpp`, `player/src/main/java/xyz/doikki/videoplayer/player/NativeRangeBuffer.java` |
| 样本 / Samples | `player/src/main/java/com/google/android/exoplayer2/upstream/Allocation.java`, `player/src/main/java/com/google/android/exoplayer2/upstream/DefaultAllocator.java`, `player/src/main/java/com/google/android/exoplayer2/source/SampleDataQueue.java` |
| NEON | `player/src/main/cpp/pcm16_neon.h`, `player/src/main/cpp/native_pcm_audio.cpp`, `player/src/main/cpp/hevc_base_filter.h`, `player/src/main/cpp/CMakeLists.txt` |
| ASS/SSA | `player/src/main/cpp/ass_track.h`, `player/src/main/cpp/native_ass_track.cpp`, `player/src/main/java/xyz/doikki/videoplayer/player/NativeAssTrack.java` |
| PGS | `player/src/main/cpp/pgs_rle.h`, `player/src/main/cpp/native_pgs_bitmap.cpp`, `player/src/main/java/xyz/doikki/videoplayer/player/NativePgsBitmap.java`, `player/src/main/java/com/google/android/exoplayer2/text/pgs/PgsDecoder.java` |
| 字幕接入 / Subtitle integration | `app/src/main/java/com/github/tvbox/osc/subtitle/NativeAssSubtitleList.java`, `SubtitleLoader.java`, `SubtitleLoadSuccessResult.java`, `SubtitleFinder.java`, `DefaultSubtitleEngine.java` in the same subtitle directory |
| 构建 / Build | `build.gradle`, `player/build.gradle`, `app/build.gradle`, `build-local.ps1`, `.github/workflows/android-build.yml` |
| 回归 / Regression | `player/src/test/cpp/pcm16_neon_test.cpp`, `hevc_base_filter_test.cpp`, `subtitle_native_test.cpp` in the same C++ test directory, `player/src/test/java/com/google/android/exoplayer2/upstream/NativeAllocationTest.java`, `player/src/test/java/com/google/android/exoplayer2/source/NativeSampleQueueTest.java`, `player/src/test/java/xyz/doikki/videoplayer/player/NativePgsBitmapTest.java`, `app/src/test/java/com/github/tvbox/osc/subtitle/NativeAssSubtitleListTest.java` |

## 安装包 / Packages

| 安装包 / Package | ABI |
| --- | --- |
| `TVBox_v0.3.14_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.14_java64.apk` | `arm64-v8a` |

最低 Android 10（API 29），沿用既有正式签名。Java32 与 Java64 共享 Native 实现和 Java 回退，本版只发布这两个版本。

Minimum Android 10 (API 29), with the existing release certificate. This release provides Java32 and Java64, sharing native implementations and Java fallbacks.

## 验证 / Validation

- 主机 JNI 回归共 666 项全部通过，包括 player 的 188 项及 Java32、Java64 各 239 项。禁用主机 JNI 库的降级回归通过 658 项，8 项依赖 Native 的用例跳过，失败与错误均为零。
- C++ 主机测试覆盖 10000 组 HEVC 随机输入与扫描边界、PCM16 混音权重及舍入/饱和/尾部对照、20000 组字幕非法输入和 1000 次字幕创建/释放。地址与未定义行为检测通过。NEON 对照通过 SIMDe 执行。
- Java32 与 Java64 Release APK 已检查版本 0.3.14 / 30014、最低 API 29、独立目标 ABI、非调试构建、既有正式证书、APK v2 签名、FFmpeg 音频库、全部新增 JNI 导出、替换类唯一性及新 Native 库的 16 KiB ELF LOAD 对齐。各安装包的 SHA-256 见 `SHA256SUMS.txt`。
- 当前验证包含主机构建、回归与打包检查。A53 电视上的吞吐量、CPU、GC、峰值内存和连续播放表现，以及 Android 10 至 17 各版本的实机兼容性，仍待设备验证。

- All 666 host-JNI regression tests pass, comprising 188 player tests and 239 tests for each Java32 and Java64 app variant. Without the host JNI library, 658 fallback-path tests pass and 8 native-dependent tests skip, with zero failures or errors.
- Host C++ tests cover 10000 randomized HEVC inputs and scan boundaries, PCM16 mixing weights/rounding/saturation/tail comparisons, 20000 malformed subtitle inputs, and 1000 subtitle create/release cycles. Address and undefined-behavior checks pass. SIMDe executes the NEON comparison tests.
- Java32 and Java64 release APK checks cover version 0.3.14 / 30014, minimum API 29, each target ABI, non-debuggable builds, the existing certificate, APK v2 signatures, bundled FFmpeg audio, all new JNI exports, unique patched classes, and 16 KiB ELF LOAD alignment for the updated native library. Package SHA-256 values are in `SHA256SUMS.txt`.
- Validation currently covers host builds, regressions, and package checks. Throughput, CPU use, GC behavior, peak memory, and continuous playback on the A53 TV, together with device compatibility across Android 10 through 17, still require device validation.

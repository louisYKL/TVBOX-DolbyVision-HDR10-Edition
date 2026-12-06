# TVBox 0.3.8

`versionName 0.3.8` · `versionCode 30008`

## 中文

### 缓冲与性能

- 系统播放器首个 Range 播放窗口由前台读取连续填充，达到启播门槛后才开启一个有界的后台续填任务，避免 Exo 加载器和预取线程互相争抢网络连接。
- Seek、重新缓冲和切换视频会停止旧续填任务并从新的播放锚点建立连续窗口，避免重复下载、错误释放和播放几秒后反复卡顿。
- 进度显示以已提交的连续缓存为准，并等待播放器进入 `READY` 后才完成启播状态，避免进度到 `100%`、速度归零但画面没有开始。
- 播放器释放和重置时取消渲染启动轮询，减少旧页面回调、CPU 占用和资源泄漏。

### 验证范围

- `:player:test` 通过，包括 Range 会话、启动窗口、并发预取、Seek 和缓存生命周期测试。
- `:app:testNormalDebugUnitTest`、`:app:testJava64DebugUnitTest`、`:app:testHisenseDebugUnitTest` 通过。
- 三端 Release 包使用仓库内既有签名，版本、ABI、非 debuggable 和 SHA-256 发布前复核。

### 发布包

| 文件 | ABI |
| --- | --- |
| `TVBox_v0.3.8_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.8_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.8_hisense32.apk` | `armeabi-v7a` |

## English

### Buffering and performance

- The system player's first Range runway is filled sequentially by the foreground read. A single bounded refill lane starts only after the startup gate is committed, preventing Exo's loader and prefetch from competing for the same connection.
- Seek, rebuffer, and source switches stop stale refill work and rebuild a contiguous window from the new playback anchor. This avoids duplicate downloads, incorrect eviction, and repeated stalls after a few seconds of playback.
- Progress is based on committed contiguous bytes and only completes after the player reaches `READY`, so a zero-speed `100%` overlay cannot remain before video starts.
- Rendering-start polling is cancelled during player release and reset, reducing stale callbacks, CPU work, and leaked page resources.

### Validation

- `:player:test` passed, including Range session, startup gate, concurrent prefetch, seek, and cache lifecycle tests.
- `:app:testNormalDebugUnitTest`, `:app:testJava64DebugUnitTest`, and `:app:testHisenseDebugUnitTest` passed.
- All three release packages use the existing repository signing certificate; version, ABI, non-debuggable state, and SHA-256 are checked before publication.

### Packages

| File | ABI |
| --- | --- |
| `TVBox_v0.3.8_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.8_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.8_hisense32.apk` | `armeabi-v7a` |

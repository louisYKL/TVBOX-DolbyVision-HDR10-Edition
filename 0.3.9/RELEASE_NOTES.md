# TVBox 0.3.9

`versionName 0.3.9` · `versionCode 30009`

## 中文

### 播放中途卡住修复

- 修复真实重缓冲时后台续填通道被关闭、随后 `scheduleFillAheadLocked()` 因通道关闭直接返回的状态机缺陷。
- 重缓冲现在保留有效的连续缓存；如果当前续填任务仍在请求下一段则继续使用，否则自动重新安排一个有界的连续 Range 请求。
- 播放器不再依赖下一次前台读取或重新打开视频来恢复速度和进度，避免播放一段时间后像断网一样永久卡住。
- 现有 Seek、切换视频和释放路径仍会取消旧任务，防止旧源与新源竞争。

### 验证

- `:player:test` 通过，包含重缓冲恢复、并发预取、启动窗口、Seek 和缓存生命周期测试。
- 三端 Release 构建前复核版本、ABI、`debuggable=false` 和既有签名。

### 发布包

| 文件 | ABI |
| --- | --- |
| `TVBox_v0.3.9_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.9_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.9_hisense32.apk` | `armeabi-v7a` |

## English

### Mid-playback stall fix

- Fix the state-machine defect where a real rebuffer disabled the refill lane and `scheduleFillAheadLocked()` immediately returned because the lane was disabled.
- Rebuffering now preserves valid contiguous data; if the current refill request is already fetching the next window it is retained, otherwise one bounded contiguous Range request is scheduled automatically.
- Playback no longer depends on another foreground read or reopening the video to restore speed and progress after a mid-playback stall.
- Existing seek, source-switch, and release paths continue to cancel stale work so old and new sources cannot compete.

### Validation

- `:player:test` passed, including rebuffer recovery, concurrent prefetch, startup gate, seek, and cache lifecycle coverage.
- Version, ABI, `debuggable=false`, and the existing signing certificate are checked before the three release builds.

### Packages

| File | ABI |
| --- | --- |
| `TVBox_v0.3.9_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.9_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.9_hisense32.apk` | `armeabi-v7a` |

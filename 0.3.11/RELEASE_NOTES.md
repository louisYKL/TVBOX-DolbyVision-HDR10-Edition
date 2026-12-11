# TVBox 0.3.11

`versionName 0.3.11` · `versionCode 30011`

## 中文

- 对 `.mp3`、`.iso` 等可能与实际内容不一致的后缀，不再让服务器的 `audio/*` 或 ISO 类型响应提前锁定单一音频/镜像路由。代理返回通用媒体类型，ExoPlayer 继续按实际字节依次嗅探 MP4、Matroska、TS、MP3 等容器。
- 系统播放器在 FFmpeg 扩展可用时优先使用 FFmpeg 处理压缩音频，系统 MediaCodec 作为不支持格式的回退。禁用编码直通，避免电视错误声明 DTS/TrueHD 能力却输出无声。
- 音频输出能力声明允许解码器输入多声道 PCM，`StereoPcmAudioProcessor` 支持 PCM 8/16/24/32 位和浮点输入，并在 AudioTrack 前下混到 16 位双声道。
- 继续保留 C++ Range 缓存与 Java 播放生命周期的边界；三端最低 Android 版本为 API 29。

这项修改能处理“文件后缀错误但容器本身是 ExoPlayer 支持格式”的情况。原始 DVD/Blu-ray ISO 光盘镜像不是 ExoPlayer 支持的媒体容器，仍需要专门的 ISO/UDF/AV视频解复用器；软件不能仅靠后缀把它转换成可播放的视频。设备没有对应视频硬件解码器的专有编码也不会因音频改动而获得新的视频解码能力。

验证：应用定向单测 229 项通过，播放器 Debug/Release/ReleaseSimon 测试通过；三端实机音频格式覆盖仍需要在电视和手机上播放 DTS、TrueHD、EAC3、AAC、MP3 及伪装后缀样本确认。

## English

- URLs ending in `.mp3` or `.iso` are no longer allowed to select a single audio or image route merely because the server reports `audio/*` or an ISO type. The proxy returns an ambiguous media type and ExoPlayer sniffs the actual bytes across MP4, Matroska, TS, MP3, and other supported extractors.
- When the bundled FFmpeg extension is available, the system player prefers it for compressed audio and keeps MediaCodec as the fallback for formats it does not support. Encoded passthrough remains disabled so incorrect DTS/TrueHD capability reports cannot produce silent output.
- The audio capability declaration accepts multichannel decoder PCM. `StereoPcmAudioProcessor` handles PCM 8/16/24/32-bit and float input, then downmixes to 16-bit stereo before AudioTrack.
- The C++ Range cache and Java playback lifecycle boundary remains in place; all three variants require API 29 or later.

This covers a misleading filename when the underlying container is supported by ExoPlayer. A raw DVD/Blu-ray ISO image is not an ExoPlayer media container and still requires a dedicated ISO/UDF/video demuxer. A device-specific video codec that the hardware does not expose cannot be added by the audio changes.

Validation: 229 application unit tests passed, along with player Debug/Release/ReleaseSimon tests. Real-device coverage for DTS, TrueHD, EAC3, AAC, MP3, and misleading suffix samples still needs to be exercised on the target TV and phone.

| 安装包 / Package | ABI |
| --- | --- |
| `TVBox_v0.3.11_java32.apk` | `armeabi-v7a` |
| `TVBox_v0.3.11_java64.apk` | `arm64-v8a` |
| `TVBox_v0.3.11_hisense32.apk` | `armeabi-v7a` |

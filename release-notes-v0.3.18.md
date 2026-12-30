# TVBox Rust v0.3.18

## 版本内容

- 完成 NativeActivity、设置、播放会话、直播 EPG、WebDAV、字幕、推送和脚本兼容层的 Rust 主路径整合。
- 播放设置接入 MediaCodec 裁剪/填充模式，并支持播放结果指定音视频轨道。
- 旧 Room/Hawk 状态迁移保留播放线路、播放位置、备注、播放器配置和倒序字段。
- 快速搜索、多线路、详情预览和本地管理代理设置由运行时实际消费。
- Python `requests.Response` 兼容层增加大小写不敏感响应头、有界分块读取、布尔状态和关闭语义。

## 构建校验

- `cargo test --offline --locked --workspace` 通过。
- ARM32 和 ARM64 Rust release 检查通过。
- APK 签名、16 KiB ELF 对齐、NativeActivity 导出、零 DEX 和 ABI 库清单校验通过。
- 安装包由 `build-local.ps1 -SkipTests` 生成，依赖和缓存位于 `E:\tools` 与 `E:\tools\toolscache`。

## 安装包

- `TVBox_v0.3.18_arm32.apk`
- `TVBox_v0.3.18_arm64.apk`

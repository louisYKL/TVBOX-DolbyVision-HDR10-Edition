# TVBox 0.3.17

## Rust 重构交付

0.3.17 是当前 Rust 应用实现的交付版本。应用入口、页面状态、网络与脚本宿主、播放会话、直播、WebDAV、本地管理、字幕、历史/收藏、备份恢复和旧 Room/Hawk 数据导入均由 Rust 路径负责。

本轮收尾包含以下功能修复和优化。

- 旧 Room `localLive`、`localSource` 辅助表在启动时恢复直播和订阅地址。
- 直播分组、频道反序、跨组换台、时间/网速 HUD、连接超时和播放器选择在直播页可直接切换并持久化。
- HLS、DASH 和 RTSP 播放地址从 NativeActivity 正常路由到 FFmpeg 解复用，普通 HTTP 文件继续使用有界 Range 路径。
- RTMPS、SRT、UDP、TCP、RTP 和 RTSPS 直播传输同样路由到 FFmpeg，播放器控制、音轨/字幕轨选择和有限时移状态由 Rust 会话管理。
- 搜索热词与历史查询去重，分类筛选提供清除入口，内嵌音轨事件按会话 generation 隔离。
- 本地管理文件根目录优先使用应用外部目录，ZIP 读取校验 central directory 与 local header，并拒绝符号链接越界。
- 旧版数值布尔设置在导入后统一为 JSON 布尔值，Python `requests` 常用 HTTP 方法继续复用 Rust 网络宿主。
- Python/Pyramid 兼容层补齐 `Session`、常用请求方法、`isVideoFormat`、标量 XPath 和 JSONPath。结果受 Rust 预算限制，无法提供的宿主能力会显式报错。

## 验证

- workspace 主机测试通过，当前套件为 223、72、3、20、3、7、4、14、19、51、14、20、7 项测试，全部通过。
- `check-rust.ps1` 的 host、`armeabi-v7a` 和 `arm64-v8a` 检查全部通过且无 Rust 警告。
- 构建依赖、缓存和中间产物使用 `E:\tools` 与 `E:\tools\toolscache`。

本次按维护要求未启动模拟器或真机，设备安装、画面对照和实际媒体源表现由维护者在拿到 APK 后自行验证。

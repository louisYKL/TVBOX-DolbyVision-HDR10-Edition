# TVBox 0.3.20

## Rust 重构交付

0.3.20 在 0.3.18 的 Rust 应用路径上补齐旧版脚本资源加载、偏好设置别名、海报输入校验、播放器占位图、Python 兼容细节和低内存线程预算。NativeActivity、页面状态、网络与脚本宿主、播放会话、直播、WebDAV、本地管理、字幕、历史/收藏、备份恢复和旧 Room/Hawk 数据导入均由 Rust 路径负责。

- QuickJS 兼容宿主内置旧版 `cat.js`、`cheerio.min.js`、`crypto-js.js`、`gbk.js`、`net.js`、`similarity.js`、`utils.js` 和模板模块。模块仍受来源隔离、请求取消、5 秒执行期限和内存/字节预算约束。
- 旧 Hawk/SharedPreferences 的 `FAST_SEARCH_MODE`、`M3U8_PURIFY`、`PARSE_DEFAULT`、直播显示、字幕、搜索源和播放器别名会映射到 Rust 设置存储。快速搜索默认开启与原版一致。
- Hawk2 的 Android Keystore AES-GCM 偏好值现在按原版 envelope、AAD 和 `HawkSerializer` JSON 格式解密后迁移，无法解密的值保留为审计字符串。
- 海报压缩数据在 BitmapFactory 分配前校验 PNG/WebP 结构，缺图卡片绘制固定有界占位图。Python 兼容层支持受限 Basic Auth 和显式代理端口，ASS `\\move` 校验并保留起始位置。
- 64 位网络 worker 限制为 16，ARM32 限制为 8，渲染栈按 ABI 限制为 512 KiB/256 KiB，避免高核设备和 32 位设备出现无界线程栈占用。
- 播放页新增 Assrt 字幕搜索与详情文件选择，安全来源校验后加载 SRT/ASS/SSA/SCC/TTML/STL/VTT 等字幕。
- ASS `fad`、`fade`、`move`、karaoke 和矩形 clip 参数由 Rust 解析并传入 GPU 字幕绘制时钟，逆向 clip、模糊和 3D 旋转继续返回显式兼容状态。

## 验证

- workspace 主机测试、Rust 格式检查以及 ARM32/ARM64 条件编译在 E 盘离线缓存中执行并通过。
- 构建依赖、缓存和中间产物使用 `E:\tools` 与 `E:\tools\toolscache`。
- 本次按维护要求未启动模拟器或真机。设备安装、画面对照、真实媒体源、HDR 和性能数据由维护者获取 APK 后自行验证。

## 当前验证边界

- 本版本没有启动模拟器或真机。主机 workspace 测试、Rust ARM32/ARM64 条件编译、APK/ELF/签名和资源静态检查分别记录在构建日志中。
- FTP 与有界 data URL 由 FFmpeg direct protocol 处理。
- Thunder URL 已解码并通过有界 HTTP 下载。magnet 已支持 BEP9 `ut_metadata` 元数据分片和 HTTP/UDP tracker，torrent 已支持 HTTP/UDP tracker、IPv4/IPv6 peer wire、分块请求和 SHA-1 校验，单文件与多文件任务中的选定媒体文件会写入本地缓存。ed2k 和无法取得元数据或 peer 的任务仍返回明确错误。
- ASS 的 motion、fade、clip、blur、karaoke、常见 `\t`、vector drawing、even-odd 洞填充和 `\org`/frx/fry/frz 变换已进入有界 GPU 绘制。未知覆盖标签仍通过兼容状态报告边界。

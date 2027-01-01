# Rust 迁移与验收状态

更新时间：2026-12-31。

## 结论

**0.3.24 Rust 重构源码已完成主机审计和双 ABI 打包检查。** 旧版对照来自 Git `c78a174`，当前代码覆盖 Rust 页面、运行时、播放、直播、存储迁移、兼容宿主和常见特殊下载路径。设备安装、画面对照、真实媒体源和性能记录由维护者下载后执行。详细清单见 [PARITY.md](../PARITY.md)。

此前“完成 100% Rust 重构”和“所有性能优化完成”的声明已在本地文档中撤回。删除旧应用代码不是移植功能；`hasCode=false`、0 DEX、编译和签名通过不是功能验收。

## 当前架构

七个 Rust workspace crates：`tvbox-app`、`tvbox-player`、`tvbox-media`、`tvbox-network`、`tvbox-compat`、`tvbox-config`、`tvbox-subtitle`。

- 应用入口、状态、输入、服务调度、原生渲染控制由 Rust 实现。
- EGL pbuffer/AHardwareBuffer/SurfaceControl 是独立 UI 子层，不占用 MediaCodec 视频生产者；当前请求 ES 2 上下文。
- FFmpeg、QuickJS、CPython、Android 框架/JVM 等仍是非 Rust 的系统或第三方依赖。
- 新海报解码调用系统 BitmapFactory，先读尺寸并限制源像素，再采样/缩小/转换为预乘 RGBA；支持 API 29。当前 FFmpeg SDK 未包含所需图片解码器。
- JSON 设置/历史/收藏由 Rust 原子存储维护，启动时通过 Android SQLite 读取旧 Room 数据并导入 Hawk/Hawk2 SharedPreferences 导出字段。Hawk2 的 Android Keystore AES-GCM 值由 JNI 按原版 AAD、nonce 和序列化格式解密后导入，无法解密的值仍保留为审计字符串。设置、历史和收藏提供有界备份恢复。

## 本轮已实现但尚未全部设备验收

- 旧版首页七个入口、顶部来源/分类栏，默认来源恢复。
- 详情元数据、分线路选集、正倒序/集数分组、收藏真正切换。
- 搜索保留键盘和输入，指定搜索源；直播分组与所有播放 URL。
- 按页面角色绘制，而非一套通用菜单；共享触摸/遥控器几何。
- 原 Apple TV 调色板统一；深色材质底层/阴影与克制高光提升文字对比，亮色焦点使用深色字，海报标签有独立深色遮罩。420ms 焦点、80ms 按压/180ms 松开均有限时，按住/静置不申请动画帧；精确壁纸/字体/截图对照未完成。
- 按钮使用真实缓存字形宽度、有界单行居中与 Unicode 省略号；共享命中区域不随视觉缩放变动。遥控器、触摸、鼠标按压与生命周期/导航/拖动取消接入原生输入。
- 有界海报 CPU 缓存、JNI 图片路径、持有像素所有权的 GPU 纹理缓存。
- 原远程网页资源/五字段表单、独立内存草稿、UTF-16 64K 上限与实际填入回执恢复；只填草稿、不自动保存。原 `/action` search/push/api 路由有回归；本地文件管理已接入外部数据目录优先选择、可写性探测、有界 root-relative 列表、目录优先/隐藏排除、二进制读取、mkdir/delete、multipart 上传、断点分块上传、ZIP 本地头与中心目录校验、符号链接拒绝和 canonical containment。
- 30/50/100 历史保留及原子裁剪、同任务双字段配置/显式清空和部分失败反馈、WebDAV 显式端口/密码单独认证有离线回归。
- 订阅双字段与 WebDAV 三字段联合弹窗已接入；远程字段集只填对应草稿，输入完成/Enter不提交；WebDAV 统一校验和单次原子写入，失败保留全部草稿，成功回执有 generation 栅栏。固定三宽控制键与30字符分页有多分辨率命中回归；Push 页面已接入有界 QR（原地址 payload、四模块静区、共享 RGBA/纹理）和“推送剪贴板内容”首项 JNI 读取，剪贴板通过 UTF-16/控制字符/字节上限后以 `push_agent` 进入原生播放；兼容 `GET /push/<url>` 和标准/URL-safe `b64:` payload，均经过访问码、Origin 和 URL 预算；权限和设备视觉仍未完成。
- 原720宽地址历史弹窗、选中标记、成对值/删除控件及六行分页已接入；当前项不能删除，删除持久化后留在弹窗，陈旧结果不修改页面。直播历史明确选择只更新保存的别名、回执后恢复父表单直播草稿，不起播、不重排；配置历史只提交点播字段。API/直播地址历史重复项保留原位置，新项插入首位并限制30项，搜索历史仍独立最近优先；实际视觉/设备交互仍待完成。
- WebDAV 专用列表恢复原返回/设置/刷新、路径/真实空状态和六行分页，目录成功后才提交有界路径/焦点栈。显式 Arc 列表/索引绑定播放，不可播放文件不起播；同名字幕按原优先级读取，失败仍可播放；picker 成功回执才替换旧字幕。首轮失败保留请求目录、页间/标题按钮焦点恢复、禁止认证重定向有回归。浏览器使用原视频图标、左对齐文本和不透明底层；TTML、SCC、STL 已用有界解析器接入同一 ASS 字形轨道；实际渲染/播放和原格式设备对照仍未验收。
- 播放 HUD 绑定实际位置、暂停、时长、分辨率和 HDR 事件；已接入跳到开头/结尾、播放失败后的直播备用 URL 顺序重试，以及字幕字号和默认延时设置。内嵌字幕轨道弹窗、Surface 比例变换和播放器控制已由 Rust 接入。播放器控制现在提供 Assrt 字幕搜索、详情文件列表和安全下载。ASS `fad`、`fade`、`move`、karaoke、blur、矩形 clip、常见 `\\t`、vector drawing、even-odd 洞填充和 `\\org` 原点旋转参数经过有界校验并进入 GPU 字幕绘制路径，未知标签仍保留兼容状态。设备画面对照与真实媒体源仍待维护者验收。
- 旧版 JS 兼容模块已作为 Rust 资源内置并按 canonical URL basename 解析，旧设置别名、Python Basic Auth/代理端口、海报截断输入拒绝和缺图占位图已加入主机回归。高核设备网络 worker 以及 ARM32 渲染栈均有明确上限。
- 新安装且没有已保存运行时订阅时，首次启动使用饭太硬官方配置镜像 `https://qist.wyfc.qzz.io/fty.json` 作为点播默认，并使用 `http://193.123.86.190:14888/TV/iptv.php` 作为中国大陆频道直播默认。Rust 会为缺失分组的频道生成中文分类。已有设置优先，显式清空不会被默认值重新覆盖。

## 验证分层

1. **主机回归**：2027-01-01 06:25:46 完整 workspace **488 项测试通过，0 失败**，其中 tvbox-app 249 项。该轮包括直播脏 M3U 容错、特殊下载解析、压缩帧边界、tracker IPv4/IPv6、FTP EOF、直播速率窗口和此前的文件管理、QR、剪贴板、Push、TTML/SCC/STL、WebDAV、播放、直播、历史和收藏回归。日志位于 `E:\tools\tvbox\artifacts\20270101-062546-aa864da8df55419c9c0290232b97cc84\rust-tests.log`。
2. **Android Rust 检查**：ARM32/ARM64 release `cargo check` 通过，日志无编译警告；涵盖 Android 条件编译代码，不是 APK 链接、GLSL 驱动编译或设备运行验证。最新日志位于 `E:\tools\toolscache\tvbox\rust-parity-armeabi-v7a-20261231-102501-92167e05.log` 和 `E:\tools\toolscache\tvbox\rust-parity-arm64-v8a-20261231-102501-92167e05.log`，使用 E 盘现有离线锁定依赖。
   管理页面 script.js 的 Node 语法检查另行通过；浏览器及文件管理行为未验收。
3. **APK/ELF/签名**：此前 0.3.16 的双 ABI 包通过打包校验；这些包不是本轮恢复后的构建。
4. **运行/视觉/功能**：本轮原生启动、GLSL 驱动编译、实际海报解码、全部交互和旧版截图比较尚未验收。
5. **性能/HDR**：真机帧耗时、PSS、起播/缓存、多核扩展性、HDR/DV/HLG/HDR10+ 输出待实测。

不能跨层推断：第 1～3 层通过，不说明第 4～5 层通过。

## 0.3.24 交付门槛

当前仍保留协议边界如下：

- Thunder URL、BEP9 magnet 元数据、HTTP/UDP tracker、IPv4/IPv6 peer、单文件和多文件 torrent 的选定媒体文件，以及 ed2k 文件链接已进入纯 Rust 下载路径。ed2k 支持 direct source、经典 server source query、peer source exchange、压缩帧、HELLO、文件请求、分块请求、part MD4 与最终 ED2K hash 校验，并保留取消、临时文件和来源重试。Kad DHT、加密握手、AICH、UDP reask、低 ID callback 和复杂多源恢复仍未实现。
- ASS 常见 vector drawing、even-odd 洞填充、`\\t` 样式变换和 `\\org`/frx/fry/frz GPU 变换已进入绘制管线，未知覆盖标签仍有边界。
- 设备安装、真实媒体、GLSL 驱动、视觉和性能验收尚未执行。

- 清单中旧功能逐项实现并有可重复验收依据，无空菜单/无效设置代替功能。
- 双 ABI 链接、安装、生命周期和遥控器/触摸验证；原版与 Rust 页面对照。
- 旧数据、设置/历史/收藏迁移及备份恢复验证。
- 有授权测试源与媒体的 JS/Python/JAR/直播/点播/字幕回归。
- 真机播放及性能/HDR 报告；明确设备与格式限制。
- 主机 workspace 测试、双 ABI 条件编译、版本号和双架构 APK 构建通过后同步 GitHub main/发布页。设备安装、视觉、HDR 和性能由维护者下载后验证。

# macOS 发送客户端

客户端界面使用 Rust + GPUI；此目录承载 Mac → Windows 发送路径的平台集成。职责规划如下：

- 实时串流使用 CGDisplayStream 采集主显示器，权限或 API 不可用时在控制面报告。旧 ScreenCaptureKit 仅用于限时探针和 `--codec-live` 对照。
- 使用 Core Audio 私有 tap 采集系统声音，独立发送至 UDP 47003。「设置」可选择关闭、48 或 96 kHz。
- 管理 IOSurface / Metal 资源并执行 GPU 编码；GPUI 界面不承担高刷新率帧传输；
- 将 Windows 回传的输入事件注入 macOS；
- 将平台 API 通过 Rust bindings 集成；缺少合适 bindings 时再增加最小 Objective-C / Objective-C++ shim。

已实现 P1 ScreenCaptureKit 探针：BGRA/l10r、queueDepth 3–5、IOSurface 锁定和 Metal 纹理映射测量。`macos-capture-probe` 无参数启动共享 GPUI 控制窗口；带 `BGRA 3 10` 等参数执行限时无窗口采集。`.app` 构建和实测入口见 [平台工具](../../tools/platform/README.md)。

在「设置 → 视频」调整串流输出分辨率和目标帧率。启动时按主显示器的原生标记及桌面像素生成档位，Mac 系统缩放设置保持不变。Windows 可在连接后请求换档。详见[动态换档](../../docs/records/2026-12-18-stream-resolution.md)。

Mac 工作目录固定为 `~/Projects/uuElite`，应用为 `uuElite Capture Probe.app`，授权对象为应用包；不能把裸二进制路径当成系统设置中要添加的应用。开发包使用显式 designated requirement 的 ad-hoc 签名；这不是发行签名。

GPUI / gpui_platform 精确锁定 0.3.0，运行时编译 UI Metal shaders，媒体 Metal Device 独立持有。双击应用，在「设备」选择「开始发送」以启动桌面串流与 TCP 47002 [键鼠回传](../../docs/protocol/interaction.md)。收取输入需要「辅助功能」权限，未授权时仍可发送画面。

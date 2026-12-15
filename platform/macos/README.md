# macOS 发送客户端

客户端界面使用 Rust + GPUI；此目录承载 Mac → Windows 发送路径的平台集成。职责规划如下：

- 使用 ScreenCaptureKit 采集显示画面；虚拟显示作为独立能力验证；
- 管理 IOSurface / Metal 资源并执行 GPU 编码；GPUI 界面不承担高刷新率帧传输；
- 将 Windows 回传的输入事件注入 macOS；
- 将平台 API 通过 Rust bindings 集成；缺少合适 bindings 时再增加最小 Objective-C / Objective-C++ shim。

已实现 P1 ScreenCaptureKit 探针：BGRA/l10r、queueDepth 3–5、IOSurface 锁定和 Metal 纹理映射测量。`macos-capture-probe` 无参数启动共享 GPUI 控制窗口；带 `BGRA 3 10` 等参数执行限时无窗口采集。`.app` 构建和实测入口见 [平台工具](../../tools/platform/README.md)。

Mac 工作目录固定为 `~/Projects/uuElite`，应用为 `uuElite Capture Probe.app`，授权对象为应用包；不能把裸二进制路径当成系统设置中要添加的应用。开发包使用显式 designated requirement 的 ad-hoc 签名；这不是发行签名。

GPUI / gpui_platform 精确锁定 0.3.0，运行时编译 UI Metal shaders；媒体 Metal Device 独立持有。当前尚未实现 P2 桌面传输、P3 编解码或完整发送客户端。输入注入、虚拟显示创建不在本次 PoC 范围。

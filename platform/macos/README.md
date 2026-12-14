# macOS 发送客户端

客户端界面使用 Rust + GPUI；此目录承载 Mac → Windows 发送路径的平台集成。职责规划如下：

- 使用 ScreenCaptureKit 采集显示画面；虚拟显示作为独立能力验证；
- 管理 IOSurface / Metal 资源并执行 GPU 编码；GPUI 界面不承担高刷新率帧传输；
- 将 Windows 回传的输入事件注入 macOS；
- 将平台 API 通过 Rust bindings 集成；缺少合适 bindings 时再增加最小 Objective-C / Objective-C++ shim。

当前目录只有架构说明，尚未实现客户端，也未确定最低 macOS 版本、GPUI 版本或媒体视图集成方案。

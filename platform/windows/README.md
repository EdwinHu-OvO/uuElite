# Windows 接收客户端

客户端界面使用 Rust + GPUI；此目录承载 Mac → Windows 接收路径的平台集成。职责规划如下：

- 集成 Winsock 网络接口和接收缓冲区，RIO 作为后续候选优化；
- 使用 D3D12 / HLSL 解码并通过 DXGI 呈现视频；GPUI 窗口渲染与高刷新率视频路径分层；
- 通过 Raw Input 采集键鼠事件并回传 macOS；
- 优先使用 Rust bindings 集成 Windows API，必要时再增加最小 C++ shim。

当前目录只有架构说明，尚未实现客户端，也未确定最低 Windows 版本、GPUI 版本或 DXGI/GPUI 窗口集成方案。

# Windows 接收客户端

客户端界面使用 Rust + GPUI；此目录承载 Mac → Windows 接收路径的平台集成。职责规划如下：

- 集成 Winsock 网络接口和接收缓冲区，RIO 作为后续候选优化；
- 使用 D3D12 / HLSL 解码并通过 DXGI 呈现视频；GPUI 窗口渲染与高刷新率视频路径分层；
- 通过 Raw Input 采集键鼠事件并回传 macOS；
- 优先使用 Rust bindings 集成 Windows API，必要时再增加最小 C++ shim。

已实现 P1 独立 Win32 / D3D12 / DXGI 探针：CPU 移动色块、上传堆、GPU fence、144 Hz 提交节奏、tearing 查询/同步回退和 resize/关闭生命周期。入口见 [平台工具](../../tools/platform/README.md)。

GPUI 控制窗口位于 `crates/poc-control`，与原生 DXGI 窗口分离；GPUI / gpui_platform 精确锁定 0.3.0。目前尚未接入 P2 实时视频接收或 P3 HLSL 解码。输入采集不在本次 PoC 范围。

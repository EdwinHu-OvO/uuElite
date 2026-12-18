# 技术栈

状态：选型草案。GPUI 客户端方向已确定；版本、最低系统要求和媒体表面集成方式待 R0 原型确认。

## 两端客户端

macOS 发送端与 Windows 接收端都采用 **Rust + GPUI**。GPUI 负责桌面应用窗口、会话控制、连接状态、设置和诊断界面。界面层调用共享 Rust crate，不复制协议或会话状态实现。

GPUI 当前处于 1.0 前并持续演进，可能存在破坏性 API 变化；项目建立客户端工程时应锁定兼容的版本或上游 revision，并由两个目标平台的构建检查共同约束升级。GPUI 的 UI 渲染后端与视频媒体路径不是同一层：4K144 视频应经原生 GPU surface 呈现，不先假定普通 GPUI 组件可以承载 Metal/DXGI 视频纹理。

## 共享后端与协议

| 领域 | 选型 | 责任 |
|---|---|---|
| 语言与构建 | 稳定版 Rust、Cargo workspace | 两端客户端、共享逻辑、工具库和平台 bindings。GPUI 要求跟随较新的 stable Rust；实际版本在锁定 GPUI 时一并固定。 |
| UI | `gpui`、`gpui_platform` | 两端的窗口、交互控件、应用状态呈现和诊断视图。具体 crate 版本/revision 待客户端工程建立时记录。 |
| 共享协议 | `stream-protocol` | 线协议 schema、版本和解析验证；目前只建 crate，无协议字段冻结。 |
| 会话/策略 | `stream-core` | 会话状态、调度、切片/FEC 管理、统计和错误模型。 |
| 交互协议文档 | `docs/protocol/interaction.md` | Windows → macOS TCP 键鼠通道 v2。 |

两端 app 优先直接依赖共享 Rust crate。只有平台 API 缺少合适或安全的 Rust binding 时才写 Objective-C/Objective-C++ 或 C++ shim，并将其限制在窄边界内；C ABI 不作为客户端之间的默认集成方式。

## macOS 发送端

| 领域 | 候选技术 |
|---|---|
| 客户端 UI | Rust + GPUI |
| 屏幕采集 | 实时路径使用 CGDisplayStream，ScreenCaptureKit 保留为诊断探针。兼容性、权限和刷新率仍需在目标系统验证。 |
| 系统音频 | Core Audio 私有 tap 与聚合设备，独立 UDP 47003 发送。 |
| 显示/帧表面 | IOSurface、CoreVideo；`CGVirtualDisplay` 为可选显示源能力，验证公开可用性后再决定 |
| GPU 编码 | Metal compute、Metal Shading Language |
| 网络 | BSD UDP socket；批量发送 API（例如 `sendmsg_x`）属于需测量的优化项 |
| 反向控制 | Rust 控制协议层 + macOS 原生输入事件 API；用户授权后启用 |
| Native shim | 仅在 Rust bindings 不足时使用 Objective-C / Objective-C++ |

首个捕获纵向切片使用已存在的显示器；虚拟显示创建不作为基础采集路径的前置条件。GPUI Metal UI context 与媒体编码/呈现资源先按独立所有权设计，只有目标系统上的同步、格式和性能验证通过后才考虑共享设备或纹理。

## Windows 接收端

| 领域 | 候选技术 |
|---|---|
| 客户端 UI | Rust + GPUI |
| 网络接收 | Winsock UDP；RIO 注册 I/O 和 completion queue 作为后续优化 |
| GPU 解码 | D3D12 compute、HLSL |
| 视频呈现 | DXGI swap chain；tearing/VRR 能力查询与同步呈现回退 |
| 音频播放 | [音频协议 v1](../protocol/audio-v1.md) 与 WASAPI 共享模式。 |
| 输入采集 | 视频窗 Win32 键鼠消息，事件编码交给共享 Rust 协议层 |
| Native shim | 仅在 Rust Windows bindings 不足时使用最小 C++ shim |

GPUI 的控制窗口和 DXGI 视频 swap chain 需要在 R0 原型里验证窗口/表面集成、关闭和 resize 生命周期。解码后的高刷新率画面优先由专用媒体呈现路径管理，GPUI 控件不持有未同步的 D3D12 资源。

## 性能与开发工具

- **视频格式**：候选 8×1 96-bit 编码由 Rust CPU 参考实现定义，再由 Metal 与 HLSL 实现；位布局与误差策略尚未冻结。
- **传输**：已定案采用零特权标准 IPv4/UDP + MTU 16000（默认 15,972B 不分片载荷，`IP_DONTFRAG=1`）+ 平滑 pacing（`max_catchup_us=20 µs`，Mac `SO_SNDBUF=4 MiB`、Win `SO_RCVBUF=64 MiB`）+ 限时 1-RTT NACK 兜底（单 XOR 保留为协议可选扩展）；详见 [传输层最终决策方案](../records/2026-12-14-transport-final-decision.md)。
- **测量**：Rust/PowerShell 工具与平台 GPU 时间戳；结果和运行配置归档在 `results/`。
- **构建矩阵**：分别在 macOS 与 Windows 主机上构建和运行 GPUI 客户端、平台媒体路径与 workspace；不将单平台成功当作跨平台通过。
- **GPUI 升级策略**：锁版本或上游 commit，记录更新原因，先通过两平台 UI smoke build，再合入共享 UI 变化。

## 上游参考

- [GPUI 上游仓库](https://github.com/zed-industries/gpui)
- [Zed GPUI crate README](https://github.com/zed-industries/zed/blob/main/crates/gpui/README.md)：平台 feature、构建依赖和 pre-1.0 状态说明。

# uuElite

uuElite 是一个面向 Thunderbolt / USB4 直连的低延迟近无损桌面串流项目，当前特化 **macOS 发起串流、Windows 接收画面**的使用场景。项目目标是在单线网桥上发送高刷新率桌面画面，并把 Windows 侧的键鼠输入低延迟地回传到 Mac。

目前仓库处于架构和验证准备阶段。已有链路测速结果，但还没有实现视频采集、编解码、UDP 传输或远程输入。

## 技术架构

- **客户端界面**：macOS 和 Windows 客户端均使用 Rust + GPUI；GPUI 管理连接、状态、画质配置和诊断界面。
- **Rust 共享后端**：承载跨平台协议、会话状态、调度和公共策略，当前以 `crates/stream-protocol` 与 `crates/stream-core` 划分。
- **平台原生媒体路径**：macOS 计划接入 ScreenCaptureKit、IOSurface、Metal 和系统输入注入；Windows 计划接入 Winsock、D3D12 / HLSL、DXGI 与 Raw Input。优先使用 Rust bindings，缺少合适接口时再添加最小 native shim。
- **视频呈现**：高刷新率视频帧走原生 GPU 呈现路径，与 GPUI 控制界面分开；两者的纹理/窗口集成方式需要原型验证。
- **传输方向**：Mac → Windows 为视频主通道；Windows → Mac 为键鼠和必要的会话控制通道。

完整方案和目标边界见 [系统设计摘要](docs/design/system-overview.md)。设计中的性能数据属于目标或估算，后续需要在具体硬件和系统版本上实测。
细化的 [架构设计](docs/design/architecture.md) 和 [Roadmap](docs/roadmap.md) 从文档索引中维护。
客户端与平台 API 的选型见 [技术栈](docs/design/technology-stack.md)；交互消息定义入口见 [交互协议草稿](docs/protocol/interaction.md)。

## 仓库结构

```text
.
├── AGENTS.md                 # Agent 行为和项目约束
├── Cargo.toml                # Rust workspace
├── Cargo.lock
├── crates/
│   ├── stream-protocol/      # 跨平台协议定义
│   └── stream-core/          # 共享会话和串流逻辑
├── platform/
│   ├── macos/                # GPUI 发送客户端与 macOS 适配
│   └── windows/              # GPUI 接收客户端与 Windows 适配
├── docs/
│   ├── README.md             # 文档索引和过程记录入口
│   ├── design/               # 架构与技术栈
│   ├── protocol/             # 协议文档
│   ├── roadmap.md            # 分阶段路线图
│   └── records/              # 验证记录与架构决策
├── tools/
│   ├── README.md             # 工具脚本组织约定
│   └── network/              # 网桥与网络验证工具
└── results/                  # 链路测速原始结果和报告
```

Agent 和贡献者从 [AGENTS.md](AGENTS.md) 开始；过程记录入口在 [docs 文档索引](docs/README.md)。
工具脚本按职责域收录在 [tools/](tools/README.md) 下；雷电网桥测速脚本的使用说明见 [tools/network](tools/network/README.md)。

## 开发状态

- [x] 建立 Rust workspace 和平台目录
- [x] 整理设计摘要与已有雷电网桥测速记录
- [ ] 定义并验证 Rust 与原生端之间的接口
- [ ] 确认跨平台视频包和控制包协议
- [ ] 实现并单独验证链路、采集、编解码和呈现路径

## 构建

Rust workspace 和 GPUI 客户端使用稳定版 Rust 与 Cargo。macOS/Windows 客户端构建还需要对应系统 SDK；客户端工程尚未建立：

```powershell
cargo check --workspace
```

完整设备依赖、GPUI revision 和支持系统版本会在最小客户端原型落地时补充。

## 设计输入

初始技术方案来自用户提供的 Thunderbolt / USB4 串流设计文档。仓库中的摘要用于跟踪实现方向，不代表每项算法、系统 API、链路预算或延迟数字已经得到验证。已有实测基线及其方法见 [文档索引](docs/README.md) 中的链路测速记录。

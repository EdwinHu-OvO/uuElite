# 系统设计摘要

## 范围

项目围绕单根 Thunderbolt / USB4 直连网桥构建低延迟串流，主场景是 **macOS 发送、Windows 接收**。视频和系统音频从 Mac 流向 Windows。键鼠事件和会话控制沿反向通道返回 Mac。当前范围不含文件共享。

## 模块职责

| 模块 | 初始职责 |
|---|---|
| `stream-protocol` | 版本化的视频、音频与控制消息、字段验证和跨平台语义 |
| `stream-core` | 会话生命周期、公共调度策略、统计和错误模型 |
| `platform/macos` | GPUI 发送客户端界面、CGDisplayStream 采集、Core Audio 系统音频、Metal 编码、Mac 侧发送集成、输入注入 |
| `platform/windows` | GPUI 接收客户端界面、网络接收集成、D3D12 解码、DXGI 呈现、WASAPI 播放、键鼠采集 |

两端客户端统一使用 Rust + GPUI；Rust 后端负责共享逻辑，操作系统采集、GPU 资源和视频呈现使用平台原生 API。具体选型见 [技术栈](technology-stack.md)，两端 UI 与媒体表面的集成仍需通过最小原型确定。

详细模块、运行时数据流、缓冲所有权、协议风险和错误恢复见 [架构设计](architecture.md)；依赖顺序与阶段验收见 [Roadmap](../roadmap.md)。

## 初始技术假设

用户提供的方案提出 4K 144 Hz、10-bit 4:4:4、8×1 定长 12 bpp 编码、32 个纵向 Slice、MTU 9000 UDP、单丢包 XOR 恢复，以及 Metal ↔ HLSL 对称编解码。它还列出约 18 Gbps 可用链路预算和约 1.2 ms 软件附加延迟估算。

这些值是设计目标或方案估算，不是当前实现承诺。尤其需要先验证 Thunderbolt 网桥的实际 MTU、UDP 持续吞吐和丢包特征，再确定包格式、Slice 大小和码率预算；随后验证编码位布局的边界情况、画质和 GPU 耗时。接口及算法定稿前，不能将估算写成测量结果。

## 开发顺序

1. 用可复现的工具确认双向链路吞吐、包大小上限、丢包与抖动。
2. 冻结带版本的 Rust/native 边界和视频/控制协议。
3. 在离线样本上验证编码格式，并实现 Metal 与 HLSL 的对照路径。
4. 打通采集、网络、解码和呈现，再加入远程输入及断线恢复。

已有基线数据见 [测速过程记录](../records/2026-12-14-thunderbolt-baseline.md)。

# 项目骨架与模块边界

日期：2026-12-14

背景：按 macOS 发起、Windows 接收的 Thunderbolt / USB4 近无损串流方案建立项目骨架。

## 决定

- 建立 Rust workspace，将平台无关的协议类型放入 `stream-protocol`，共享会话和策略放入 `stream-core`。
- 将 macOS 采集、Metal GPU 工作和输入注入，以及 Windows 网络集成、D3D12 解码、DXGI 呈现和 Raw Input 放在各自的原生平台目录。
- Agent 行为约束放在根目录 `AGENTS.md`；设计摘要与过程记录由 `docs/README.md` 统一索引。
- 工具脚本按职责域集中放在 `tools/<domain>/`，避免工具散落在仓库根目录。
- 暂不冻结 FFI 形式、视频/控制包布局、最低 OS 版本或原生构建系统，留待纵向切片验证后记录。

## 当前产物

仓库根目录 `README.md` 介绍项目目标和目录；Rust workspace 已可检查编译。平台目录当前仅有职责说明，不包含可运行的原生发送端或接收端。

## 后续动作

- [ ] 用首个跨平台纵向切片确定 Rust/native 调用边界和错误模型。
- [ ] 根据链路 UDP 实测冻结传输层与协议版本。
- [ ] 选定并记录最低 macOS / Windows 版本及原生构建工具链。

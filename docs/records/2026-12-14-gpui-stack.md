# GPUI 客户端技术栈与交互协议占位

日期：2026-12-14

背景：确定两端客户端统一使用 GPUI，并为后续远控消息规范建立文档入口。

## 决定

- macOS 发送客户端和 Windows 接收客户端均使用 Rust + GPUI；GPUI 管理应用控制界面。
- ScreenCaptureKit、IOSurface、Metal、Winsock、D3D12、DXGI 和 Raw Input 保留为平台媒体/输入能力，通过 Rust bindings 优先接入，必要时用最小 native shim。
- GPUI 控制界面与 4K144 视频 GPU 呈现分层；具体 Metal/DXGI surface 集成在两端最小应用原型中验证。
- 新建 `docs/protocol/interaction.md` 作为空白交互协议草稿，只保留标题和后续补充状态，不在此次预设 wire fields。
- GPUI 上游当前 pre-1.0，项目客户端启动时锁定兼容 revision，并同时验证 macOS 和 Windows。

## 后续动作

- [ ] 建立两个 GPUI 最小客户端并验证窗口生命周期和系统打包。
- [ ] 验证 GPUI 窗口与原生 Metal/DXGI 视频表面的集成方案。
- [ ] 后续通过独立决策逐步完成交互协议的消息、认证、顺序和生命周期定义。

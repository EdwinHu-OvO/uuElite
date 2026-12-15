# 工具脚本

工具按职责域放在 `tools/<domain>/` 中，不按语言或运行平台拆分。每个域目录用 README 说明脚本用途、依赖、调用方式和输出位置。新增脚本前先检查同一职责域是否已有可扩展工具。

## 工具域

- [network](network/README.md)：Thunderbolt / USB4 网桥和网络链路验证。
- [platform](platform/README.md)：P1 macOS ScreenCaptureKit、Windows D3D12/DXGI 与 GPUI 探针构建、打包和实测。

脚本生成的可留存测量数据写入仓库根目录 `results/`；仅用于自检的临时数据写入系统临时目录。移动脚本时使用脚本所在路径推导仓库根目录，避免输出位置随工作目录变化。

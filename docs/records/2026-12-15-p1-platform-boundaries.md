# P1 平台探针边界与测量约定

日期：2026-12-15。状态：P1 实测已完成，见 [平台探针报告](2026-12-15-p1-platform-probes.md)。

- 共享控制壳位于 `crates/poc-control`，精确锁定 `gpui = 0.3.0` 与 `gpui_platform = 0.3.0`；两平台使用同一 Cargo.lock、Rust 1.100.0。平台依赖不进入 stream-core/stream-protocol。
- Windows 视频为独立 Win32/D3D12/DXGI 窗口，GPUI 仅控制面。Mac 采集探针独立持有媒体 Metal Device。P1 按钮控制本地诊断状态，不宣称已建立视频会话。
- macOS 使用 screencapturekit 12.0.2 Rust bindings（依赖自身的 Swift bridge）；不新增项目 native shim。直接系统 FFI 仅用于权限预检/请求、主显示器 ID 与 mach 时钟：C bool、uint32_t display ID、uint64_t ticks，均为进程内原生 ABI，不序列化。Apple framework 所有权由 Rust binding RAII 管理；回调不得 panic 跨 FFI。
- Windows 使用 windows 0.62.2 Rust bindings。COM 资源 RAII 管理；窗口回调仅分派 Win32 消息，不 panic；资源重建前等待 GPU fence。上传缓冲在 fence 完成前不覆盖，最多两个 back buffer、一个同步上传槽。HRESULT 失败返回错误并退出探针；fence 等待设置超时。
- 像素为 BGRA8 每像素 4 字节；D3D12 row pitch 向上对齐 256 字节，资源宽高/拷贝范围在 CPU 写入前校验。此阶段不新增线格式或编码位布局。
- 探针限时运行，预分配有上限的样本数组；输出仅写全新结果目录。回调间隔不是面板实际刷新率；Present 返回不是光子延迟；CPU 提交→fence 完成包含调度，不等于 GPU timestamp 耗时。
- ScreenCaptureKit 静态桌面可能主动少发帧；idle/非 complete 回调、回调间隔与 displayTime→callback 年龄分开统计，不能从请求 144 Hz 推断实际 144 fps。queueDepth 3/4/5 均需实测。
- 首轮发现 displayTime 可晚于 callback 入口时钟。schema 2 将其保存为有符号 `display_to_callback_offset_us`，缺失为 null，不再丢弃负值；不能将该偏移直接称为采集延迟。schema 1 原始日志保留，非负子集有选择偏差，不用于延迟结论。
- Mac 目录按用户要求改为 `~/Projects/uuElite`。无参数 `.app` 启动 GPUI 窗口；带参数运行探针。原无窗口限时行为易被误认为无法启动，已修复。开发包设置显式 identifier designated requirement，经重建后真实短测验证授权仍有效；不代表 Developer ID 分发签名。

实施与测量结果另见后续 P1 报告；未通过 P1 前不进入 P2。

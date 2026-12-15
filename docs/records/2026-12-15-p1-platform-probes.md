# P1 平台探针与 GPUI 控制壳实测

日期：2026-12-15。结论：**P1 退出标准通过，可以进入 P2 低档位直通；尚未实现或验证 4K144 串流。**

后续更正：P2 目视检查发现 macOS GPUI 未启用 `font-kit`，P1 记录的窗口启动/色块渲染不代表文字绘制通过。P2 已启用字体后端并确认可见文字，详见 [P2 实测记录](2026-12-15-p2-desktop-stream.md)。原始 P1 数据保留。

## 实现与设备

- 共享 UI：`crates/poc-control`，GPUI 与 gpui_platform 均精确锁定 **0.3.0**，Rust **1.100.0**、同一 Cargo.lock。Windows 控制窗口与原生 DXGI 窗口独立，Mac UI 与媒体 Metal Device 独立持有。
- Mac：Mac16,12 / Apple M4，macOS 27.2.1 / 26B131；已有主显示器“虚拟 16:9”，物理 4608×2592，逻辑 2304×1296，系统报告 144 Hz。探针缩放输出 3840×2160，请求 144 Hz；没有创建虚拟显示。
- Windows：Ryzen 9 9900X，Windows 11 26300，选择 RTX 4070 Ti SUPER 高性能适配器；当前显示模式 3840×2160、系统枚举 159 Hz（约 160 Hz）。原生探针测试的是 1280×720 / 960×600 外框所对应的 client size，**不是 4K 上传**。
- macOS 使用 screencapturekit 12.0.2 / apple-cf 0.12.0 Rust bindings，Windows 使用 windows 0.62.2。未向共享传输核心引入平台 SDK。

## macOS 真实采集

原始结果：[六组完整矩阵](../../results/20261215-142629-p1-capture/)。每组 10 秒，BGRA/l10r × queueDepth 3/4/5。桌面运行 GPUI 移动色块作为动态刺激；顺序测量，并非随机重复试验，不能将细小差异归因于 queueDepth。

| 格式 | 深度 | 完整帧数 / fps | 完整帧回调间隔 P50 / P95 / P99（ms） | lock+unlock P50 / P99（ms） | Metal 映射 P50 / P99（ms） | >1.5 周期间隔数 |
|---|---:|---:|---|---|---|---:|
| BGRA | 3 | 1263 / 126.14 | 7.591 / 9.708 / 19.925 | 3.042 / 7.389 | 1.680 / 2.258 | 36 |
| BGRA | 4 | 1294 / 129.29 | 7.589 / 9.419 / 10.799 | 3.003 / 7.572 | 1.649 / 2.004 | 16 |
| BGRA | 5 | 1298 / 129.66 | 7.598 / 9.342 / 10.856 | 3.168 / 7.791 | 1.726 / 2.100 | 18 |
| l10r | 3 | 1296 / 129.49 | 7.556 / 9.202 / 12.316 | 3.113 / 7.661 | 1.731 / 2.149 | 21 |
| l10r | 4 | 1303 / 130.16 | 7.564 / 9.159 / 10.668 | 3.202 / 7.477 | 1.844 / 2.219 | 15 |
| l10r | 5 | 1297 / 129.57 | 7.590 / 9.350 / 11.142 | 3.102 / 7.756 | 1.817 / 2.217 | 22 |

六组实际 FourCC 均与请求一致，实际尺寸均为 3840×2160，映射失败、callback panic、样本溢出均为 **0**。idle 回调分别为 24/7/7/12/6/7；gap 是完整帧间隔统计，不能直接当作采集丢帧数。

颜色附件实际仅有 `CGColorSpace`，类型为 ICC-based RGB，名称“虚拟 16:9”；独立 `ColorPrimaries`、`TransferFunction`、`YCbCrMatrix` 附件均缺失。因此**未将传递函数推断为 sRGB/PQ，也未宣称 HDR 已验证**。后续编码必须明确输入 ICC/转换策略。

此探针在每个完整帧上依次执行 CPU IOSurface lock/unlock 和直接 Metal 纹理创建，采用 dev 构建；所测耗时包含同步与 bindings 开销，不是最终 GPU 编码路径。尚未证明 144 fps 采集；P2 选择更低的 1080p60 BGRA，P3 再验证 CVMetalTextureCache 路径。

`displayTime` 在多数样本中晚于回调入口，schema 2 保存有符号偏移（P50 约 −1.88 至 −2.22 ms），**不当作端到端/采集延迟**。首轮 schema 1 只统计非负子集，有选择偏差，保留但不用于延迟结论。

## Windows D3D12 / DXGI

原始结果：[30 秒探针与内存采样](../../results/20261215-141326-p1-dxgi/)；[首轮 15 秒](../../results/20261215-140429-p1-platform/)。

- `DXGI_FEATURE_PRESENT_ALLOW_TEARING` 实测为 **true**，使用 flip-discard + `Present(0, ALLOW_TEARING)`。不支持 tearing 时代码回退 `Present(1, 0)`，本机未覆盖该硬件分支。
- 30.004 秒提交 4312 帧，**143.71 fps**；自动 resize 2 次完成，occluded Present 为 0，定时关闭和 GPU fence 释放完成，无 HRESULT 错误。
- CPU 填充 P50/P95/P99：**0.192/0.208/0.275 ms**。
- 命令提交至 fence 完成 P50/P95/P99/Max：**0.627/3.173/5.697/19.438 ms**。包含 CPU 调度与等待，不能称为 GPU timestamp 测量。
- Present 调用 P50/P95/P99：**0.100/0.189/0.238 ms**；帧间隔 P50/P95/P99：**6.944/6.946/6.967 ms**。
- Private bytes 预热后约 92.6 MB，resize 后约 93.3 MB；尾段基本持平。仅为 30 秒短测，不能据此宣称长稳无泄漏。GPU 等待尾延迟留待 P2/P4 并发优化。

## GPUI、权限与启动修复

两端均编译、启动并输出 window-opened 日志；Mac 另外记录首轮 render。Windows 实际观察并点击 Start/Stop，计时刷新与关闭正常；随后用户按 Escape 停止界面自动化，未继续该 UI 操作。Mac smoke 运行后自动退出，之后 `.app` 窗口常驻启动也通过。

Mac 工作目录按用户要求迁移至 **`/Users/edwinh/Projects/uuElite`**，应用为 `uuElite Capture Probe.app`。最初探针无窗口，双击运行后自动退出，造成“打不开”的感受；现在无参数打开 GPUI，带参数才运行无窗口探针。裸二进制不作为系统设置授权对象。

旧 ad-hoc 包更新后权限预检再次被拒绝；改为显式 identifier designated requirement，用户重新授权后，**重启短测、再构建/签名后的短测均成功**。该签名只供当前本地开发，非 Developer ID 发行方案。屏幕录制授权由用户本地完成，未修改 TCC 数据库。

Mac 只有 Command Line Tools，缺少 `metal` 命令：启用 GPUI `runtime_shaders`；采集 bindings 的 Swift compatibility 库通过 `xcrun --find swiftc` 定位并链接。对应失败与修复日志保留。

## 构建检查与后续阶段门

Windows 和 macOS 的 `cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets -- -D warnings`、`cargo test --locked --workspace` 均通过；现有核心测试 9/9、协议测试 4/4。新探针没有虚构单元测试，验证来自两平台实际运行。Rust 升级触发原核心一处 range-loop lint，改为等价 iterator/enumerate，协议语义不变。

构建、检查、Mac 启动与签名重建短测日志见 [最终检查归档](../../results/20261215-142628-p1-final-checks/)。该目录同时保留最初缺少离线 Metal 编译器和 Swift compatibility 链接失败的日志，最终通过与前期失败应按文件名区分，不覆盖原始材料。

本阶段满足“两端 GPUI 编译启动 + 平台能力实测报告”的退出标准。下一阶段为 **1080p60 BGRA 真实桌面直通**；P2 10–30 分钟稳定性、断线重连、会话清理和软件分段延迟均尚未完成，不提前进入 P3/P4。

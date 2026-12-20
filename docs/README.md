# 文档索引

Agent 开始任务时先阅读仓库根目录的 [AGENTS.md](../AGENTS.md)，再按任务查看下列资料。过程记录和架构决策统一放在 `docs/records/`，新增记录后同步更新本索引。

## 设计

- [系统设计摘要](design/system-overview.md)：目标场景、模块职责、初始技术假设和待验证项。
- [架构设计](design/architecture.md)：运行时数据流、组件职责、包/FEC/缓冲策略、安全边界和验证条件。
- [技术栈](design/technology-stack.md)：两端 GPUI 客户端、Rust 核心和各平台媒体 API 的分层与版本策略。
- [Roadmap](roadmap.md)：按依赖阶段安排工作、产物和退出标准。
- [PoC 实现执行计划（2026-12-14）](plans/2026-12-14-poc-implementation-plan.md)：面向执行的分阶段 PoC 计划（P0–P4），覆盖协议 v1、平台探针、低档位纵向切片、12 bpp 编解码与 4K144 验收。

## 协议

- [视频传输协议 v1](protocol/video-transport-v1.md)：P0 冻结草案，定义 32 字节公共包头、Hello/HelloAck/Nack 线格式及会话与有界重传语义。
- [12 bpp 编解码规范 v1](protocol/codec-12bpp-v1.md)：P3 冻结规范，定义 8×1 96-bit（3×`u32` LE）块布局、Ramp16/YCoCg-R DPCM/DirectRgbEscape 模式与跨语言确定性选择规则。
- [交互协议 v2](protocol/interaction.md) 规定 TCP 47002 键鼠帧、扫描码、会话校验、心跳与释放规则。
- [音频协议 v1](protocol/audio-v1.md) 规定 UDP 47003 的 5 ms 双声道 PCM 包和采集、播放边界。

## 过程记录

- [USB NCM 巨帧复测（2026-12-20）](records/2026-12-20-usb-ncm-jumbo.md) 记录 Windows 协商 MTU 16000 与 4K60 对照结果。两轮实测 60.00 和 59.95 fps，完整发送的 7,806 帧均成功拼齐。
- [USB NCM 视频传输实验（2026-12-19）](records/2026-12-19-usb-ncm-stream.md) 记录实验分片格式、平台接口及 4K60 全帧实测。固定 60 秒呈现 59.58 fps，软件延迟 P50 为 27.83 ms，丢片率为 0.0688%。
- [USB NCM 单向吞吐实测（2026-12-19）](records/2026-12-19-usb-ncm-throughput.md) 记录 Mac 设备模式、Windows WinUSB 接收、两轮 30 秒无丢帧结果和不限速丢帧情况。
- [Windows 视频等比呈现和前台键盘（2026-12-18）](records/2026-12-18-video-viewport-raw-keyboard.md) 记录黑边坐标、Raw Input 与系统快捷键边界。
- [串流分辨率与动态换档（2026-12-18）](records/2026-12-18-stream-resolution.md) 记录原生尺寸、档位上限、兼容性及双端换档流程。
- [Windows 音频端口授权（2026-12-18）](records/2026-12-18-audio-firewall.md) 记录 UDP 47003 无包排查、UAC 请求及规则作用范围。
- [双击启动、CGDisplayStream 和独立音频（2026-12-18）](records/2026-12-18-displaystream-audio.md) 记录采集兼容性、IOSurface 生命周期及独立音频路径。
- [控制界面与 TCP 键鼠回传（2026-12-18）](records/2026-12-18-control-ui-tcp-input.md) 记录 uulan 界面移植、键盘映射、协议升级和验证范围。
- [macOS 发送端 CPU/GPU 功耗优化与鼠标控制记录（2026-12-15）](records/2026-12-15-macos-power-optimization.md)：引入零拷贝 `MTLBuffer` + `sendmsg_x(25)`、零自旋 Pacing、`R32Uint` 编码、元数据级 `dirtyRects` 增量 Slice 及 UDP 47002 反向鼠标控制；实测日常桌面 M4 SoC 功耗仅 **0.453 W**（GPU 0.088 W），144 Hz 动画场景整颗 SoC 从 12.12 W 降至 **6.99 W（-42.3%）**，且 143.25 fps 切换无卡顿、0.5% 丢包恢复率 99.45%。
- [P4 4K144 12 bpp 接入与 PoC 最终验收报告（2026-12-15）](records/2026-12-15-poc-acceptance.md)：接入 `Block12bppV1` 与 6 档位动态协商、macOS 3 槽异步 Metal 流水线及日常持久化 JSONL 日志；完成 1080p60→4K144 阶梯调优、4K144 0.5% 丢包+故障演练（99.40% 恢复）及 30 分钟连续 4K144 烤机（143.34 fps / 14.30 Gbps / 2.04 亿包 0 过期 0 错 / 内存平稳）。
- [P3 12 bpp 编解码 CPU Oracle 与 Metal/HLSL 实测（2026-12-15）](records/2026-12-15-p3-codec-12bpp.md)：冻结 `Block12bppV1` 规范与零依赖 CPU Oracle，Metal 编码（含 `CVMetalTextureCache` 零拷贝）与 D3D12 HLSL 解码（含 32 Slice 局部更新）均达成 0 bit 差异；4K 合计 GPU 耗时实测 1.52–2.21 ms（超 `<0.5 ms` 初稿估算但远低于 4K144 帧周期）。
- [P2 热路径瓶颈与呈现停顿修复记录（2026-12-15）](records/2026-12-15-p2-bottleneck-fixes.md)：消除 `Mutex` 优先级反转、144 Hz UI 快照抖动与轮询唤醒，解耦 Win32 消息/2 槽异步 D3D12 呈现并提速 pacing 至 1400 MB/s；Windows 上传延迟 P50 2.536→0.402 ms、P99 9.088→0.571 ms，Mac CPU 68.8%→44.0%。
- [P2 真实桌面直通链路实测（2026-12-15）](records/2026-12-15-p2-desktop-stream.md)：release 1080p BGRA 57.5 fps、真实雷电拔插自动恢复、丢包恢复、GPUI 字体修复和 10 分 29 秒长稳；P2 通过，严格 60 fps 尚未达到。
- [P2 低档位直通会话边界（2026-12-15）](records/2026-12-15-p2-session-boundaries.md)：1080p60 原始 BGRA、Hello/心跳与清屏重连、有界跨线程交接、预分配与软件计时约定；已实现。

- [P1 平台探针边界与测量约定（2026-12-15）](records/2026-12-15-p1-platform-boundaries.md)：GPUI 版本、平台 FFI、窗口分离、计时口径与 Mac 应用授权/启动约定。
- [P1 平台探针与 GPUI 实测（2026-12-15）](records/2026-12-15-p1-platform-probes.md)：六组 BGRA/l10r 真采集、DXGI tearing/144 Hz 提交、两端 UI 构建启动、Mac 授权与可见窗口修复；P1 通过，尚未验证 4K144。

- [项目骨架与模块边界（2026-12-14）](records/2026-12-14-project-scaffold.md)：初始目录结构、Rust 与原生模块职责和待定接口。
- [架构设计与 Roadmap（2026-12-14）](records/2026-12-14-architecture-roadmap.md)：记录如何将方案整理成可验证架构和阶段门。
- [GPUI 客户端技术栈与交互协议占位（2026-12-14）](records/2026-12-14-gpui-stack.md)：记录两端 UI 框架决定和空白协议文档入口。
- [工具脚本目录约定（2026-12-14）](records/2026-12-14-tools-organization.md)：按职责域将脚本集中放入 `tools/`，并保持结果目录稳定。
- [Thunderbolt 网桥基线测速（2026-12-14）](records/2026-12-14-thunderbolt-baseline.md)：已有实测结果、测试方向和结果限制。
- [目标档 UDP 压测与 MTU 调优（2026-12-14）](records/2026-12-14-network-target-baseline.md)：9000 MTU 对齐、目标码率探测结果和当前未通过结论。
- [原始以太网帧探测（2026-12-14）](records/2026-12-14-raw-ethernet-probe.md)：初轮 Mac pcap 注入与 Windows Npcap 时序未对齐记录（已被下条完整复测替代）。
- [原始 Ethernet II 巨帧带宽与丢包实测（2026-12-14）](records/2026-12-14-raw-ethernet-throughput.md)：同步 L2 穿透确认、帧长 PPS 缩放、9014B 目标档 3×30s 零丢包与 1000 Hz 反向控制并发实测。
- [MTU 16000 平滑 Pacing UDP 压测与延迟实测（2026-12-14）](records/2026-12-14-udp-mtu16000-baseline.md)：15,972B 零特权纯 UDP 达到 18.96 Gbps 链路上限（99.85%）、14.76–17.7 Gbps 30s 零丢包及 0.17–0.42 ms 双向控制/NACK RTT。
- [传输层最终决策方案（2026-12-14）](records/2026-12-14-transport-final-decision.md)：正式定案采用 MTU 16000 零特权平滑 UDP + 限时 NACK，冻结核心传输参数并放弃 Raw Ethernet 主路径。
- [P0 跨机 UDP/NACK 吞吐与零完成帧问题修复及实测（2026-12-15）](records/2026-12-15-p0-udp-nack-fix.md)：定位并修复虚假 NACK 风暴、帧超时、Pacer 相位漂移、热路径分配与 Windows stderr 阻塞问题，在无 relay 直连 60s 14.80 Gbps 实测中达到 99.46% NACK 恢复率与内存零增长。

## 记录规范

使用 `YYYY-MM-DD-topic.md` 命名。记录应包含背景、做出的决定或观察、证据来源、限制和后续动作。区分目标、估算和实测；需要保留的原始结果放在 `results/`，文档记录链接到它们，不复制或覆盖原始数据。

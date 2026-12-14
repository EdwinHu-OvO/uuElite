# uuElite PoC 实现执行计划（交付 Astra 执行）

日期：2026-12-14  
前置依据：[AGENTS.md](../../AGENTS.md)、[架构设计](../design/architecture.md)、[技术栈](../design/technology-stack.md)、[Roadmap](../roadmap.md)、[传输层最终决策方案](../records/2026-12-14-transport-final-decision.md)。

---

## 1. PoC 目标、范围与非目标

### 目标
在当前 Thunderbolt / USB4 直连双机环境（Mac 发送 → Windows 接收）上，基于已定案的 **MTU 16000 零特权平滑 UDP + 限时 NACK** 传输方案，分阶段打通一条可实测、可复现的端到端低延迟桌面串流主路径，最终在目标设备上验证从低档位实时画面逐步扩展到 4K144 近无损编解码的可行性。

### 本次 PoC 明确包含
1. **Rust 平台无关核心**（`crates/stream-protocol`、`crates/stream-core`）：线协议 v1、会话协商状态机、Slice 分片与重组、平滑 Pacer（`max_catchup_us = 20`）、有界发送环与限时 1-RTT NACK 恢复、延迟与丢包统计。
2. **平台探针与最小 GPUI 控制面**（`platform/macos`、`platform/windows`）：ScreenCaptureKit 真实输出探测、Windows 独立原生 D3D12 + DXGI 低延迟呈现窗口、两端锁定版本的最小 Rust + GPUI 控制界面。
3. **真实桌面纵向切片**：先以未压缩/轻量直通低档位打通真实桌面实时显示，再接入 12 bpp CPU Oracle + Metal 编码 / HLSL 解码，最终逐档拉升至 4K144 实测并出报告。

### 明确不在本次 PoC 范围内（严禁顺手扩散）
- Windows → macOS 键鼠远控输入注入（留待 R6，保持 [interaction.md](../protocol/interaction.md) 空白）。
- `CGVirtualDisplay` 虚拟显示器创建（PoC 直接采集 Mac 现有显示器）。
- 音频、文件传输、自动发现（PoC 显式配置对端 IP 与端口）、静止 Slice 哈希跳过。
- Raw Ethernet（BPF / Npcap）、macOS 私有 `sendmsg_x`、Windows Winsock RIO（先跑标准 POSIX/Winsock，仅在剖析证明瓶颈时单独立项优化）。

---

## 2. 固定实验环境与已定案参数

Astra 可直接复用当前已验证的双机环境：

- **远程 Mac（发送端）**：`ssh -i ~/uuelite edwinh@edmacbook-air.lan`
  - 硬件/系统：`Mac16,12`（Apple M4），macOS 27.2.1（Build `26B131`）
  - 雷电网桥：`bridge0` / `en1` / `en2`，IP `169.254.161.184`，**MTU 16000**
- **本地 Windows（接收端）**：
  - 硬件/系统：AMD Ryzen 9 9900X，Windows 11 `10.0.26300`
  - 雷电网卡：`以太网 5`（`Thunderbolt(TM) Networking`，20 Gbps），IP `169.254.40.73`，驱动 `MTUSIZE = 65344 Bytes`
- **已定案传输参数**（详见 [传输层最终决策方案](../records/2026-12-14-transport-final-decision.md)）：
  - IPv4 UDP（视频端口 + 控制/NACK 端口分离），强制 `IP_DONTFRAG = 1`
  - 默认最大 UDP 载荷 `15,972 B`（可通过会话握手降档至 `8,972 B` 或 `1,472 B`）
  - Mac `SO_SNDBUF = 4 MiB`；Windows `SO_RCVBUF = 64 MiB` + 接收线程 `THREAD_PRIORITY_HIGHEST`
  - 发端平滑 pacing：`max_catchup_us = 20 µs`（超 20 µs 调度延迟则重置 pacing 时钟，严禁追赶突发）
  - 容错：限时 1-RTT NACK（按 Slice/帧截止时间终止，不阻塞新帧）；单 XOR 奇偶包保留协议字段与开关，默认可先关闭或按需开启

---

## 3. 全局工程约束（Astra 必须严格遵守）

1. **Workspace 边界**：
   - `crates/stream-protocol` 与 `crates/stream-core` 保持 `unsafe_code = "forbid"`，严禁引入任何 macOS / Windows 平台 SDK 依赖。
   - 平台采集、Metal、D3D12/DXGI、OS socket 调优放 `platform/macos` 与 `platform/windows`；优先使用 Rust bindings，仅在 bindings 缺失或不安全时增加极窄 C ABI native shim（禁止 panic 跨 FFI）。
2. **有界内存与最新帧优先**：
   - 严禁使用无界 channel / 无界队列。发送重传环最多保留 2–3 帧，接收组装槽最多保留 2–3 帧；超截止时间的 Slice/帧立即淘汰并计数，不得阻塞新帧。
3. **先写规范再写位布局**：
   - 实现线协议包头前先落盘 `docs/protocol/video-transport-v1.md`；实现 12 bpp 编码前先落盘 `docs/protocol/codec-12bpp-v1.md`。
4. **实测与归档纪律**：
   - 严禁修改、覆盖或清理既有 `results/` 目录内容；每次实测输出写入新的带时间戳子目录。
   - 禁止将估算或单次短测写成已达标能力；每个 Phase 完成后运行构建/测试，并在 `docs/records/` 留下简短记录、更新 `docs/README.md`。

---

## 4. 分阶段执行路线（P0 → P4）

```mermaid
flowchart LR
  P0[P0 协议 v1 + Rust 核心 + 跨机 UDP/NACK] --> P1[P1 平台探针 + GPUI 壳]
  P1 --> P2[P2 真实画面低档位纵向切片]
  P2 --> P3[P3 12 bpp CPU Oracle + Metal/HLSL]
  P3 --> P4[P4 4K144 联调与 30min 长稳验收]
```

### Phase P0：线协议 v1、Rust 核心状态机与跨机 UDP/NACK 验证

**目标**：在不依赖任何采集/GPU 代码的前提下，把“协议 + Slice 分包/重组 + 平滑 pacing + 限时 NACK”在纯 Rust 中写牢，并在真实双机雷电 MTU 16000 链路上跑通 4K144 等效速率的合成帧压测。

**具体任务**：
1. **编写协议规范** `docs/protocol/video-transport-v1.md`：
   - 明确网络字节序（Big-Endian）、整数宽度、最大包长上限、未知版本/保留位/非法长度/旧 `session_id` 处理规则。
   - 定义固定 **32-byte 公共包头**（示例布局，可在文档定稿时微调但须冻结）：
     - `magic: [u8; 4]`（`"UUE1"`）
     - `version: u8`（`1`）、`msg_type: u8`（`Hello`, `HelloAck`, `VideoData`, `VideoParity`, `Nack`, `Heartbeat`, `Goodbye`）、`flags: u16`
     - `session_id: u32`、`config_epoch: u16`、`payload_len: u16`
     - `frame_id: u32`、`slice_id: u8`、`pkt_idx: u8`、`slice_pkt_count: u8`、`reserved: u8`
     - `tx_timestamp_us: u64`（发送端单调时钟微秒）
   - 定义 `Hello` / `HelloAck` 载荷：协议版本、协商像素格式与编解码档（含 `RawPassthrough` 与 `Block12bppV1`）、分辨率、目标帧率、Slice 几何、`max_udp_payload`（默认 15972）、`max_catchup_us`（默认 20）、是否启用 NACK/XOR。
   - 定义 `Nack` 载荷：`frame_id`、`slice_id`、缺失包位图 `missing_mask: u64`（支持单 Slice 最多 64 包，16000 MTU 下仅需 25 包，绰绰有余）。
2. **实现 `crates/stream-protocol`**：
   - 无拷贝/低拷贝解析与序列化，完整边界校验；
   - 覆盖单元测试：合法包往返、截断包、非法 magic/version、长度溢出、位图边界与畸形输入。
3. **实现 `crates/stream-core`**：
   - 会话状态机：`Idle → Connecting → Negotiating → Streaming → Degraded / Stopped`。
   - **发送核心**：Slice 分包器 + 固定容量发送环（最近 3 帧，支持按 `(frame_id, slice_id, pkt_idx)` O(1) 查找供 NACK 补发）+ 平滑 Pacer（`max_catchup_us = 20 µs`）。
   - **接收核心**：固定容量在途帧槽（最多 3 帧）+ Slice 位图重组 + 缺包触发限时 NACK（每 Slice 同一缺口最多请求 1 次，且仅在剩余截止时间 > 2×RTT 时发送 NACK）+ 超时淘汰与统计。
   - 单元测试覆盖：乱序、重复、`frame_id` 回绕、旧 `session_id` 丢弃、受控丢包 NACK 恢复、超时不阻塞新帧。
4. **跨机合成帧 CLI 验证器**（可放 `tools/network/` 或 `crates/` 独立 example，不引入平台媒体 SDK）：
   - Mac 端生成 4K144 等效大小的合成帧（~12.44 MB/帧、32 Slice、每 Slice 25 包、15,972B UDP），以 14.76 Gbps 经真实雷电链路发往 Windows 接收端，验证真实 NACK 往返与内存稳态。

**退出标准**：
- `cargo fmt --check`、`cargo clippy`、`cargo test` 全通过。
- 真实双机 60 秒合成帧 14.76 Gbps 实测：无内存持续增长；人工注入 0.5% 随机/突发丢包时，NACK 恢复率 > 99% 且不引发帧队列积压。

---

### Phase P1：R0 平台能力探针与两端最小 GPUI 控制壳

**目标**：逐一扫清 macOS 采集、Windows 独立 DXGI 呈现与两端 GPUI 集成的系统 API 风险，不留未验证假设。

**具体任务**：
1. **macOS ScreenCaptureKit 实测探针**（`platform/macos`）：
   - 采集 Mac 现有主显示器，实测并记录：
     - 实际可用的像素格式（至少验证 `BGRA8` 与 10-bit `ARGB2101010LEPacked` / `l10r`）；
     - 实际输出色彩空间/传递函数、回调帧率分布（P50/P95/P99）、`queueDepth`（3–5）对延迟和丢帧的影响；
     - `IOSurface` 锁定/映射成 Metal 纹理的耗时。
   - 如触发 macOS 屏幕录制权限弹窗，提示用户在 Mac 本地桌面完成一次授权。
2. **Windows D3D12 + DXGI 独立呈现探针**（`platform/windows`）：
   - 创建独立原生 Win32 呈现窗口 + D3D12 Device + DXGI SwapChain（查询 `DXGI_FEATURE_PRESENT_ALLOW_TEARING`，支持则开启 tearing、否则自动回退同步）。
   - 用 CPU/上传堆生成移动色块测试图，实测 144 Hz 下上传 → GPU fence → `Present` 耗时和稳定性，处理窗口 resize 与关闭生命周期。
3. **两端最小 GPUI 控制窗口**：
   - 在 Cargo workspace（或独立客户端 crate）锁定同一 `gpui` / `gpui_platform` 版本或上游 commit，分别在 macOS 和 Windows 编译运行最小控制窗口（显示连接配置、启动/停止按钮、实时状态指标面板）。
   - **明确 PoC 窗口集成边界**：Windows 接收端采用 **“GPUI 控制窗口 + 独立原生 DXGI 视频呈现窗口”** 分离模式（避免在 PoC 阶段把 4K144 DXGI 纹理强塞进 GPUI 控件树）；Mac 发送端 GPUI UI 上下文与媒体编码 Metal Device 独立持有，互不争抢锁。

**退出标准**：
- macOS 与 Windows 两端 GPUI 控制窗口均编译并启动通过。
- 在 `docs/records/` 输出 P1 平台探针实测报告（设备矩阵、ScreenCaptureKit 实测像素格式/刷新率、DXGI tearing 实测状态、GPUI 锁定版本）。

---

### Phase P2：首个真实桌面纵向切片（低档位直通：Mac 桌面 → Windows DXGI 实时显示）

**目标**：在引入自定义 GPU 编解码之前，先用低档位未压缩/轻量直通格式打通全链路，验证采集、传输、NACK、上传、呈现、断线恢复和 GPUI 控制的端到端协同。

**具体任务**：
1. 选择双方稳定支持的低档位直通格式（推荐 **1080p60 BGRA8**，带宽约 3.98 Gbps，远低于 14.76 Gbps 上限；或按 P1 探针选定）。
2. **Mac 发送端打通**：ScreenCaptureKit 回调 → 读取帧缓冲 → 交由 `stream-core` 切 Slice 并经 MTU 16000 UDP + `max_catchup_us=20` 发送；同进程监听反向 NACK/心跳端口并即时补发。
3. **Windows 接收端打通**：高优 Winsock 线程收包（`SO_RCVBUF = 64 MiB`）→ `stream-core` 重组与限时 NACK → Slice/帧完成即写入有界 D3D12 上传槽 → 拷贝至呈现纹理 → DXGI 窗口 Present。
4. **接入 GPUI 控制面**：两端 GPUI 界面展示实时连接状态、FPS、码率、丢包率、NACK 触发/恢复数、分段软件延迟，并支持一键启停与显式重连。
5. **故障与边界测试**：测试网线/网络断开重连、强制关闭对端进程、窗口缩放、受控丢包注入，确认不卡死线程、不泄漏内存、不残留旧会话画面。

**退出标准**：
- Mac 真实桌面在 Windows 原生 DXGI 窗口流畅实时显示。
- 连续运行 **10–30 分钟**无内存增长、无帧积压；断线重连干净恢复；记录分段软件延迟（采集回调 → 发包完成、收包完成 → 上传完成 → Present 返回）。

---

### Phase P3：12 bpp 近无损编解码 CPU Oracle + Metal 编码 / HLSL 解码

**目标**：按“规范 → CPU 黄金参考 → 两端 GPU 对齐”的严格顺序实现目标 8×1 96-bit（12 bpp）近无损编解码，避免两端 shader 语义漂移。

**具体任务**：
1. **冻结编码规范** `docs/protocol/codec-12bpp-v1.md`：
   - 写清 96-bit（3×`uint32`）每 bit 布局、字节序、10-bit RGB ↔ YCoCg-R 整数变换与取整规则、ZigZag 与算术/逻辑移位语义、模式定义（一般 DPCM / 纯色 / 双色等）。
   - **明确越界逃逸/fallback 策略**：任何残差超出 `shift=0..3` 与模板位宽时，必须有确定性的逃逸编码或高量化降级，严禁静默截断。
2. **Rust CPU Reference Oracle**（`crates/stream-protocol` 或新增 `crates/stream-codec`，`unsafe_code = "forbid"`）：
   - 实现纯 CPU 编码器与解码器；
   - 生成黄金测试向量集：覆盖高对比锐利文字/IDE 界面、渐变、高频随机噪点、极值色、每个模板/shift 边界与逃逸分支。
3. **macOS Metal Compute 编码器**（`platform/macos`）：
   - 直接以 ScreenCaptureKit 提供的 `IOSurface`（经 `CVMetalTextureCache` 零拷贝绑定为 `MTLTexture`）为输入，按 32 Slice 输出压缩字节流到有界共享缓冲槽。
4. **Windows D3D12 HLSL Compute 解码器**（`platform/windows`）：
   - 将重组完成的压缩 Slice 上传至 D3D12 上传堆，Compute Shader 解码直接写入目标呈现纹理（支持按 Slice 局部更新，超时的 Slice 保留上一帧该区域画面）。
5. **一致性与性能验收**：
   - Metal 编码输出与 CPU Oracle **逐位比对 100% 一致**；HLSL 解码输出与 CPU Oracle **逐位比对 100% 一致**；
   - 实测 4K（3840×2160）单帧 Metal 编码耗时 + D3D12 HLSL 解码耗时（候选目标合计 `< 0.5 ms`），并输出文字/游戏语料的 PSNR / 最大像素误差报告。

**退出标准**：
- 两端 GPU shader 与 CPU Oracle 在全量黄金向量和随机样本上 **0 bit 差异**。
- 实测画质与 GPU 耗时均达标并归档报告；若候选 12 bpp 算法无法同时满足画质和耗时，必须停在此处记录问题并调整格式/档位，不得强行跳过。

---

### Phase P4：4K144 全链路提档联调与 PoC 验收

**目标**：将 P3 编解码接入 P2 纵向切片，逐档拉升至 3840×2160 @ 144 Hz（12 bpp 约 14.33 Gbps 有效载荷，单帧 32 Slice × 25 包 = 800 包），完成端到端性能与长稳验收。

**具体任务**：
1. 逐档提速验证：`1080p60 → 1440p120 → 4K60 → 4K120 → 4K144`，每次只调单一瓶颈（采集队列深度 / Metal 同步 / Pacing / NACK 阈值 / D3D12 上传与 fence / DXGI Present），记录前后数据对比。
2. 执行 **30 分钟持续运行验收**（4K144 或硬件实测最高稳定档），同步采集：
   - 有效帧率与码率；
   - 原始丢包率、NACK 触发次数与恢复成功率、不可恢复 Slice 超时率；
   - 软件分段延迟（P50 / P95 / P99 / Max）及 GPU 编码/解码耗时；
   - CPU 占用率与内存高水位（确认有界无泄漏）；
   - 重启/热插拔后 Mac 16000 MTU 状态验证与客户端提示。
3. 如实测中发现标准 Winsock `recv()` 在 4K144 并发渲染下出现 CPU/丢包瓶颈，再在此阶段评估开启 Winsock RIO 或单 XOR 辅助，并做前后对照测量。

**退出标准**：
- 输出最终 PoC 验收报告至 `docs/records/YYYY-MM-DD-poc-acceptance.md`，更新 `docs/README.md`，所有原始日志与测量数据归档于 `results/` 新目录。
- 报告中严格区分“实测已达成能力”与“未达成项/已知限制”。

---

## 5. 给 Astra 的启动检查清单

开始执行 Phase P0 前，请先确认：
1. 阅读仓库根目录 [AGENTS.md](../../AGENTS.md) 与 [docs/README.md](../README.md)。
2. 确认本地 `cargo check --workspace` 与 `ssh -i ~/uuelite edwinh@edmacbook-air.lan "ifconfig bridge0 | grep mtu"`（应为 `mtu 16000`）正常。
3. 严格按 **P0 → P1 → P2 → P3 → P4** 顺序推进；每完成一个 Phase，汇报改动文件、构建/测试命令及实测结果后再进入下一阶段。

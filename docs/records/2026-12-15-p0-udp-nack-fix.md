# P0 跨机 UDP/NACK 吞吐与零完成帧问题修复及实测（2026-12-15）

## 背景

在 Phase P0 初版验证中，双机实测出现三类问题：

1. Windows 雷电网卡（`以太网 5`）处于 `Public` 网络配置文件，在非交互式终端后台拉起新编译的 `poc-udp-runner.exe` 时无法触发 Windows 防火墙交互式授权弹窗，导致直连收不到入站包（`results/20261214-234233-p0-rust-10s-smoke`），测试临时退回到 PowerShell 用户态转发（`tools/network/Start-PocUdpRelay.ps1`）。
2. Relay 10s 测试（`results/20261214-235424-p0-rust-10s-relay-smoke`）仅跑出约 **13.40 Gbps**，接收端 `completed_frames = 0`、`nack_recovered_slices = 0`。
3. 此前直连 60s 0.5% 注入丢包测试（`results/20261214-230950-p0-cross-machine-60s-drop5permille`）发端被拖慢至 5.68 Gbps，接收端产生 440,867 次 NACK 且 `completed_frames = 0`。

经核查，Windows 本机防火墙已存在针对 `D:\projects\uuelite\target\release\poc-udp-runner.exe` 的 `Private, Public` 入站允许规则，因此本次按原计划采用 **Mac → Windows 直连（无 relay）** 完成修复与验收（同时保留并优化了 `Start-PocUdpRelay.ps1` 仅作极端受限环境备用）。

## 根因与修复

### 1. `crates/stream-core/src/lib.rs`

- **过早触发 NACK 风暴**：原 `FrameSlot` 在收到第 0 个 Slice 的首包时，将全部 32 个 `SliceSlot.first_seen` 预初始化为帧起始时间 `t0`。由于单个 Slice 发送耗时约 211 µs（14.76 Gbps）已超过 `round_trip = 200 µs`，导致第 `1..31` 号 Slice 刚到第 0 包就立即触发虚假 NACK，不仅制造 2–3× 流量放大，还提前耗尽了“每 Slice 最多 1 次 NACK”的配额，使真实丢包无法再补发。
  - **修复**：改为惰性记录各 Slice 的 `first_seen` / `last_seen`；仅在后续 Slice/新帧越过当前 Slice（带 2 包/四分之一 RTT 乱序宽限）或当前 Slice 真正空闲超过 `round_trip` 时发送 NACK，同时支持整片丢包的 NACK 恢复。
- **帧截止时间固定于首包导致中途淘汰**：原 `FrameSlot.deadline = t0 + slice_deadline (8 ms)` 在帧尚未传完或遇抖动时直接淘汰活跃帧（低码率探测甚至 100% 淘汰），且 `oldest_slot` 淘汰未计入 `expired_frames`。
  - **修复**：接收新包时刷新帧活跃截止时间，同时保留每 Slice 自身的 `slice_deadline` 校验与最多 3 帧的 `max_frames` 硬上限，并在满槽淘汰时准确递增 `expired_frames`。
- **Pacer 相位漂移**：原 `Pacer::schedule` 使用 `send_at = previous.max(now); next_send_at = Some(send_at + interval)`，每次微小调度/自旋超调都会永久拖慢平均码率。
  - **修复**：在 `now <= previous + max_catchup` 时按 `previous + interval` 推进，保持长期码率锁定且不超过 `max_catchup_us = 20 µs` 突发上限。
- **收发热路径堆分配与拷贝抖动**：
  - 发送侧将 `PacketBytes` 改为 `Arc<Vec<u8>>`（消除 `Arc::<[u8]>::from(Vec)` 二次拷贝），用固定 O(1) Slice 索引表替换 `HashMap<(u8, u8), usize>`，新增 `packetize_slice_into` 与 `SendRing::insert_arc -> Option<Arc<StoredFrame>>` 支持整帧缓冲池复用。
  - 接收侧将 `SliceSlot` 改为每槽连续 staging 缓冲 + `free_slots` / `free_payloads` 复用池（`Receiver::recycle_frame_buffer`），稳态下零每包/每帧堆分配。

### 2. `tools/network/poc-udp-runner/src/main.rs`

- **发送端双线程流水线 + 缓冲回收**：独立生产者线程复用预分配合成帧和单块 12.47 MB 打包缓冲；被 `SendRing` 淘汰的 `Arc<StoredFrame>` 经通道回收到生产者线程释放/复用，避免在 macOS pacing 线程上触发 `mach_vm_allocate`/`mach_vm_deallocate` 抖动。同时修正发送端控制 socket 使用 `SO_RCVBUF = 4 MiB`、设置 50 ms 超时并输出重传/NACK 计数。
- **接收端热路径与卡顿修复**：
  - 实测抓包追踪发现：在 Windows 上重定向 stderr 后，原接收循环每 100,000 包调用一次同步 `eprintln!()` 会触发约 350–550 ms（连续 50 ms 切片）的文件 I/O / 安全过滤阻塞，直接撑爆 64 MiB `SO_RCVBUF` 并丢失数百帧。已将热循环进度打印改为默认关闭（可通过 `--verbose-progress` 按需开启）。
  - 增加 Windows 接收线程 `THREAD_PRIORITY_HIGHEST`、复用 `control.connect()` 栈上 NACK 编码、使用 `video.recv()`、完成帧逐 Slice 校验并立即回收缓冲。
  - 修复 `FrameComplete` 组装后再读取 `Instant::now()` 传给 `poll_nacks` 引发的约 800 µs 时钟跳变误判，重复包从 914 降至 14（712 万包中占比 0.0002%）。

### 3. `tools/network/Start-PocUdpRelay.ps1`（备用路径）

- 将原托管 `Socket.ReceiveFrom/SendTo`（每包分配 `IPEndPoint`、默认 64 KiB `SendBufferSize`、普通线程优先级）升级为 `ws2_32.dll` P/Invoke 零分配转发（已连接 socket、64 MiB 收发缓冲、`ThreadPriority.Highest`），但主验收路径不再依赖 relay。

## 测量环境与方法

- **发送端**：MacBook Air M4（`Mac16,12`，macOS 27.2.1 / `26B131`），`bridge0` IP `169.254.161.184`，MTU `16000`，`SO_SNDBUF = 4 MiB`，`IP_DONTFRAG = 1`。
- **接收端**：Windows 11（`10.0.26300`，Ryzen 9 9900X），`以太网 5`（Thunderbolt Networking 20 Gbps）IP `169.254.40.73`，IPv4 `NlMtu = 16000`、驱动 `MTUSIZE = 65344`，`SO_RCVBUF = 64 MiB`，`THREAD_PRIORITY_HIGHEST`，**直连无 relay**。
- **验证负载**：合成 4K144 12 bpp 等效帧（`12,441,600 B/帧`，32 Slice × 25 包，最大 UDP 载荷 `15,972 B`，`max_catchup_us = 20`），目标发端 UDP 速率 `14.76 Gbps`。
- **方法与限制**：
  - `--drop-permille 5` 在接收应用层对所有到达的数据报（含重传包本身）施加约 0.5% 随机丢弃，不模拟底层网卡/物理层突发丢包；被二次注入丢弃的重传包受协议“每 Slice 最多 1 次 NACK”约束将自然触发该帧淘汰（约 `0.5% × 重传包数`）。
  - 当前为合成帧验证，尚未接入 macOS ScreenCaptureKit 采集、Metal/HLSL 编解码与 Windows DXGI 呈现。

## 验证结果

### 代码与单元测试

- `cargo fmt --all -- --check`：通过
- `cargo clippy --workspace --all-targets -- -D warnings`：通过（0 警告）
- `cargo test --workspace`：Windows 与 macOS 均通过（`stream-protocol` 4/4，`stream-core` 9/9，含多 Slice 顺序零误 NACK、整片/尾部丢包恢复、Pacer 抖动保速、满槽淘汰计数回归测试）

### 跨机直连实测对比（目标 14.76 Gbps，MTU 16000）

| 轮次与归档目录 | 模式与条件 | 发端速率 (UDP / Payload) | 收端速率 (UDP) | 链路丢包 | 完成校验帧 (`corrupt=0`) | NACK 恢复率 (Packet / Slice) | 备注 |
|---|---|---:|---:|---:|---:|---:|---|
| 修复前 `20261214-235424-p0-rust-10s-relay-smoke` | Relay，10s，0.5% drop | 13.43 / 13.40 Gbps | —（收 575k/1078k 包） | 大量转发溢出 | `0` | `0%` / `0%` | Relay 缓冲堆积 + 虚假 NACK + 帧超时 |
| 修复后 `20261215-002448-p0-direct-10s-drop0` | 直连，10s，0% drop | 14.684 / 14.654 Gbps | 14.718 Gbps | `0 / 1,178,600` (0%) | `1,473 / 1,473` | `100%` (16/16) / `100%` (1/1) | `stale=0, dup=0`，尾帧因 10s 截断计 `expired=1` |
| 修复后 `20261215-002501-p0-direct-10s-drop5permille` | 直连，10s，0.5% drop | 14.657 / 14.627 Gbps | 14.815 Gbps | `0 / 1,187,322` (0%) | `1,444` (144.5 fps) | `96.76%` / `99.22%` | 修复 `poll_nacks` 时钟跳变前 |
| **终版 `20261215-002719-p0-direct-60s-drop5permille-final`** | **直连，60s，0.5% drop** | **14.723 / 14.693 Gbps** | **14.802 Gbps** | **`0 / 7,121,311` (0%)** | **`8,680` (144.7 fps)** | **`99.46%` (35,194/35,385) / `99.47%` (33,147/33,325)** | **`dup=14, stale=0, parse_err=0`，60s 内存持平** |

### 60 秒内存稳态（`results/20261215-002719-p0-direct-60s-drop5permille-final/receiver-memory.csv`）

- 预热完成（`t = 4s`）：WorkingSet `62,816,256 B`（59.91 MiB），Private `52,932,608 B`（50.48 MiB）
- 60 秒结束（`t = 62s`）：WorkingSet `62,758,912 B`（59.85 MiB），Private `52,834,304 B`（50.39 MiB）
- 期间吞吐约 **110.98 GB**，内存无增长，帧队列无积压。

## 结论与下一步

Phase P0 全部退出门槛已在真实 Mac → Windows 雷电直连链路（无 relay）上通过。下一步可按 [PoC 实现执行计划](../plans/2026-12-14-poc-implementation-plan.md) 进入 Phase P1（macOS ScreenCaptureKit 探针、Windows 独立 D3D12/DXGI 呈现探针与两端最小 GPUI 控制壳）。

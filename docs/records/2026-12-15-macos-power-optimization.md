# macOS 发送端 CPU 与功耗优化记录（2026-12-15）

## 1. 背景与剖析定位

在 P4 `4k144-12bpp` 实测中，MacBook Air M4 整机运行时功耗接近 7 W。为避免盲目改动，先通过 macOS `top`、`ps -M` 与 `sample` 对 4K144 满载与静止桌面两种场景做线程级火焰剖析，定位出四个主要开销源：

1. **单包 `sendto()` 系统调用风暴 + P 核忙等自旋**（最大开销）：
   - 原实现按单包（15.9 KB）每秒调用约 115,000 次 `sendto()`，且包间通过 `std::hint::spin_loop()` 忙等；
   - 满载实测 `kernel_task` 占 **117.8% CPU**，`macos-capture-probe` 占 **73.5–103.1% CPU**（`sender` 线程 **88.2%**，`STIME=9.48 s` / `UTIME=7.77 s`，`471/529` 样本在 `__sendto`），合计消耗 **~2.06 核**。
2. **`metal-retire` 线程 1.79 GB/s 冗余全帧 CPU 拷贝**：
   - 每帧从共享 `MTLBuffer` 通过 `packetize_slice_into`（`_platform_memmove`）拷贝 12.44 MB 到 `StoredFrame` 仅为了拼接 32 字节包头；
   - `metal-retire` 占 **8.1% CPU**（`312/529` 样本在 `_platform_memmove`，约 4.1 ms/帧），并额外产生 3.58 GB/s 统一内存读写。
3. **静止桌面下 GPUI 5 Hz 重绘自触发 ScreenCaptureKit**：
   - 无动画（真实静止桌面）时，`poc-control` 仍按 200 ms（5 Hz）无条件刷新窗口，导致 ScreenCaptureKit 持续触发 **5.60 fps / 558 Mbps** 全帧 4K 编解码与发包，`macos-capture-probe` 仍占 **9.9% CPU（POWER 21.3）**、`kernel_task` 占 **14.9%**。
4. **空闲高频轮询唤醒**：
   - `sender()` 空闲时按 `1 ms`（1000 Hz）超时轮询 `take_tx_wait`，`capture_loop` 按 `20 ms`（50 Hz）轮询 `rt.enabled`。

## 2. 实施改动

- **零拷贝共享 `MTLBuffer` 散射发送**（`crates/poc-session/src/lib.rs`、`platform/macos/src/codec.rs`、`platform/macos/src/streaming.rs`）：
  - 在 `poc-session` 中引入平台无关、零 `unsafe` 的 `FrameBacking`、`ZeroCopyTxFrame`、`PacketSlice` 与 `VideoTransport` trait，以及 3 帧有界 `ZeroCopyRing`（NACK 重传直接按掩码现拼 32 B 包头 + `FLAG_RETRANSMISSION` 引用原切片）。
  - macOS 分配 7 个有界共享 `MTLBuffer` 槽位（3 编码/邮箱 + 1 发送 + 3 NACK 重传环，合计约 87 MB 统一内存，替代原堆分配 `StoredFrame` 缓冲），通过 RAII `SharedMetalSlot::drop` 自动归还槽位；`metal-retire` 彻底消除 12.44 MB/帧 CPU 拷贝。
- **macOS 原生 `sendmsg_x` 批量 UDP 发送 + 零自旋休眠式 Pacing**：
  - `platform/macos/src/streaming.rs` 实现 `SendmsgXVideoTransport`，通过 Darwin `sendmsg_x`（`SYS_sendmsg_x`）以 2-`iovec`（`[32 B header, 15940 B MTLBuffer payload]`）批量发送，默认 `UUELITE_TX_BATCH=25`（每系统调用 1 完整 4K Slice，系统调用数从 ~115,000/s 降至 ~4,600/s，下降 25×）。
  - `pace_wait` 在剩余间隔 ≥ 40 µs 时直接 `std::thread::sleep` 休眠，完全移除 P 核 `spin_loop()` 忙等，并将批量 `Pacer` 的 `max_catchup_us` 设为 100 µs 以吸收微小睡眠抖动。
  - `sender_with_transport` 在发包后 50 ms 内使用 2 ms 超时保证 NACK 即时响应，空闲后退避至 100 ms（10 Hz）；`capture_loop` 改用 `rt.wait_wakeup(250 ms)`。
- **静止桌面零自触发**（`crates/poc-control/src/lib.rs`、`platform/macos/src/streaming.rs`）：
  - 非动画模式（未设 `UUELITE_ANIMATE`）下，GPUI 刷新周期放宽至 1000 ms 且仅在状态/计数摘要 `UiDigest` 真正变化时触发 `cx.notify()`；macOS `SCContentFilter` 自动排除自身控制面窗口，避免状态文字更新反过来触发全屏采集。

## 3. 优化前后实测对比

测试环境同 [PoC 验收报告](2026-12-15-poc-acceptance.md)（MacBook Air M4 → Windows RTX 4070 Ti SUPER，Thunderbolt MTU 16000，`4k144-12bpp`，`pacing=2050 MB/s`）。

### 3.1 4K144 满载对比（`UUELITE_ANIMATE=1`，25 秒）

| 指标 | 优化前基线（`232154`/`232159`） | 优化 1：零拷贝 `sendmsg_x(16)`（`232957`/`233002`） | **优化 2：+ 零自旋 + `batch=25`（`233114`/`233120`）** | 变化 |
|---|---:|---:|---:|---:|
| Windows 呈现 FPS / 码率 | 142.49–143.34 fps / 14.30 Gbps | 143.51 fps / 14.31 Gbps | **143.80 fps / 14.34 Gbps** | **+0.5–1.3 fps** |
| Mac 发送 FPS / 替换帧 | 142.92 fps / 23 帧 | 143.67 fps / 2 帧 | **143.94 fps / 1 帧** | 替换 **-96%** |
| NACK / 过期 / 错误 | 0 / 0 / 0 | 0 / 0 / 0 | **0 / 0 / 0**（230 万包） | 保持零丢包 |
| `macos-capture-probe` CPU (`top`) | 73.5%（30 min 均值 103.1%） | 63.5% | **26.0%** | **-65% ~ -75%** |
| `macos-capture-probe` `POWER` (`top`) | 73.7 | 63.5 | **26.1** | **-65%** |
| `sender` 线程 CPU (`STIME` / `UTIME`) | 88.2%（9.48 s / 7.77 s） | 85.3%（6.41 s / 10.15 s） | **29.3%（5.75 s / 0.10 s）** | `UTIME` **-99%** |
| `metal-retire` 线程 CPU | 8.1%（`UTIME` 1.52 s） | 0.2%（`UTIME` 0.03 s） | **0.2%（`UTIME` 0.03 s）** | **-97.5%** |
| `kernel_task` CPU (`top`) | 117.8% | 80.2% | **69.9%** | **-41%** |
| `WindowServer` CPU (`top`) | 22.1% | 26.5% | **17.2%** | **-22%** |
| Mac `capture_copy` P99 / `callback_to_send` P99 | 12.72 ms / 19.49 ms | 7.28 ms / 15.92 ms | **6.51 ms / 14.80 ms** | **-49% / -24%** |
| Mac RSS 内存 | 193–194 MiB | 179–181 MiB | **179–181 MiB** | **-13 MiB** |

### 3.2 静止桌面对比（未设 `UUELITE_ANIMATE`，15 秒）

| 指标 | 优化前（`232430`） | 优化后（`233211`） | 变化 |
|---|---:|---:|---:|
| 静止桌面帧率 / 码率 | 5.60 fps / 558 Mbps | **2.20 fps**（仅第三方状态栏组件刷新）/ 227 Mbps | **-61%** |
| `macos-capture-probe` CPU / `POWER` | 9.9% / 21.3 | **2.0% / 2.7** | **`POWER` -87%** |
| `kernel_task` / `WindowServer` CPU | 14.9% / 4.4% | **8.4% / 2.6%** | **-44% / -41%** |

### 3.3 4K144 丢包与故障回归验证（0.5% 人工丢包 + 5 次会话切换 + Resize，40 秒）

- 归档：Windows `results/20261215-233247-p2-windows` / Mac `results/20261215-233252-p2-mac`
- 结果：Mac `ZeroCopyRing` 重传 **13,563 / 13,563（100% 命中）**，Windows NACK 恢复 **13,422 / 13,482（99.55%）**，0 错误。

## 4. 第二轮优化：R32Uint 零浮点编码、元数据级 `dirtyRects` 增量 Slice 与硬件功耗实测

在第一轮优化将应用 CPU 降到 26% 后，通过免 `sudo` 的 `libIOReport`（`Energy Model` 通道）直接读取 M4 硬件 `CPU / GPU / GPU_SRAM / DRAM` 功耗，并实施三项针对 GPU 与带宽的优化：

1. **零浮点 `R32Uint` Metal 编码核**（`platform/macos/src/shaders/codec_12bpp_v1.metal`、`platform/macos/src/codec.rs`）：
   - `CVMetalTextureCache` 直接将 `l10r` 绑定为 `MTLPixelFormat::R32Uint`，消除 `float4` 归一化与 `rint(clamp(x)*1023)` 转换，同时先在原始位域做纯色/二色早退；
   - `codec-verify` 与实机 `codec-live` 均达成 **0 bit 差异**，4K 整帧实机编码耗时 P50 从 `3.70 ms` 降至 **`2.75 ms`（-26%）**。
2. **元数据级 `dirtyRects` 增量 Slice 更新（零像素检测 + 连续段合并 + 滞回防抖 + 防残影兜底）**：
   - 协议层新增 `MessageType::FrameMeta = 8`（8 B：`frame_id` + `slice_mask`）、`FLAG_PARTIAL_FRAME` 与 `HELLO_FLAG_PARTIAL_SLICES`，`stream-core::Receiver` 支持局部帧收齐与局部 NACK（仅请求缺失脏 Slice）。
   - macOS 直接读取 `sample.dirty_rects()`（输出像素坐标，外扩 ±2 行），将脏 Slice 合并为连续行段派发；空脏区 `[0,0,0,0]` 直接跳过；≥22 Slice 或 >4 段时触发 20 帧（~140 ms）滞回整帧防抖，首帧强制整帧不触发滞回；发送端 `pending_dirty_mask` 累积任何被替换/跳过帧的脏区 + 每帧轮询滚刷 1 个 Slice 杜绝残影；提供 `UUELITE_FULL_FRAME=1` 随时切回全帧对比。
   - Windows `StreamGpu` 将收到的脏 Slice 紧致拷贝到 Upload Buffer 偏移 0，按连续行段局部解码至持久化 `decode_tex` UAV 后原子 `CopyResource + Present`（零撕裂）。
3. **反向鼠标控制（UDP 47002）**（[交互协议](../protocol/interaction.md)、`platform/windows/src/present.rs`、`platform/macos/src/input.rs`）：
   - 独立 UDP 47002 通道传输 48 B 固定报文（归一化 `u16` 绝对坐标、左/右/中/侧键、拖拽、双/三击计数、纵横滚轮），Windows 视频窗内自动隐藏重复本地光标并支持 `F11` 无边框全屏，macOS 独立阻塞线程通过 CoreGraphics `CGEventPost(kCGHIDEventTap)` 注入（需系统「辅助功能」权限，空闲 0% CPU）。

### 4.1 M4 硬件 `libIOReport` 功耗实测对比（`4k144-12bpp`，8 秒稳态均值）

| 工况 | M4 SoC 合计 | CPU 功耗 | GPU 功耗 | GPU SRAM | DRAM | 实测帧率 | 包/帧 | 线载荷码率 | Mac GPU Encode P50 / P95 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **纯空载（未开串流，5 s）** | **0.294 W** | 0.171 W | 0.043 W | 0.001 W | 0.079 W | — | — | — | — |
| **日常桌面（脏 Slice，无动画）** | **0.453 W**（仅 +0.159 W） | **0.262 W** | **0.088 W** | 0.004 W | 0.098 W | 3.44 fps | 262.1 | 0.112 Gbps | 2.78 / 9.57 ms |
| **144 Hz 动画（`UUELITE_FULL_FRAME=1`）** | 12.121 W | 6.633 W | 4.279 W | 0.034 W | 1.175 W | 142.73 fps | 800.0 | 14.236 Gbps | 2.88 / 3.49 ms |
| **144 Hz 动画（脏 Slice，GPUI 窗占 58% 屏高）** | **6.993 W（-42.3%）** | **2.437 W（-63.3%）** | **3.506 W（-18.1%）** | 0.078 W | **0.973 W（-17.2%）** | **143.25 fps** | **464.2** | **8.284 Gbps** | **2.27 / 3.11 ms** |

> [!NOTE]
> 由整帧（100% 编码，GPU 4.279 W）与脏 Slice（58% 编码，GPU 3.506 W）线性拆解可知：144 Hz 下本方案 Metal 12 bpp 全屏编码仅占约 **1.84 W GPU**，其余约 **2.44 W GPU** 来自 macOS `WindowServer` + `ScreenCaptureKit` 4608×2592 → 3840×2160 144 Hz 缩放合成以及 GPUI 144 Hz 动画渲染。日常移动鼠标或打字（仅 2–3 个 Slice / 6%–9% 屏高）时，编码器 GPU 功耗仅约 **0.15 W**。

### 4.2 脏 Slice 路径 4K144 丢包与故障回归（0.5% 人工丢包 + 5 次会话切换 + Resize，40 秒）

- 归档：Windows `results/20261216-000737-p2-windows` / Mac `results/20261216-000743-p2-mac`
- 结果：Mac `ZeroCopyRing` 重传 **7,818 / 7,818（100% 命中）**，Windows NACK 恢复 **7,786 / 7,829（99.45%）**，0 错误；Mac `callback_to_send_ms` P50 降至 **9.37 ms**，Windows `receive_to_upload_ms` P50 降至 **0.370 ms**，`gpu_decode_ms` P50 降至 **0.334 ms**。

## 5. 剩余功耗构成与后续空间

- 本轮后，**日常桌面整颗 M4 SoC 功耗已压至 0.45 W**（比空载仅高 0.16 W）；144 Hz 高频局部窗口动画场景已压降 42.3%（12.12 W → 6.99 W），且实测局部 ↔ 整帧切换无掉帧卡顿（138.9–144.3 fps）。
- 后续若希望在全屏 144 Hz 剧烈动画下继续压低系统侧约 2.4 W GPU 功耗，唯一剩余大头是 macOS 虚拟显示器分辨率（当前 `4608×2592` 缩放到 `3840×2160`），将其原生对齐 `3840×2160` 即可消除 `ScreenCaptureKit` 每帧 1190 万→829 万像素的 GPU 缩放开销。


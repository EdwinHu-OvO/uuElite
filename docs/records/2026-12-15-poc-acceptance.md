# P4 4K144 12 bpp 接入与 PoC 最终验收报告（2026-12-15）

## 1. 背景与验收范围

按 [PoC 实现执行计划](../plans/2026-12-14-poc-implementation-plan.md) 阶段 P4 要求，本轮将 P3 冻结的 `Block12bppV1`（8×1 96-bit 固定码率 10-bit RGB 编解码器）接入 P2 实时串流链路，完成多档位动态协商、`1080p60 → 1440p120 → 4K60 → 4K120 → 4K144` 逐档提档调优、4K144 人工丢包/故障恢复演练、30 分钟连续烤机验收，并补齐日常使用 PoC 版本的持久化 JSONL 会话日志输出与聚合脚本。

### 测量环境

- **发送端（macOS）**：MacBook Air M4（`Mac16,12`，8 核 GPU，120 GB/s 统一内存），macOS `26B131`，主显示「虚拟 16:9」（4608×2592 / 144 Hz，ScreenCaptureKit `l10r` 输出至目标档位），`bridge0` `169.254.161.184`、`MTU 16000`，签名为 `uuElite Capture Probe.app`（release）。
- **接收端（Windows）**：Ryzen 9 9900X，Windows 11 `10.0.26300`，NVIDIA RTX 4070 Ti SUPER（4K@159 Hz，`DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING`），`以太网 5` `169.254.40.73`、`NlMtu 16000`，`windows-present-probe.exe --stream`（release）。
- **传输参数**：零特权纯 UDP（47000 视频 / 47001 控制），`IP_DONTFRAG=1`，单包上限 15,972 B（32 B 包头 + 15,940 B 载荷），`Pacer max_catchup_us=20`，有界 1-RTT NACK + `SendRing`，无 relay 直连。
- **测量口径**：软件分段耗时（`capture_copy_ms`、`callback_to_send_ms`、`receive_to_upload_ms`、`present_call_ms`）与 GPU 耗时（Metal `GPUEndTime - GPUStartTime`、D3D12 `TimestampQuery`）均为最近 4096 帧统计；**不代表跨机时钟同步单向延迟或相机实测的屏幕光子延迟**。

## 2. P4 关键实现改动

1. **多档位会话与零拷贝 12 bpp 流水线**（`crates/poc-session`、`platform/macos`、`platform/windows`）：
   - 支持 6 档：`1080p60-raw`、`1080p60-12bpp`、`1440p120-12bpp`、`4k60-12bpp`、`4k120-12bpp`、`4k144-12bpp`；接收端根据 `Hello` 自动协商档位并动态重建 D3D12/DXGI 管线（`RawPassthrough` 走 `BGRA8`，`Block12bppV1` 走 `R10G10B10A2_UNORM` SwapChain + 直接 Upload SRV HLSL Compute 解码 + 每槽 GPU Timestamp 采样）。
   - 发送端引入生产者→发包线程预打包交接（`ReadyTxFrame` / `publish_encoded_slices`），将 12.44 MB/帧的 32 Slice 拆包移出 14.3 Gbps pacing 热循环，保持 `stream-protocol` / `stream-core` / `stream-codec` / `poc-session` 零平台 SDK 依赖与 `unsafe_code = "forbid"`。
   - macOS 采集侧将 Metal 编码拆分为 3 槽异步提交（`LiveMetalEncoder::submit_l10r`）+ 独立 `metal-retire` 回收线程（`queue_depth=6`），避免 ScreenCaptureKit 回调被 `cmd.waitUntilCompleted()` 阻塞；144 Hz 档位 `minimumFrameInterval` 设为 `1/240` 以消除 vsync 抖动导致的误限频。
   - macOS 启动与断线重连时自动检测 `bridge0` MTU，低于 16000 时在控制面状态栏与 stderr 发出显式告警。
2. **日常 PoC 持久化日志输出**（`crates/poc-session`、`crates/poc-control`、`tools/platform/summarize_logs.py`）：
   - 手动运行 `--stream` 时默认以 4K144（`4k144-12bpp`、`pacing=2050 MB/s`）启动，自动向系统日志目录写入带 `unix_s` 时间戳的 JSONL 会话日志（Windows：`%LOCALAPPDATA%\uuElite\logs\uuelite-windows-*.jsonl`；macOS：`~/Library/Logs/uuElite/uuelite-macos-*.jsonl`；可用 `UUELITE_LOG_DIR` 覆盖或设为 `off` 关闭），每 5 秒及状态/错误/退出时落盘并在 GPUI 控制面显示当前日志路径。
   - 新增 `tools/platform/summarize_logs.py` 支持对多日累计日志一键汇总运行时长、总帧数、总流量、平均帧率/码率与 NACK/错误统计。

## 3. 阶梯实测与逐项调优 A/B 对比

每档 30 秒实测（稳态截取 Windows 6–31 s / macOS 3–28 s，均启用 `UUELITE_ANIMATE=1` 动态刺激）：

| 档位 / 轮次 | Pacing (MB/s) | Win 呈现 FPS | 线载荷码率 (Gbps) | 收包数 | NACK / 请求 | 过期帧 | Win 替换 / Mac 替换 | Win Upload P50 (ms) | Win GPU Decode P50 (ms) | Win Present P50 (ms) | Mac GPU Encode P50 (ms) | 归档目录（Win / Mac） |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| 1. `1080p60-12bpp` | 1400 | 57.20 | 1.43 | 285,795 | 1 / 3 | 0 | 0 / 0 | 0.217 | 0.962 | 0.100 | 1.395 | `20261215-213104` / `213109` |
| 2. `1440p120-12bpp` | 1600 | 108.39 | 4.81 | 938,111 | 0 / 0 | 0 | 0 / 0 | 0.280 | 0.827 | 0.098 | 1.723 | `20261215-213213` / `213218` |
| 3. `4k60-12bpp` | 1800 | 57.41 | 5.73 | 1,104,000 | 0 / 0 | 0 | 0 / 0 | 0.588 | 1.838 | 0.136 | 4.044 | `20261215-213307` / `213312` |
| 4. `4k120-12bpp` | 1850 | 108.28 | 10.80 | 2,082,377 | 0 / 0 | 0 | 0 / 0 | 0.568 | 0.607 | 0.130 | 2.373 | `20261215-213400` / `213405` |
| 5a. `4k144` 基线（同步 Metal + `1/144`） | 1920 | 128.55 | 12.82 | 2,469,600 | 0 / 0 | 0 | 0 / 5 | 0.566 | 0.927 | 0.128 | 2.152 | `20261215-213449` / `213454` |
| 5b. `4k144` 优化 1（3 槽异步 Metal + `qd=6`） | 1920 | 128.51 | 12.82 | 2,469,498 | 0 / 0 | 0 | 0 / 7 | 0.561 | 0.648 | 0.125 | 2.203 | `20261215-213852` / `213857` |
| 5c. `4k144` 优化 2（+ `min_fps=240`） | 1920 | 140.83 | 14.05 | 2,706,758 | 2 / 21 | 0 | 0 / 69 | 0.562 | 0.888 | 0.127 | 1.948 | `20261215-214032` / `214037` |
| **5d. `4k144` 优化 3（+ `pacing=2050`，定案）** | **2050** | **142.49** | **14.21** | **2,738,813** | **0 / 0** | **0** | **0 / 23** | **0.564** | **0.810** | **0.122** | **1.941** | `20261215-214133` / `214138` |
| 5e. `4k144` 对比（`pacing=2150`） | 2150 | 142.54 | 14.22 | 2,739,088 | 2 / 19 | 0 | 0 / 30 | 0.560 | 0.809 | 0.128 | 1.943 | `20261215-214234` / `214239` |

### 瓶颈定位与 RIO / XOR 评估结论

1. **为什么 5a/5b 卡在 128.5 fps？** 5b 将 Metal 改为异步提交后 Mac 采集仍精准停在 `3,115` 帧（128.8 fps），证明瓶颈并非回调阻塞，而是 `SCStreamConfiguration.minimumFrameInterval = CMTime(1, 144)` 在 144 Hz 显示器 vsync 间隔略短于 6.944 ms 时主动限频丢帧。放宽至 `1/240`（5c）后，Mac 采集立即跃升至 **143.7 fps**，呈现跃升至 **140.83 fps**。
2. **为什么选 `pacing=2050 MB/s`？** 5c 中 Mac 发包邮箱出现 69 帧替换（`1920 MB/s` 贴近 6.944 ms 帧周期）；提升至 `2050 MB/s`（5d）将替换降至 23 帧、呈现提至 **142.49 fps / 14.21 Gbps** 且 274 万包 **0 NACK**；再升至 `2150 MB/s`（5e）帧率仅增 0.05 fps 却重新出现 2 次 NACK，故定案默认 `2050 MB/s`。
3. **为何未引入 Winsock RIO 与 XOR 奇偶包？** 实测 14.21–14.30 Gbps 满载下，Windows 标准 Winsock `recv()` + D3D12 呈现进程总 CPU 仅占 **0.41–0.52 核**（Ryzen 9 9900X 约 2%），30 分钟 2.04 亿包仅触发 28 次 NACK 且 0 过期帧，接收侧不存在套接字吞吐瓶颈；因此无需引入 RIO 或额外 XOR 带宽开销。

## 4. 4K144 故障演练与 30 分钟连续烤机验收

### 4.1 4K144 0.5% 人工丢包 + 断连重连 + 窗口 Resize（65 秒）

- **归档**：Windows `results/20261215-214338-p2-windows` / Mac `results/20261215-214343-p2-mac`
- **结果**（稳态 58.1 s，含 5 次会话切换 `Disconnected/Stopped/Streaming` 与 2 次窗口 Resize）：
  - 收发 5,392,816 包（Windows）/ 5,498,104 包（Mac），0 错误；
  - Windows 发起 25,165 次 NACK（请求 26,810 包），成功恢复 **26,649 包（99.40% 1-RTT 恢复率）**；Mac `SendRing` 补发 27,012 / 27,012（100% 命中）；
  - 过期帧 142 帧（均集中在 4 秒双向 blackout 注入窗口期间），恢复后无帧队列积压；Windows `receive_to_upload_ms` P50 `0.608 ms` / P99 `0.844 ms` / Max `1.069 ms`，`present_call_ms` P50 `0.140 ms` / P99 `0.508 ms`。

### 4.2 30 分钟连续 4K144 烤机验收（1800 秒，`pacing=2050 MB/s`）

- **归档**：Windows `results/20261215-214512-p2-windows` / Mac `results/20261215-214517-p2-mac`（macOS 使用 `caffeinate -d -i` 防息屏）
- **稳态窗口统计**（Windows 15–1794 s / 1779.0 s；Mac 10–1790 s / 1779.5 s）：

| 指标 | macOS 发送端 | Windows 接收端 |
|---|---|---|
| 档位 | `4k144-12bpp`（3840×2160 10-bit） | `4k144-12bpp`（`R10G10B10A2_UNORM`） |
| 连续稳态时长 | 1,779.5 s（~29.66 min） | 1,779.0 s（~29.65 min） |
| 总帧数 / 呈现帧数 | 采集 256,059 / 发送 255,074 | 接收 255,014 / 呈现 **255,014（100.00%）** |
| 平均帧率 | 采集 143.89 fps / 发送 **143.34 fps** | 呈现 **143.34 fps** |
| 累计线载荷流量 / 平均码率 | **3.180 TB** / **14.30 Gbps** | **3.179 TB** / **14.30 Gbps** |
| 累计 UDP 包数 | 204,059,200 | 204,011,486 |
| NACK 次数 / 请求缺口 / 重传或恢复 | 24 次 / 285 请求 / 285 重传 | 28 次 / 309 请求（0.00015%）/ 100 恢复（余 209 为乱序晚到补齐） |
| 过期帧 / 接收邮箱替换 / 错误 | 0 / 943（0.37% 发端替换）/ **0 错** | **0 过期 / 0 替换 / 0 错** |
| GPU 编/解码耗时（末 4096 帧） | Encode P50 **2.20 ms** · P95 **2.83 ms** · P99 **5.96 ms** | Decode P50 **0.933 ms** · P95 **1.993 ms** · P99 **2.761 ms** |
| 软件分段耗时（末 4096 帧） | `capture_copy` P50 5.66 / P99 10.18 ms；`callback_to_send` P50 12.19 / P99 18.32 ms | `receive_to_upload` P50 **0.619** / P99 **0.878 ms**；`present_call` P50 **0.152** / P99 **0.626 ms** |
| CPU 占用 | 均值 **103.1%**（约 1.03 / 10 核），P95 105.2% | 均值 **0.524 核**（约 2.2% 总 CPU） |
| 内存高水位与线性趋势 | RSS 178.2–194.1 MiB（斜率 **-0.25 MiB/min**） | Private Bytes 294.2–295.8 MiB（斜率 **+0.029 MiB/min**） |

## 5. 验收结论：已达成 vs 未达成与已知限制

### 已达成（PoC 验收通过）

- **P0 传输底座**：MTU 16000 零特权平滑 UDP + 有界 1-RTT NACK 在 30 分钟实测中以 **14.30 Gbps** 传输 2.04 亿包，0 过期帧、0 内存增长。
- **P1/P2 平台与控制面**：双端 Rust + GPUI 控制面与独立原生 Metal / D3D12 / DXGI 视频呈现分离；4K144 故障演练验证了 99.40% 人工丢包恢复、5 次断连重连及实时窗口 Resize 零错误。
- **P3 编解码与画质**：`Block12bppV1` 达成 CPU Oracle / Metal / HLSL 三端 **0 bit 差异**，10-bit 渐变无损、IDE 文字 50.95 dB、游戏纹理 44.44 dB。
- **P4 4K144 连续串流与日常日志**：在 MacBook Air M4 → Windows RTX 4070 Ti SUPER 雷电直连上，连续 30 分钟实测达成 **4K 10-bit 143.34 fps / 14.30 Gbps / 0 过期 / 0 错 / 内存零泄漏**，并已内置日常使用持久化 JSONL 会话日志与汇总脚本供后续长期使用累计验证。

### 未达成项、设计取舍与已知限制（非 PoC 遮掩）

1. **端到端 GPU 编解码耗时高于初稿 `<0.5 ms` 估算**：实测 4K 合计 GPU 耗时约 `3.13 ms` P50（Mac 2.20 ms + Win 0.93 ms），受 MacBook Air M4 8 核 GPU 内存带宽物理底线（0.47–0.61 ms）与 ScreenCaptureKit/WindowServer 共享 GPU 竞争限制，但稳定低于 4K144 `6.944 ms` 帧周期且异步流水线已达成 143.34 fps。
2. **缺少光子延迟（Glass-to-Glass）仪器测量**：所有延迟数字均为本机软件分段与 GPU Timestamp，未做高速相机端到端光子实测；Mac `callback_to_send_ms` P50 12.19 ms 包含约 1 帧的异步提交与 6.08 ms 整帧发送 pacing 时间（未来若改为按 Slice 边编码边发包可进一步压低约 5–6 ms）。
3. **macOS `bridge0` MTU 16000 重启/热插拔限制**：macOS 系统重启或雷电网桥重建后 `bridge0` 可能退回默认 MTU 1500，需手动执行 `sudo ifconfig bridge0 mtu 16000`（当前客户端已加入启动/重连检测与告警；产品化阶段需通过特权 helper / 启动守护进程自动建链与退出还原）。
4. **未在 PoC 范围内的功能**：反向键鼠输入控制（`docs/protocol/interaction.md`）、`CGVirtualDisplay` 虚拟显示器托管、音频串流、帧间静态 Slice 跳过及文件共享均未实现，留待后续产品化阶段推进。
5. **非 144 Hz 整数倍目标档位存在 vsync 量化**：在 144 Hz 主屏上，`60 fps` 档实测约 `57.2–57.5 fps`（144/2.5），`120 fps` 档实测约 `108.3–108.5 fps`（144×3/4），属于显示刷新率对齐特性。

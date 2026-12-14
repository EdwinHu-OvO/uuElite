# MTU 16000 平滑 Pacing UDP 压测与延迟实测

日期：2026-12-14

## 背景与目的

原始 Ethernet II（Mac BPF + Windows Npcap）虽在 MTU 9000 下测出目标档零丢包，但落地涉及 Mac BPF 特权和 Windows Npcap 授权/驱动成本。本轮在**完全零特权、零第三方驱动**的标准 POSIX/Winsock UDP 路径上，应用同样的平滑 pacing（`--max-catchup-us 20`）和大接收缓冲，并将 Mac 雷电网桥 MTU 提升至 **16000**，对比 9000 MTU UDP、16000 MTU UDP 与 16014B Raw Ethernet 的吞吐上限、丢包形态、包间抖动及满载双向控制/NACK RTT。

## 测量环境与方法

- **发送端（Mac）**：`Mac16,12`（Apple M4），macOS 27.2.1（`26B131`）；`bridge0` / `en1` / `en2` 均设为 **MTU 16000**，`169.254.161.184`。未修改 `sysctl net.inet.udp.maxdgram`（仍为默认 `9216`），实测通过 `setsockopt(SO_SNDBUF, 4 MiB)` 即可直接发出 15,972B 不分片 UDP 数据报（`IP_DONTFRAG=1`）。
- **接收端（Windows）**：AMD Ryzen 9 9900X，Windows 11 专业版 `10.0.26300`；`以太网 5`（`Thunderbolt(TM) Networking` 驱动 `1.41.1412.0`，20 Gbps），`169.254.40.73`，驱动 `MTUSIZE=65330`（65344 Bytes），IPv4 `NlMtu` 保持 9000（接收端可无分片接收 15,972B UDP 数据报，`\IPv4\Fragments Received/sec` 为 0）。
- **工具（两端均零特权）**：
  - 发送端：[udp-pacing-sender.c](../../tools/network/udp-pacing-sender.c)（标准 POSIX `send()`，`IP_DONTFRAG=1`，`SO_SNDBUF=4 MiB`，`--max-catchup-us 20`）。
  - 接收端：[Test-ThunderboltUdpPaced.ps1](../../tools/network/Test-ThunderboltUdpPaced.ps1)（直接 P/Invoke `ws2_32.dll` `recv()`，`SO_RCVBUF=64 MiB`，`ThreadPriority.Highest`，零分配解析与载荷首/中/尾抽检）。
  - 编排：[Invoke-ThunderboltUdpPacedSweep.ps1](../../tools/network/Invoke-ThunderboltUdpPacedSweep.ps1)。

## 实测结果

### 1. MTU 9000 vs MTU 16000 UDP 与物理链路天花板对照（5 秒）

| 路径与载荷 | 目标速率 | 实收载荷 / L2 速率 | 丢包率 | 最大连续丢包 | 到达间隔 P50 / P99 | 原始数据 |
|---|---:|---:|---:|---:|---:|---|
| UDP 8972B（MTU 9000） | 14.76 Gbps | 14.709 / 14.778 Gbps | 0.17517% | 61 | — | [9000 UDP](../../results/20261214-214853-034-udp-paced-mtu9000-8972B/summary.csv) |
| UDP 8972B（MTU 9000） | MAX | 15.027 / 15.097 Gbps | 10.20856% | 49 | — | 同上 |
| **UDP 15972B（MTU 16000）** | **14.76 Gbps** | **14.666 / 14.704 Gbps** | **0.00000%** | **0** | **8 µs / 25 µs** | [16000 UDP 扫频](../../results/20261214-215004-329-udp-paced-mtu16000-15972B/summary.csv) |
| **UDP 15972B（MTU 16000）** | **17.70 Gbps** | **17.674 / 17.720 Gbps** | **0.03122%** | **3** | **8 µs / 21 µs** | 同上 |
| **UDP 15972B（MTU 16000）** | **MAX** | **18.912 / 18.962 Gbps** | 19.30316% | 3 | 1 µs / 30 µs | 同上 |
| Raw Ethernet 16014B（`SnapLen=64` 对照） | MAX（TX 52.5G） | — / **18.990 Gbps** | 63.83639% | 65 | — | [16014 L2 天花板](../../results/20261214-215117-041-l2-diag-16014-max/summary.csv) |

MTU 从 9000 提升到 16000 后，14.76 Gbps 下的包率从 ~205k pps 降至 ~115k pps，纯 UDP 的实收上限从 **15.03 Gbps** 跃升至 **18.912 Gbps 载荷（18.962 Gbps L2）**，达到同条件 Raw Ethernet 物理链路上限（**18.990 Gbps L2**）的 **99.85%**。

### 2. 30 秒持续压测与满载 1000 Hz 反向控制/NACK RTT（15,972B 纯 UDP）

| 场景（30 秒持续，`--max-catchup-us 20`） | 实收 UDP / 应用 / L2 速率 | 收 / 发包数 | 丢包率 | 最大连续丢包（单包数） | 包间到达 P50 / P99 / Max | 原始数据 |
|---|---:|---:|---:|---:|---:|---|
| 单向 14.76 Gbps | **14.716 / 14.693 / 14.754 Gbps** | 3,454,999 / 3,454,999 | **0.00000%** | 0 | 8 µs / **30 µs** / 4.73 ms | [30s 持续](../../results/20261214-215135-159-udp-paced-mtu16000-sustained-30s/summary.csv) |
| 单向 16.00 Gbps | **15.972 / 15.948 / 16.014 Gbps** | 3,750,079 / 3,750,079 | **0.00000%** | 0 | 8 µs / **23 µs** / 1.41 ms | 同上 |
| **单向 17.70 Gbps（+20% 余量）** | **17.630 / 17.604 / 17.677 Gbps** | 4,139,352 / 4,139,352 | **0.00000%** | 0 | 7 µs / **24 µs** / 4.60 ms | 同上 |
| **14.76 Gbps + 1000 Hz 反向控制** | **14.729 / 14.707 / 14.768 Gbps** | 3,458,111 / 3,458,111 | **0.00000%** | 0 | 8 µs / **31 µs** / 1.93 ms | [双向 14.76G](../../results/20261214-215341-023-udp-mtu16000-with-reverse-ctrl-30s/udp15972-14_76G.receiver.json) |
| **17.70 Gbps + 1000 Hz 反向控制** | **17.645 / 17.619 / 17.692 Gbps** | 4,142,699 / 4,142,894 | **0.00471%** | **3**（146/170 次为单包） | 8 µs / **26 µs** / 2.39 ms | [双向 17.70G](../../results/20261214-215341-023-udp-mtu16000-with-reverse-ctrl-30s/udp15972-17_7G.receiver.json) |

并发 1000 Hz 64B 反向 UDP 回环（模拟输入控制与 NACK 往返时延）：

| 正向负载 | 反向收 / 发包 | 反向丢包 | RTT Min | RTT P50 | RTT P95 | RTT P99 | RTT P99.9 | RTT Max | 原始数据 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| 14.76 Gbps | 29,944 / 29,944 | **0.00000%** | 0.087 ms | **0.172 ms** | 0.226 ms | **0.344 ms** | 0.932 ms | 7.062 ms | [ctrl 14.76G](../../results/20261214-215341-023-udp-mtu16000-with-reverse-ctrl-30s/udp15972-14_76G.reverse-ctrl.json) |
| 17.70 Gbps | 29,869 / 29,869 | **0.00000%** | 0.092 ms | **0.177 ms** | 0.233 ms | **0.416 ms** | 1.810 ms | 11.678 ms | [ctrl 17.70G](../../results/20261214-215341-023-udp-mtu16000-with-reverse-ctrl-30s/udp15972-17_7G.reverse-ctrl.json) |

全部测试中均满足：`out_of_order=0`、`duplicates=0`、`wrong_length=0`、`bad_payload=0`、`win_udp_rx_err_delta=0`、`win_nic_disc_delta=0`。

## 结论与架构含义

1. **标准 UDP + MTU 16000 彻底消除了绕过协议栈的必要性**：在 MTU 16000（15,972B 不分片载荷）+ 平滑 pacing（`--max-catchup-us 20`）+ 64 MiB `SO_RCVBUF` 下，纯用户态零特权 UDP 已能打满雷电 20 Gbps 链路的 **99.85%**（18.962 / 18.990 Gbps），且在 **14.76 / 16.0 / 17.7 Gbps** 30 秒单向均测得 **0 丢包**，包间抖动 P99 仅 **23–31 µs**，无需 Mac BPF 提权、无需 Windows Npcap 或自签 NDIS 驱动。
2. **NACK + 单 XOR 兜底延迟预算充裕**：即使在 17.70 Gbps 双向并发满载下，偶发多包丢失（30 秒内仅 24 次 2–3 包突发）的 NACK 1-RTT 往返耗时中位数仅 **0.177 ms**、P99 仅 **0.416 ms**，远小于 144 Hz 单帧周期（6.94 ms），也优于此前 Raw Ethernet + Npcap（512 KiB `mintocopy` 批量唤醒导致的 0.672 ms 控制 P99）。
3. **Slice 分包收益**：391,680B 的 68 行 Slice 在 15,948B 应用载荷下仅需 **25 个数据包**（相比 9000 MTU 的 44 包减少 43%）。

## 限制与后续动作

- 仅完成 30 秒持续验证，尚未做 Roadmap R1 要求的 **30 分钟长稳压测**（以及真实 32-Slice 节奏 + GPU 编解码/渲染并发时的验证）。
- Mac 侧仍需一次性将雷电网桥 MTU 设为 16000（可通过系统网络设置或 `ifconfig`/`networksetup` 配置；如系统重启或热插拔需确认 MTU 是否持久保留）。
- Windows 侧当前 IPv4 `NlMtu=9000` 不影响接收 15,972B 入站 UDP，但若未来需要 Windows → Mac 发送超过 9000B 的报文，需同步调高 Windows `NlMtu`。
- [ ] 在 MTU 16000 + 15,972B UDP 上补跑 30 分钟长稳压测（含 1000 Hz 反向控制并发），并检查热插拔/重启后 Mac MTU 持久化方式。
- [ ] 以 **MTU 16000 UDP + 平滑 pacing +（单 XOR / 可选 NACK 兜底）** 作为首选传输基线，推进 R0（GPUI 与系统 API 探针）和 R2（协议与包格式冻结）。

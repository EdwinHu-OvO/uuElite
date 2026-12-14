# 原始 Ethernet II 巨帧带宽与丢包实测

日期：2026-12-14

## 背景与目的

重新做一轮完整的同步测量，验证在 Thunderbolt / USB4 直连网桥上绕过 IP/UDP 协议栈、直接收发自定义 EtherType（`0x88B5`）Ethernet II 巨帧的实际穿透能力、带宽上限、丢包形态，以及与反向小控制包并发时的表现。

## 测量环境与方法

- **发送端（Mac）**：`Mac16,12`（Apple M4），macOS 27.2.1（Build `26B131`）；雷电网桥 `bridge0`（成员 `en1` 激活、`en2` 未激活），MAC `36:8b:18:92:5e:40`，IP `169.254.161.184`，`bridge0`/`en1` 均配置 **MTU 9000**（`ifconfig -v en1` 报告 `max mtu: 65518`、`link rate: 80.00 Gbps`）。已将 `/dev/bpf0`–`/dev/bpf5` 授权给 `access_bpf` 组读写（`0660`）。
- **接收端（Windows）**：AMD Ryzen 9 9900X，Windows 11 专业版 `10.0.26300`；雷电接口 `以太网 5`（`Thunderbolt(TM) Networking`，驱动 `1.41.1412.0`，2024-03-05），MAC `12:74:41:41:39:58`，IP `169.254.40.73`，IP MTU **9000**，驱动属性 `MTUSIZE=65330`（65344 Bytes），链路报告 20 Gbps；网卡上同时启用了 Npcap 1.10.6（`AdminOnly=0`）、Huorong NDIS Filter Driver（`hrndis6`）和 VMware Bridge Protocol。
- **同步与测量工具**：
  - 发送端：[raw-ethernet-sender.c](../../tools/network/raw-ethernet-sender.c)（macOS libpcap，安装 `BPF_RET 0` 丢弃发端回环读包，每帧封装 14B Ethernet II 头 + 24B `TBRE` 头含 `stream_id`/64-bit 序号/时间戳 + 确定性载荷，输出精确发送帧数、速率与 `ENOBUFS`）。
  - 接收端：[Test-ThunderboltRawEthernet.ps1](../../tools/network/Test-ThunderboltRawEthernet.ps1)（`unsafe` 零分配指针解析，Npcap 128 MiB 内核缓冲、8 MiB 用户缓冲、512 KiB `mintocopy`、`promisc=false`；全载荷模式 `snaplen=9014` 拷贝整帧并抽检首/中/尾字节完整性）。
  - 自动编排：[Invoke-ThunderboltRawEthernetSweep.ps1](../../tools/network/Invoke-ThunderboltRawEthernetSweep.ps1) 通过 `ReadyFile` → SSH 触发 Mac 发包 → 500 ms 排空 → `StopFile` 严格对齐窗口；丢包率按发端总帧数与收端有效帧数之差 `(tx_frames - rx_frames) / tx_frames` 计算，同时统计序号缺口和最大连续丢包长度（`max_gap_burst`）。

## 实测结果

### 1. L2 穿透确认（低速同步探针）

- 在 Windows Npcap `promisc=true`、`len > 0` 窗口下，Mac 经 `en1` 与 `bridge0` 分别发送 1514B（各 4,076 帧）与 9014B（各 693 帧）的 `0x88B5` 帧，Windows 实收 `1514B` **8,152 / 8,152 帧**、`9014B` **1,386 / 1,386 帧**（总计 9,538 / 9,538 帧，**0 丢包**）。

### 2. 帧长与极限收速缩放（`en1`，`SnapLen=64`，5 秒不限速）

| 帧长 | Mac 发速 | Windows 实收 L2 速率 | 实收包率 | 单帧平均耗时 | 备注 |
|---:|---:|---:|---:|---:|---|
| 1,514 B | 7.541 Gbps | **5.096 Gbps** | ~420.7k pps | ~2.38 µs | [结果](../../results/20261214-213111-815-l2-diag-1514-max/summary.csv) |
| 4,096 B | 22.816 Gbps | **11.817 Gbps** | ~360.6k pps | ~2.77 µs | [结果](../../results/20261214-213119-018-l2-diag-4096-max/summary.csv) |
| 9,014 B | 38.578 Gbps | **18.905 Gbps** | ~262.2k pps | ~3.81 µs | [结果](../../results/20261214-213002-106-l2-diag-snap64/summary.csv) |

9014B 下 Mac 单线程 BPF 注入可达 35–38.6 Gbps（`enobufs=0`），接收端极限约 **18.91 Gbps**。从 1514B → 4096B → 9014B 的单帧耗时呈明显“每包约 2 µs 固定开销 + 字节传输斜率”特征，说明当前 9014B 的 ~18.9 Gbps 上限中仍有显著的每包（PPS）开销成分。

### 3. Pacing 突发与 Npcap 拷贝开销对照（9014B，5 秒）

未限制发端调度追赶突发（`--max-catchup-us 0`）时，全载荷（`SnapLen=9014`）在 14.76 Gbps 出现 0.057%（`bridge0`）和 0.709%（`en1`）丢包，而仅拷包头（`SnapLen=64`）在 14.76 Gbps 均为 **0.00000% 丢包**（1,023,408 / 1,023,408 帧），且全部运行中 Windows Npcap `driver_drop = 0`、PerfMon `Packets Received Discarded` 无增长。

对发端增加 `--max-catchup-us 20`（当 OS 抢占超过 20 µs 时重置 pacing 基准，避免以 38 Gbps 追赶突发打满 ThunderboltIP 信用环）后，**9014B 全载荷（`SnapLen=9014`、`promisc=false`）** 5 秒细粒度扫频结果如下：

| 接口 | 目标 L2 速率 | 实发 L2 | 实收 L2 | 丢包率 | 丢失帧数 | 最大连续丢包 | 单包丢包数 | 原始数据 |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| `bridge0` | 12.00 Gbps | 11.997 Gbps | **11.997 Gbps** | **0.00000%** | 0 | 0 | 0 | [细粒度扫频](../../results/20261214-213148-539-l2-9014-fine-knee-cap20/summary.csv) |
| `bridge0` | 14.00 Gbps | 13.961 Gbps | **13.961 Gbps** | **0.00000%** | 0 | 0 | 0 | 同上 |
| `bridge0` | **14.76 Gbps** | 14.753 Gbps | **14.753 Gbps** | **0.00000%** | 0 / 1,022,951 | 0 | 0 | 同上 |
| `bridge0` | 15.00 Gbps | 14.992 Gbps | **14.992 Gbps** | **0.00000%** | 0 / 1,039,516 | 0 | 0 | 同上 |
| `bridge0` | **16.00 Gbps** | 15.992 Gbps | **15.992 Gbps** | **0.00000%** | 0 / 1,108,801 | 0 | 0 | 同上 |
| `bridge0` | 16.50 Gbps | 16.485 Gbps | 15.757 Gbps | 4.41715% | 50,490 | 87 | 22,115 | [上沿扫频](../../results/20261214-213331-987-l2-9014-upper-knee-cap20/summary.csv) |
| `bridge0` | 17.70 Gbps | 17.619 Gbps | 17.601 Gbps | 0.10265% | 1,254 | 116 | 815 | 同上 |
| `bridge0` | 18.00 Gbps | 17.985 Gbps | 17.977 Gbps | 0.04699% | 586 | 5 | 556 | 同上 |
| `en1` | 12–15 Gbps | 11.91–14.98 Gbps | 11.91–14.98 Gbps | **0.00000%** | 0 | 0 | 0 | [细粒度扫频](../../results/20261214-213148-539-l2-9014-fine-knee-cap20/summary.csv) |
| `en1` | 16.00 Gbps | 15.993 Gbps | 15.992 Gbps | 0.00469% | 52 / 1,108,863 | 2 | 50 | 同上 |
| `en1` | 17.70 Gbps | 17.692 Gbps | 17.674 Gbps | 0.09709% | 1,191 | 6 | 1,171 | [上沿扫频](../../results/20261214-213331-987-l2-9014-upper-knee-cap20/summary.csv) |
| `en1` | 18.50 Gbps | 18.432 Gbps | 18.404 Gbps | 0.15399% | 1,968 | 5 | 1,758 | 同上 |

### 4. 30 秒持续压测与双向控制并发（9014B 全载荷，`--max-catchup-us 20`）

| 场景 | 接口 | 目标 L2 | 实收 L2 / 应用载荷 | 总帧数 | 丢失帧数 | 丢包率 | 最大连续丢包 | 单包丢包数 | 原始数据 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---|
| 30s 单向目标档 | `en1` | 14.76 Gbps | 14.740 / 14.678 Gbps | 6,132,711 | 664 | 0.01083% | 29 | 222 | [30s 持续](../../results/20261214-213510-811-l2-9014-sustained-30s/summary.csv) |
| 30s 单向 +20% | `en1` | 17.70 Gbps | 17.624 / 17.549 Gbps | 7,342,247 | 10,495 | 0.14294% | 40 | 5,659 | 同上 |
| **30s 单向目标档（第 1 次）** | `bridge0` | **14.76 Gbps** | **14.723 / 14.661 Gbps** | **6,125,012** | **0** | **0.00000%** | **0** | **0** | 同上 |
| **30s 单向 +20%** | `bridge0` | **17.70 Gbps** | **17.644 / 17.570 Gbps** | **7,340,906** | **539** | **0.00734%** | **3** | **505** | 同上 |
| **30s 单向目标档（第 2 次）** | `bridge0` | **14.76 Gbps** | **14.727 / 14.665 Gbps** | **6,126,539** | **0** | **0.00000%** | **0** | **0** | [第 2 次 30s](../../results/20261214-213804-459-l2-9014-with-reverse-ctrl-30s/bridge0-14_76G.receiver.json) |
| **30s 目标档 + 1000 Hz 反向控制（第 3 次）** | `bridge0` | **14.76 Gbps** | **14.730 / 14.667 Gbps** | **6,127,769** | **0** | **0.00000%** | **0** | **0** | [双向并发 30s](../../results/20261214-213858-566-l2-9014-with-reverse-ctrl-30s-verified/bridge0-14_76G.receiver.json) |

双向并发的 30 秒测试中（[reverse-udp-ctrl.json](../../results/20261214-213858-566-l2-9014-with-reverse-ctrl-30s-verified/reverse-udp-ctrl.json)），Windows → Mac 同步发送 64B UDP 控制回环包共 **29,923 / 29,923 成功（0 丢包）**，RTT 分布为：**Min 0.077 ms、P50 0.178 ms、P95 0.295 ms、P99 0.672 ms、P99.9 1.995 ms、Max 7.737 ms**。所有测试中均无乱序（`out_of_order=0`）、无重复（`duplicates=0`）、无载荷抽检错误（`bad_payload=0`）、Npcap `driver_drop=0`。

## 结论与限制

1. **原始 Ethernet II 巨帧可行且表现大幅优于此前 UDP iperf3 实测**：在 MTU 9000、9014B 帧、合理平滑 pacing（`--max-catchup-us 20`）和 Npcap 128 MiB/8 MiB/512 KiB 参数下，`bridge0` 在目标档（~14.73 Gbps L2 / 14.66 Gbps 载荷，对应 ~14.76 Gbps 线上速率）连续 **3 次 30 秒**（累计 18,379,320 帧、165.67 GB）均达到 **0.00000% 丢包**，且与 1000 Hz 反向 UDP 控制流并发时双方均 0 丢包、控制 P99 RTT 0.67 ms。
2. **余量边界仍需谨慎**：在 9014B 帧长下，单向实测极限约 **18.91 Gbps**；17.70 Gbps（+20% 余量）30 秒持续丢包为 **0.00734%**（`bridge0`，521 次丢包事件中 505 次为单包丢包，最大连续 3 包），高于 Roadmap 候选的 `<0.001%` 原始丢包门槛，但已远低于单 XOR FEC 的可恢复压力区间；同时 `bridge0` 在 16.5 Gbps 5 秒测试中出现过一次 4.42% 突发波动，说明短时系统调度/后台干扰风险仍存在。
3. **当前测量限制（尚未等同 R1 最终通过）**：
   - 仅完成了 30 秒级别持续验证，尚未做 Roadmap 要求的 **30 分钟长稳压测**；
   - 尚未测真实 32-Slice 帧节奏、XOR 恢复以及 GPU 编解码/渲染并发时的 CPU/内存带宽竞争；
   - 工程部署约束：Mac 侧 BPF 写注入需要 `root` 或 `access_bpf` 权限（当前通过临时 `chmod/chgrp` 授权，重启失效）；Windows 侧需安装 Npcap 驱动且受同网卡其他 NDIS filter（如火绒 `hrndis6`）影响。

## 后续动作

- [ ] 如需更大带宽余量（突破 9014B 的 ~18.9 Gbps PPS 限制），可在获得 Mac `ifconfig` 权限后测试 MTU 16384 / 32768 / 65000 巨帧对上限与零丢包区间的提升。
- [ ] 在目标档与余量档执行 30 分钟长稳压测，记录时段波动和最大连续丢包分布。
- [ ] 评估原始 Ethernet（BPF + Npcap）与标准 IP/UDP 的产品化权限/驱动成本，再决定首版默认传输路径。

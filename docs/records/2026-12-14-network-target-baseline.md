# 目标档 UDP 压测与 MTU 调优

日期：2026-12-14

## 环境与配置

- Windows 雷电接口：`以太网 5`，地址 `169.254.40.73`，链路报告 20 Gbps。
- Mac 雷电网桥：`bridge0` / `en1`，地址 `169.254.161.184`，macOS 27.2.1。
- Mac 服务：`iperf3 -s -B 169.254.161.184 -p 5201`，iperf3 3.21；Windows 客户端 iperf3 3.22.1。
- 初始状态：Mac `bridge0` MTU 1500，Windows IP MTU 4070（驱动属性 4084 Bytes）；8972-byte DF 探测失败。
- 调优后：Mac `bridge0/en1` MTU 9000；Windows IP MTU 9000，驱动 `MTUSIZE=65330`（显示 65344 Bytes）；8972-byte DF 探测 5/5 成功。
- Windows 网卡高级属性只暴露 MTU；没有发现可单独调节的 RSS/RSC/LSO 对象。Mac `en1` 的 TSO4/TSO6 保持启用，`en2` 未激活。

## 目标参数映射

设计文档的 8948-byte 应用载荷加 24-byte 应用头，对应 8972-byte UDP payload；在 IPv4/UDP 头下需要 IP MTU 9000。目标主方向是 Mac → Windows、14.76 Gbit/s wire rate。

## 实测结果

每次目标测试持续 30 秒，8972-byte UDP payload。表中丢包率为 iperf3 接收端统计；它不是应用 Slice/FEC 恢复后的有效画面丢失率。

| 流数 | socket buffer | pacing | 请求 | 接收 | 丢包 |
|---:|---:|---:|---:|---:|---:|
| 4 | 4 MiB | 默认 | 14.76 Gbit/s | 13.26 Gbit/s | 10.13% |
| 1 | 4 MiB | 默认 | 14.76 Gbit/s | 14.74 Gbit/s | 0.141% |
| 2 | 4 MiB | 默认 | 14.76 Gbit/s | 14.16 Gbit/s | 4.01% |
| 1 | 8 MiB | 默认 | 14.76 Gbit/s | 14.75 Gbit/s | 0.0809% |
| 1 | 8 MiB | 100 µs | 14.76 Gbit/s | 14.58 Gbit/s | 1.14% |
| 1 | 8 MiB | 10 µs | 14.76 Gbit/s | 14.64 Gbit/s | 0.797% |

一次 14.33 Gbit/s、8 MiB、单流、默认 pacing 测试收到 13.52 Gbit/s，丢包 5.64%。同一参数的短时间结果有明显波动；不能从单次较好的结果推断稳定通过。

## 结论

9000 MTU 路径已打通，但本轮目标档 **未通过**。所有 30 秒目标测试都高于设计阶段的 `<0.001%` 丢包门槛；4 路并发会明显恶化，单流 + 8 MiB 是本轮相对较好的测试配置。当前不把 14.76 Gbit/s、8972-byte payload 写成已支持能力，也不把 4 路并发设为默认。

UDP 目标测试还没有模拟实际 32 Slice 的时间结构、XOR 恢复和应用发送线程；iperf3 的丢包不能直接换算为最终画面丢失。下一步应在真实 packetizer/FEC 原型上测 Slice 截止时间、单包恢复和队列水位，并做至少 30 分钟长稳测试。

## 原始结果

- [4 路目标档](../../results/20261214-201208-383/summary.csv)
- [单流/双流目标档](../../results/20261214-201455-331/summary.csv)、[双流结果](../../results/20261214-201530-676/summary.csv)
- [8 MiB buffer](../../results/20261214-201940-978/summary.csv)
- [pacing 100 µs](../../results/20261214-202940-696/summary.csv)、[pacing 10 µs](../../results/20261214-203016-055/summary.csv)


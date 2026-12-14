# 原始以太网帧探测

日期：2026-12-14

## 目的

尝试绕过 IP/UDP 协议栈，在 Thunderbolt / USB4 链路上直接发送 9014-byte Ethernet II 帧（EtherType `0x88B5`），确认能否减少协议栈开销并提高目标码率。

## 测试方式

- Windows Thunderbolt NDIS 接口 GUID：`3DD8ED50-BE20-46D0-B8A2-A76D3C974E6F`，Npcap 已安装且过滤器绑定启用。
- Mac `bridge0` 和成员 `en1` 均配置 MTU 9000。
- Mac libpcap 发送器以 root/BPF 权限在 1 Gbit/s 发送 9014-byte 帧，源 MAC `36:8b:18:92:5e:40`，目标 MAC `12:74:41:41:39:58`。
- Windows Npcap 以 EtherType `0x88B5` 过滤捕获；分别针对 Mac `bridge0` 和 `en1` 发送窗口测试。
- 另尝试以 Windows Npcap 的通用 `len > 0` filter 抓包，同时从 Windows 雷电接口执行普通 ICMP ping，作为 Npcap/网卡捕获控制。

## 结果

- Mac `bridge0` 注入：用户端 `pcap_sendpacket` 报告无错误，约 69,185 帧、5 秒、9014 字节帧，估算线上速率 1.0000 Gbit/s。
- Mac `en1` 直接注入：用户端报告相同的本地发送统计。
- Windows 两次短 Npcap 窗口均记录 0 自定义帧，但接收窗口只有 10–15 秒，Mac 发送和普通 ICMP 控制的启动时序未能确认。
- 后续 120 秒通用 Npcap 窗口捕获到 54 个 Ethernet 帧，`driver_recv=54`、`driver_drop=0`；该窗口内 Windows 雷电接口 10 次 ping 均成功。Mac 的 30 秒 raw sender 结果回报到达时，Windows 窗口已结束，仍无法配对验证自定义帧。

## 结论与限制

当前自定义帧接收结果 **时序未确认、无效**，不能断定 Thunderbolt 路径丢弃了自定义 EtherType。120 秒控制测试证明 Windows Npcap 至少能捕获雷电适配器上的普通 Ethernet 流量。Mac 的 `pcap_sendpacket` 成功只表示本地注入 API 接受了帧，不证明帧已离开接口或抵达 PC。

因此本轮没有有效的原始 Ethernet 接收吞吐/丢包数据，也没有运行高码率 raw-frame 压测。下一步用长接收窗口测 Mac `en1` 自定义帧并确认序号区间。若 NDIS miniport / Thunderbolt IP-over-Thunderbolt transport 只接收 IP 流量，则需要改用受支持的 IP/RDMA 数据路径，而不能把 `pcap_sendpacket` 的本地提交计作链路吞吐。

## 工具

- `tools/network/raw-ethernet-sender.c`
- `tools/network/Test-ThunderboltRawEthernet.ps1`
- Windows 空抓包检查结果：`results/raw-ethernet-compile-probe/receiver.json`
- ICMP 捕获控制结果：`results/raw-ethernet-npcapture-control/receiver.json`（发送时序未确认，不能用于判断 Npcap 捕获能力）
- 初次桥接口与成员接口抓包窗口：`results/raw-ethernet-l2-probe-1g/receiver.json`、`results/raw-ethernet-l2-probe-en1-1g/receiver.json`

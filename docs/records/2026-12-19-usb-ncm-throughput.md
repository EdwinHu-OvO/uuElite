# Mac → Windows USB NCM 单向吞吐

2026-12-19，`exp/stream-via-usb`，基于 `7fe3726`。两轮各 30 秒的 7.5 Gb/s 目标档共收到 **36,935,711 / 36,935,711 帧**，有效载荷实收 **7.26–7.28 Gb/s**。两轮都没有发现序号缺口、乱序或载荷错误。不限速时两次都出现丢帧。本次仅验证单向传输，主项目的 Thunderbolt 传输方案保持不变。

## 链路和驱动

- [Mac 状态](../../results/20261219-153544-421-usb-ncm-mac-win/mac-state.txt)记录了 M4 MacBook Air（Mac16,12，macOS 27.2.1，26B131）作为 USB 设备运行。第一次接线时 XDCI 报 High Speed 480 Mb/s，重新接线后报 SuperSpeed Plus 10 Gb/s。采样时 USB 地址为 13，控制器为 U0，NCM 接口 `en3` 已激活。SSH 只用来启动发送和取回计数，走独立的 `en5`。未启用雷电网桥。
- [Windows 状态](../../results/20261219-153544-421-usb-ncm-mac-win/windows-link.txt)记录了 Ryzen 9 9900X、ROG CROSSHAIR X670E GENE 和 Windows 11 10.0.26300。端口 1 的 `05AC:1905` 同样为地址 13，[EX_V2](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/usbioctl/ns-usbioctl-_usb_node_connection_information_ex_v2_flags) 的 SuperSpeedPlus 运行位为 1。旧 EX 的 Speed=2 和 Mac 网卡显示的 100 Mb/s 都不能用来估算本轮吞吐。
- Windows 原生 `UsbNcm` 两个控制接口报 Code 10，两个数据接口报 Code 28。实读描述符显示控制接口没有中断端点，[微软公开的主机驱动](https://github.com/microsoft/NCM-Driver-for-Windows/blob/master/host/device.cpp)要求该端点。UsbDk 1.0.22 两次临时接管均报 1167。实测改用 [WinUSB 临时绑定](../../results/20261219-153544-421-usb-ncm-mac-win/temporary-binding.txt)，仅操作这台 Mac 的复合父设备。Mac 仍由系统驱动封装 CDC-NCM，Windows 用户态读取 Bulk IN 并解析 NTB16。测试后确认 Windows 恢复 `usb.inf / usbccgp`，实验 GUID 已删除，Mac `en3` 回到 inactive、MTU 1500。原生网卡驱动问题仍在。

## 测量方法

使用[发送器和接收器](../../tools/network/README.md#usb-ncm-单向探针)。Mac 在 `en3` 注入 1514 B Ethernet II 帧，每帧包含 14 B 以太网头、24 B TBRE 探针头和 1476 B 确定性载荷。限速按整帧字节计算，追赶上限 20 µs。Windows 在接口 1 的 alt 1、端点 `0x81` 使用 32 个并行的 31,744 B RAW_IO 读请求。按流号校验序号和全部 1476 B 载荷，忽略无关流量。接收窗口取首末有效帧所属 USB 读完成的 QPC 时间差。按整帧计的速率为接收字节数 × 8 ÷ 接收窗口，载荷速率再乘 1476/1514。丢帧率用发端成功提交帧数减去收端有效帧数，再除以成功提交数。发端 JSON 中的 `wire_gbps` 是以太网物理层估算，不用于 USB 计量。

| 目标 Gb/s | 秒 | Windows 整帧 Gb/s | 载荷 Gb/s | 收到 / 提交 | 丢帧率 | 流号 |
|---|---:|---:|---:|---:|---:|---:|
| 6.5 | 30 | 6.475 | 6.312 | 16,036,519 / 16,036,519 | 0 | 21 |
| 7.0 | 25 | 6.966 | 6.791 | 14,378,460 / 14,378,460 | 0 | 41 |
| 7.5 | 30 | 7.464 | 7.277 | 18,487,433 / 18,487,433 | 0 | 22 |
| 7.5 | 30 | 7.448 | 7.261 | 18,448,278 / 18,448,278 | 0 | 42 |
| 不限速 | 10 | 7.673 | 7.480 | 6,335,035 / 6,338,123 | 0.048721% | 15 |
| 不限速 | 30 | 7.730 | 7.536 | 19,145,085 / 19,145,384 | 0.001562% | 23 |

[全部十档汇总](../../results/20261219-153544-421-usb-ncm-mac-win/summary.csv)中 target=0 表示不限速。[原始目录](../../results/20261219-153544-421-usb-ncm-mac-win/)按 sweep、sustained、repeat 分组，每组包含 Mac JSONL 和 Windows 文本。jumbo 组尝试临时调整 MTU 时 Mac 要求管理员密码，未修改 MTU，发端文件为空，收端只有背景流量，不计入汇总。

## 串流预算

按全帧 3840 × 2160 × 12 bpp 估算，60 fps 需要 5.972 Gb/s，144 fps 需要 14.333 Gb/s，均未包含协议、重传和音频。4K60 值得做真实帧时序验证，4K144 全帧持续更新则超过本次链路容量。没有测 IP、UDP、反向通道、端到端延迟、长稳或真实视频帧率。下一步应测 4K60 帧突发下的排队时延及丢帧，不能用均匀发包的平均带宽判断帧期限。

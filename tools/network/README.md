# 网络与网桥工具

## Thunderbolt 链路测速

脚本：[Test-Thunderbolt.ps1](Test-Thunderbolt.ps1)

该脚本在 Windows 侧调用本机 iperf3，与 Mac 上绑定 Thunderbolt Bridge 地址的 iperf3 服务端进行 TCP 吞吐扫描、复测和双向并发测量。它用于链路基线检查，不代表串流 UDP 性能。

运行要求：Windows PowerShell 5.1 或 PowerShell 7、活动的 Thunderbolt Networking 网卡，以及脚本预期路径下经过哈希校验的 iperf3 文件。Mac 侧先启动绑定网桥地址的 iperf3 服务端，再运行：

```powershell
.\tools\network\Test-Thunderbolt.ps1 -MacIP 169.254.161.184
```

默认测量结果仍写入仓库根目录 `results/<时间戳>/`。使用 `-SelfTest` 时，回环测试结果写入系统临时目录，不会测量雷电链路。详细历史结果和限制见 [测速记录](../../docs/records/2026-12-14-thunderbolt-baseline.md)。

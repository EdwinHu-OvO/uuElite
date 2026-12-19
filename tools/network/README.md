# 网络与网桥工具

## USB NCM 临时绑定

单向探针和视频实验都需要 Windows 能通过 WinUSB 打开 Mac 的 USB 接口。仅在这台 Mac 作为唯一的 `05AC:1905` 复合设备接入时使用[临时绑定工具](ncm-winusb-binding.cpp)。该工具会暂时占用整台 Mac 的 USB 复合设备，期间其他 USB 功能不可用。先在 x64 Native Tools PowerShell 中从仓库根目录构建并做只读检查。

```powershell
$src = (Resolve-Path tools/network/ncm-winusb-binding.cpp).Path
$work = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ("ncm-bind-" + [guid]::NewGuid()))
$exe = Join-Path $work.FullName 'ncm-winusb-binding.exe'
Push-Location $work.FullName
try {
    cl.exe /nologo /EHsc /std:c++17 /O2 /W4 /MT $src
    if ($LASTEXITCODE -ne 0) { throw "编译失败" }
    & $exe
    if ($LASTEXITCODE -ne 0) { throw "不满足临时绑定条件" }
} finally { Pop-Location }
```

准备好两端程序后，显式传入 `measure` 并确认 UAC。保持设备连接，不要强制终止工具。看到 `WinUSB test window` 后启动测试，最多有 5 分钟。

```powershell
$binding = Start-Process -FilePath $exe -ArgumentList 'measure' -WorkingDirectory $work.FullName -Verb RunAs -WindowStyle Hidden -PassThru
$log = Join-Path $work.FullName 'binding.log'
Get-Content $log
```

关闭两端程序后，在同一 PowerShell 提前结束绑定。工具收到标记或超时后会移除临时接口 GUID 并尝试恢复 `usbccgp`。确认日志中有 `remove temporary interface GUID=0` 和 `restored usbccgp`。若进程中断或恢复失败，需在设备管理器中检查该 Mac 的父设备并恢复 USB 复合设备驱动。

```powershell
New-Item -ItemType File -Path (Join-Path $work.FullName 'finish.flag')
$binding.WaitForExit()
Get-Content $log
```

## USB NCM 串流复测

在两端分别构建 release。Windows 运行 `cargo build --locked --release -p windows-present-probe`，Mac 运行 `cargo build --locked --release -p macos-capture-probe && bash tools/platform/Bundle-CaptureProbe.sh release`。Mac 需要屏幕录制和 BPF 读写权限，用 `ioreg -r -c AppleUSBDeviceNCM11Data -w0` 确认设备端接口名。以下命令使用本次的 `en3`。

按上节临时绑定 WinUSB。先在 Windows 仓库根目录用新的 PowerShell 启动接收端。环境变量仅供本次测试，结束后关闭该终端。

```powershell
$out = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ("ncm-stream-" + [guid]::NewGuid()))
$env:UUELITE_LOG_DIR = $out.FullName
$env:UUELITE_TRACE = Join-Path $out.FullName 'windows-trace.csv'
$env:UUELITE_NCM = '1'
$env:UUELITE_AUTOSTART = '1'
$env:UUELITE_SECONDS = '80'
Start-Process -FilePath .\target\release\windows-present-probe.exe -ArgumentList '--stream' -Wait
```

在 Mac 仓库根目录紧接着启动发送端。保留动画窗口可见。全帧模式从真实采集回调按档位采样，静止桌面可能不足 60 fps。实验只启用视频与会话控制。

```sh
out=$(mktemp -d)
echo "$out"
open -n -W --env UUELITE_NCM=en3 --env UUELITE_AUTOSTART=1 \
  --env UUELITE_PROFILE=4k60-12bpp --env UUELITE_MIN_FRAME_FPS=144 \
  --env UUELITE_FULL_FRAME=1 --env UUELITE_ANIMATE=1 --env UUELITE_SECONDS=65 \
  --env UUELITE_PACING_MBPS=820 --env UUELITE_TX_BATCH=3 \
  --env UUELITE_LOG_DIR="$out" --env UUELITE_TRACE="$out/mac-trace.csv" \
  "./uuElite Capture Probe.app" --args --stream
```

两端退出后按上节恢复驱动。把两份 trace CSV 和两个会话 JSONL 放在同一个新目录中，用 `python tools/network/analyze-ncm-stream.py <目录>` 复算。每个目录要求两端各一次完整的 4K60 会话。已有数据见[实测记录](../../docs/records/2026-12-19-usb-ncm-stream.md)。

## USB NCM 单向探针

[Windows 接收器](windows-ncm-receiver.cpp)只读取 Apple `05AC:1905` 的第一组 NCM 数据，用于 [USB 单向实测](../../docs/records/2026-12-19-usb-ncm-throughput.md)。它要求该设备实例已临时绑定 WinUSB，并发布实验接口 GUID `{4FA0DD9A-072A-473A-9BE3-AD32931CE6ED}`。探针不负责更换驱动。默认 `usbccgp` 绑定下它会报告找不到实验设备。测量结束需恢复原绑定并移除临时 GUID。

在 x64 Native Tools PowerShell 中从仓库根目录编译到临时目录，运行 45 秒。

```powershell
$src = (Resolve-Path tools/network/windows-ncm-receiver.cpp).Path
$dir = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ("ncm-" + [guid]::NewGuid()))
Push-Location $dir.FullName
try {
    cl.exe /nologo /EHsc /std:c++17 /O2 /W4 /MT $src
    if ($LASTEXITCODE -ne 0) { throw "接收器编译失败" }
    .\windows-ncm-receiver.exe 45
} finally { Pop-Location }
```

等接收器打印 `READY`，在 Mac 仓库根目录运行下列命令。先确认本机的 USB 设备端接口名，本次为 `en3`，需有 BPF 写权限。

```sh
work=$(mktemp -d)
clang -O3 -Wall -Wextra tools/network/raw-ethernet-sender.c -lpcap -o "$work/tx"
dev=en3
src=$(ifconfig "$dev" | awk '/ether / {print $2; exit}')
"$work/tx" --interface "$dev" --source "$src" --destination 02:55:55:45:4c:01 \
  --frame-bytes 1514 --seconds 30 --gbps 7.5 --max-catchup-us 20 --stream-id 22
```

一次接收窗口内每轮使用不同的 `--stream-id`。接收器输出每个流的帧数、字节数、序列缺口、逆序或重复数、载荷校验错误数以及接收秒数。用发端 `frames` 与收端同流帧数核对首尾丢包。退出码 1 表示参数或设备错误，2 表示出现格式异常的 NTB，3 表示没有收到测试帧。退出码 0 仍需检查丢帧和校验统计。

## Thunderbolt 链路测速

脚本：[Test-Thunderbolt.ps1](Test-Thunderbolt.ps1)

该脚本在 Windows 侧调用本机 iperf3，与 Mac 上绑定 Thunderbolt Bridge 地址的 iperf3 服务端进行 TCP 吞吐扫描、复测和双向并发测量。它用于链路基线检查，不代表串流 UDP 性能。

运行要求：Windows PowerShell 5.1 或 PowerShell 7、活动的 Thunderbolt Networking 网卡，以及脚本预期路径下经过哈希校验的 iperf3 文件。Mac 侧先启动绑定网桥地址的 iperf3 服务端，再运行：

```powershell
.\tools\network\Test-Thunderbolt.ps1 -MacIP 169.254.161.184
```

默认测量结果仍写入仓库根目录 `results/<时间戳>/`。使用 `-SelfTest` 时，回环测试结果写入系统临时目录，不会测量雷电链路。详细历史结果和限制见 [测速记录](../../docs/records/2026-12-14-thunderbolt-baseline.md)。

## UDP 载荷与码率压测

脚本：[Test-ThunderboltUdp.ps1](Test-ThunderboltUdp.ps1)

在 Mac 的 Thunderbolt Bridge 地址上启动 iperf3 服务端，然后从仓库根目录运行：

```powershell
iperf3 -s -B <Mac 网桥 IPv4> -p 5201
```

```powershell
.\tools\network\Test-ThunderboltUdp.ps1 -MacIP 169.254.161.184
```

脚本读取 Windows 雷电接口的 IP MTU，先以 1 Gbit/s 扫描多个 UDP 数据报长度，再按 5、10、14.8、17.7 Gbit/s 对最大可用载荷做双向阶梯压测。`-ParallelStreams 4` 会将总目标码率平均分配给 4 路 UDP 流，用于避开单流 CPU/队列瓶颈；默认 `-SocketBuffer 4M` 用于减少 socket 缓冲区耗尽，`-PacingTimerUs 100` 用于降低发送突发，实际效果仍需测量。可用 `-DurationSeconds`、`-RatesGbps`、`-Direction`、`-ParallelStreams`、`-SocketBuffer`、`-PacingTimerUs` 和 `-UdpPayloadBytes` 调整测试范围。每次运行的 JSON、stderr 和 `summary.csv` 写入仓库根目录 `results/<时间戳>/`。压测会占用大量链路带宽，运行期间不要用该接口承载其他流量。

## 设计目标档测试

附件方案的 9 KB MTU、24 字节应用头和 8948 字节应用载荷对应约 8972 字节 UDP payload。两端 MTU 对齐并确认 DF 探测成功后，使用 4 路流测试 Mac → Windows 主方向：

```powershell
.\tools\network\Test-ThunderboltUdp.ps1 -MacIP 169.254.161.184 -Direction MacToWindows -DurationSeconds 30 -ParallelStreams 1 -SocketBuffer 8M -PacingTimerUs 10 -RatesGbps @(14.76) -UdpPayloadBytes @(8972)
```

这只是目标档探测命令；当前 iperf3 实测尚未满足丢包门槛，因此不能当作产品默认配置。

## Rust P0 UDP/NACK 验证器

验证器位于 [poc-udp-runner](poc-udp-runner/)；协议与接收/发送核心仍在纯 Rust crate 中。它在 macOS 和 Windows 上对 IPv4 socket 设置 `IP_DONTFRAG` / `IP_DONTFRAGMENT`，并报告实际 socket 缓冲区。构建与测试：

```powershell
cargo run -p poc-udp-runner --release -- sender --bind 169.254.161.184:47000 --peer 169.254.40.73:47000 --control-bind 169.254.161.184:47001 --seconds 60 --gbps 14.76
```

```powershell
cargo run -p poc-udp-runner --release -- receiver --bind 169.254.40.73:47000 --control-bind 169.254.40.73:47001 --control-peer 169.254.161.184:47001 --seconds 65 --drop-permille 5
```

接收端在启动发端前运行，默认关闭热循环内的周期性 stderr 输出以避免 Windows 重定向 I/O 阻塞（需要进度输出时可加 `--verbose-progress`）。`--drop-permille 5` 在接收应用层按约 0.5% 随机丢弃数据报（含重传包），用于验证真实反向 NACK 往返；该注入点不模拟网卡/驱动层丢包。结果由接收器 JSON 输出和两端标准错误日志组成，必须存入新的 `results/<时间戳>/` 子目录。

主测试路径应优先通过已授权的 Windows 防火墙规则直连运行 `poc-udp-runner.exe`（无需中转）。仅在临时无法配置防火墙规则的受限环境下，才可使用 [Start-PocUdpRelay.ps1](Start-PocUdpRelay.ps1) 作为备用用户态转发器，且相关结果必须单独注明，不能替代直连验收。PowerShell relay 需先启动：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\tools\network\Start-PocUdpRelay.ps1 -DurationSeconds 75
```

然后让 Rust 接收器监听 `127.0.0.1:47002`、控制端口绑定 `127.0.0.1:47004` 并把 NACK 发往 `127.0.0.1:47003`。

## 平滑 Pacing UDP 压测（零特权，支持 MTU 9000 / 16000）

发送端源码：[udp-pacing-sender.c](udp-pacing-sender.c)（标准 POSIX `send()` + `IP_DONTFRAG` + `--max-catchup-us`）；Windows 接收端：[Test-ThunderboltUdpPaced.ps1](Test-ThunderboltUdpPaced.ps1)（直接调用 `ws2_32.dll` `recv()` + 64 MiB `SO_RCVBUF`）；SSH 自动编排：[Invoke-ThunderboltUdpPacedSweep.ps1](Invoke-ThunderboltUdpPacedSweep.ps1)。两端均无需 root/BPF 或 Npcap。

在 Mac 编译发送端：

```sh
clang -O3 -Wall -Wextra -std=c11 /tmp/uuelite-udp-pacing-sender.c -lm -o /tmp/uuelite-udp-pacing-sender
```

Mac 雷电网桥（`bridge0` / `en1` / `en2`）配置为 MTU 16000 后，从 Windows 仓库根目录运行 15,972B 不分片 UDP 持续扫频：

```powershell
.\tools\network\Invoke-ThunderboltUdpPacedSweep.ps1 -RatesGbps @(14.76, 16.0, 17.7) -PayloadBytes 15972 -DurationSeconds 30 -MaxCatchupUs 20 -RunTag 'udp-paced-mtu16000-sustained-30s'
```

完整实测与双向控制/NACK RTT 结果见 [MTU 16000 平滑 Pacing UDP 实测记录](../../docs/records/2026-12-14-udp-mtu16000-baseline.md)。是否满足 30 分钟长稳门槛仍按 [Roadmap](../../docs/roadmap.md) 验收。

## 原始 Ethernet 帧压测与自动同步扫频

发送器源码：[raw-ethernet-sender.c](raw-ethernet-sender.c)；Windows 接收器：[Test-ThunderboltRawEthernet.ps1](Test-ThunderboltRawEthernet.ps1)；SSH 自动同步编排脚本：[Invoke-ThunderboltRawEthernetSweep.ps1](Invoke-ThunderboltRawEthernetSweep.ps1)。发送器用 Mac libpcap/BPF 注入自定义 EtherType（默认 `0x88B5`）的 Ethernet II 帧，不生成 IP/UDP 头，支持 `--stream-id` 隔离轮次和 `--max-catchup-us` 抑制发端调度追赶突发；接收器使用零分配 `unsafe` 指针解析、Npcap 大缓冲（默认 128 MiB 内核缓冲 / 8 MiB 用户缓冲 / 512 KiB `mintocopy`），支持全载荷抽检、连续丢包长度分布和 `ReadyFile`/`StopFile` 同步。

### 自动化 SSH 同步扫频（推荐）

先在 Mac 上把 `/dev/bpf*` 授权给 `access_bpf` 组（`sudo chgrp access_bpf /dev/bpf* && sudo chmod g+rw /dev/bpf*`），编译发送器到 `/tmp/uuelite-raw-ethernet-sender`：

```sh
clang -O3 -Wall -Wextra -std=c11 /tmp/uuelite-raw-ethernet-sender.c -lpcap -lm -o /tmp/uuelite-raw-ethernet-sender
```

随后在 Windows 仓库根目录执行自动同步扫频（结果写入 `results/<时间戳>-<RunTag>/`）：

```powershell
.\tools\network\Invoke-ThunderboltRawEthernetSweep.ps1 -Interfaces @('bridge0','en1') -RatesGbps @(14.76, 17.7) -FrameBytes 9014 -SnapLen 9014 -MaxCatchupUs 20 -DurationSeconds 30 -RunTag 'l2-9014-sustained-30s'
```

### 手动单次测量

也可在两个终端手动配合运行：Windows 先启动接收器，看到 `Capturing ...` 后在 Mac 执行发送命令：

```powershell
$runId = Get-Date -Format 'yyyyMMdd-HHmmss'
.\tools\network\Test-ThunderboltRawEthernet.ps1 -RunId $runId -DurationSeconds 60 -SnapLen 9014 -ExpectedFrameBytes 9014 -StreamId 1
```

```sh
/tmp/uuelite-raw-ethernet-sender --interface bridge0 --source 36:8b:18:92:5e:40 --destination 12:74:41:41:39:58 --seconds 30 --gbps 14.76 --frame-bytes 9014 --stream-id 1 --max-catchup-us 20
```

最新完整实测与限制见 [原始 Ethernet II 巨帧带宽与丢包实测](../../docs/records/2026-12-14-raw-ethernet-throughput.md)。

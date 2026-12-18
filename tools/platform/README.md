# 平台探针与 P2 串流

从仓库根目录运行，固定工具链见 `rust-toolchain.toml`，依赖见 Cargo.lock。

## Windows

```powershell
cargo build --locked -p windows-present-probe --release
./tools/platform/Run-WindowsProbe.ps1 -Seconds 30
cargo run --locked -p poc-control
```

原生 D3D12 探针限时 3–120 秒，目标提交节奏 144 Hz，移动 BGRA 色块，自动 resize 两次。输出每帧原始样本和汇总；并非 GPU timestamp 或光子延迟。内存采样写入同一新目录。直接关闭窗口可验证提前退出。探针使用当前窗口 client size，并不宣称测试了 4K 上传。

## macOS

工作目录使用 `~/Projects/uuElite`，应用放在项目根目录以便系统设置授权。

双击 `uuElite Capture Probe.app` 进入「设备」。开始发送时检查屏幕录制权限。实时串流使用 CGDisplayStream，带 `BGRA 3 10` 等参数启动时执行 ScreenCaptureKit 限时探针。

```bash
cargo build --locked -p macos-capture-probe -p poc-control
bash tools/platform/Bundle-CaptureProbe.sh
open 'uuElite Capture Probe.app' --args --request-permission
# 在系统设置中完成授权后：
UUELITE_ANIMATE=1 cargo run --locked -p poc-control
bash tools/platform/Run-MacCaptureProbes.sh
```

采集已有主显示器，输出缩放为 3840×2160，请求 144 Hz；依次 BGRA/l10r × queueDepth 3/4/5，每项 10 秒。`UUELITE_ANIMATE=1` 给 GPUI 加移动色块作为桌面动态刺激；应保持该窗口可见并记录遮挡/桌面内容。静态桌面会少发 complete 帧，间隔大于 1.5 周期只叫 gap，不能直接算采集丢帧。

脚本创建 `results/<timestamp>-p1-*`，若目录存在则失败，不覆盖旧结果。远程结果另复制到本仓库新的结果目录。

## GPUI

两端相同代码；`UUELITE_PEER` 配置对端 IP，端口 47000/47001 沿用 P0 默认值。独立 `poc-control` 仍为本地诊断；平台程序默认接入真实 P2 启停与网络指标。`UUELITE_SMOKE_SECONDS=15` 自动退出并输出启动/首轮渲染/完成日志。

macOS 使用 `gpui_platform/runtime_shaders`，不要求离线 `metal` 编译器；采集 bindings 的 Swift compatibility 库由平台 build.rs 经 xcrun 定位，支持完整 Xcode 与 CLT 安装。

## P2 1080p60 BGRA 直通

两端使用 release，Mac 应用仍放 `~/Projects/uuElite/uuElite Capture Probe.app`。GPUI macOS 必须同时启用 `font-kit`（否则只有布局，没有文字）。

```powershell
cargo build --locked --release -p windows-present-probe
./tools/platform/Run-WindowsStream.ps1 -Seconds 660 -Resize
# 独立故障测试：每千包丢 5 包，启停/重连/4 秒双向丢包模拟
./tools/platform/Run-WindowsStream.ps1 -Seconds 90 -DropPermille 5 -Faults -Resize
```

在 Mac 项目目录：

```bash
cargo build --locked --release -p macos-capture-probe
bash tools/platform/Bundle-CaptureProbe.sh release
bash tools/platform/Run-MacStream.sh 650 1400
# 另行验证发端的 stop/start/reconnect：
bash tools/platform/Run-MacStream.sh 80 1400 1
```

`1400` 是包内发送 pacing 的 **MB/s（十进制字节，对应 11.2 Gbps 瞬时预算，远低于 P0 验证的 14.76–17.7 Gbps 零丢包上限）**，并非 Mbps。平均流量由真实采集帧率决定。脚本创建独立时间戳结果目录，写入每秒指标、每两秒内存与 CPU。先开接收端再开发送端；已有 Mac 应用应先关闭。脚本不自动覆盖结果。`UUELITE_PEER` / `UUELITE_BIND` 可覆盖对端/本地 IPv4，固定视频口 47000、控制口 47001。Windows 防火墙需允许视频和控制端口入站，使用音频时还需允许 UDP 47003。Windows 未收到音频时可在「设备 → 系统音频」点击「允许接收音频」。系统授权后只为当前程序、本机和对端 IP、双端 UDP 47003 创建入站规则，接收线程会继续等待首包，无需重启视频。

默认打开串流控制面，旧脚本可继续使用 `--stream`。`UUELITE_AUTOSTART=1` 自动开始，`UUELITE_SECONDS=0` 不自动结束。关闭 Windows 视频窗会停止接收并保留控制面，关闭控制面会退出整个应用。Mac `UUELITE_ANIMATE=1` 为采集提供动态刺激。测试变量 `UUELITE_TEST_FAULTS=1`、`UUELITE_TEST_RESIZE=1` 仅用于验证，正常运行应关闭。

丢包注入包含重传包；`requested` 是 NACK 请求缺口数，`recovered` 仅表示接收端确认恢复数，`retransmitted` 是发端尝试补发数。界面 NACK gap estimate 是 requested / received 的诊断估计，不能当作精确物理链路原始丢包率。延迟分位数统计最近 4096 个样本；不代表跨机单向或屏幕光子延迟。

## P3 12 bpp 编解码验证（Metal / HLSL / CPU Oracle）

两端 release 构建并打包 Mac `.app` 后，从仓库根目录运行一键双端验证（输出归档至新 `results/<timestamp>-p3-codec/`）：

```powershell
cargo build --locked --release -p windows-present-probe
./tools/platform/Run-CodecVerify.ps1
```

也可在单机直接执行：
- Windows：`./target/release/windows-present-probe.exe --codec-verify`（校验黄金向量 + 4K 全帧 0 bit 差异 + 32 Slice 局部更新 + D3D12 GPU Timestamp 耗时 + 四象限 PSNR）
- macOS：`./target/release/macos-capture-probe --codec-verify`（校验打包缓冲与 `BGR10A2Unorm` 纹理 0 bit 差异 + Metal GPU Timestamp 耗时），以及 `open -n -W 'uuElite Capture Probe.app' --args --codec-live`（校验真实 ScreenCaptureKit `l10r` → `CVMetalTextureCache` 零拷贝编码 0 bit 差异）

## P4 4K144 12 bpp 实时串流与日常日志累计

在「设置 → 视频」选分辨率和目标帧率后点击「应用」。Mac 启动时读取主屏桌面和原生像素尺寸，Windows 连接后可请求同一组档位。切换时重新握手，图像、音频和输入会短暂中断。目标帧率可选 60、90、120 或 144 fps，实际值受显示刷新率、内容变化和链路带宽影响。详见[协议与限制](../../docs/records/2026-12-18-stream-resolution.md)。

默认选择长边不超过 3840 的最高可用档位，目标 144 fps。原有 `UUELITE_PROFILE` 环境变量仍支持以下 6 个启动档位。`1080p60-raw`、`1080p60-12bpp`、`1440p120-12bpp`、`4k60-12bpp`、`4k120-12bpp`、`4k144-12bpp`。接收端在握手阶段根据 `Hello` 自动协商档位并重建原生 D3D12/DXGI 管线（`RawPassthrough` 使用 `BGRA8`，`Block12bppV1` 使用 `R10G10B10A2_UNORM` + HLSL Compute 解码）。

日常手动启动 PoC（自动写持久化 JSONL 日志，在「本机」查看日志路径）：

```powershell
# Windows 接收端（日志默认写入 %LOCALAPPDATA%\uuElite\logs\uuelite-windows-*.jsonl）
.\target\release\windows-present-probe.exe
```

```bash
# macOS 发送端（日志默认写入 ~/Library/Logs/uuElite/uuelite-macos-*.jsonl）
open -n 'uuElite Capture Probe.app'
# 如需切换档位或指定日志目录：
open -n 'uuElite Capture Probe.app' --env UUELITE_PROFILE=4k120-12bpp --env UUELITE_LOG_DIR="$HOME/uuElite-logs"
```

- 环境变量 `UUELITE_LOG_DIR` 可覆盖日志目录；设为 `off` / `0` 时关闭文件落盘（自动化脚本 `Run-WindowsStream.ps1` / `Run-MacStream.sh` 默认传 `off`，避免与 `results/` 重复归档）。
- 环境变量 `UUELITE_FULL_FRAME=1` 可临时关闭 macOS `dirtyRects` 局部 Slice 增量更新，强制每帧全帧编码/发包用于 A/B 对比；`UUELITE_TX_BATCH` 可调整 `sendmsg_x` 每批包数（默认 `25`，范围 `1..=32`）。
- 反向键鼠共用 TCP 47002。Windows 从绑定网卡主动连接 Mac，Mac 需允许该端口入站，并在「系统设置 → 隐私与安全性 → 辅助功能」中授权 `uuElite Capture Probe.app`。旧 UDP 鼠标客户端不兼容。仅在可信直连网桥上使用。
- 双击两端程序打开「设备」，先在 Windows 点击「开始接收」，再在 Mac 点击「开始发送」。完成握手后 Windows 自动打开视频窗。键鼠状态变为「已连接」后点击 Windows 视频窗操作。F11 切换全屏，Alt+F4 关闭本地窗口。默认 Ctrl 对应 Command、Win 对应 Control、Alt 对应 Option，可在 Windows「设置」中关闭 Ctrl 与 Command 互换。「本机」显示统计和会话日志路径。
- 性能统计按秒更新，显示在两端底栏、Windows 视频窗标题栏和 F11 全屏悬浮栏。「设置 → 串流」可隐藏统计，也可单独关闭音频。
- Mac 首次发送系统声音需要系统音频录制权限。默认 48 kHz，可切换至 96 kHz。Windows 跟随发送端，使用默认播放设备。每包为 5 ms 的双声道 PCM16，音频开关和设备重试独立于视频。详见[音频协议](../../docs/protocol/audio-v1.md)。
- 汇总多份日常会话日志（只读 stdout 输出，不修改原日志）：

```powershell
python tools/platform/summarize_logs.py "$env:LOCALAPPDATA\uuElite\logs"
```

macOS 自动化脚本第 4 参数支持指定档位（默认 `4k144-12bpp`、pacing `2050`）：

```bash
bash tools/platform/Run-MacStream.sh 60 2050 0 4k144-12bpp
```

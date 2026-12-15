# P1 平台探针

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

双击 `uuElite Capture Probe.app` 现在会打开持久的 GPUI 窗口，并显示屏幕录制授权状态。带 `BGRA 3 10` 等参数启动时才执行无窗口限时采集。此前无参数也是无窗口 10 秒探针，正常退出容易被误认为无法打开。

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

两端相同代码；`UUELITE_PEER` 配置显示的对端 IP，端口 47000/47001 沿用 P0 默认值。P1 按钮控制本地诊断计时，网络指标尚未接入，真实启停流在 P2 实现。`UUELITE_SMOKE_SECONDS=15` 自动退出并输出启动/首轮渲染/完成日志。

macOS 使用 `gpui_platform/runtime_shaders`，不要求离线 `metal` 编译器；采集 bindings 的 Swift compatibility 库由平台 build.rs 经 xcrun 定位，支持完整 Xcode 与 CLT 安装。

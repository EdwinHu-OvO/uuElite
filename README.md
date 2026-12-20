# uuElite

uuElite 用于 **macOS 发起串流、Windows 接收画面**。默认通过 Thunderbolt / USB4 网桥传输视频、音频和反向键鼠控制。两端也可在「设备 → 传输方式」选择 USB NCM 直连，目前仅支持视频。

### 通过 USB NCM 连接

1. 用支持高速数据的 USB-C 线连接两台设备。两端均停止串流并选择「USB NCM」。Mac 需要屏幕录制和 BPF 读写权限，目前验证的设备为 Apple `05AC:1905`，USB 10 Gb/s。
2. Windows 点击「授权并接收」。如果尚未绑定 WinUSB，按系统提示确认 UAC。接收期间将临时占用该 Mac 的 USB 复合设备。确认显示「WinUSB · MTU 16000」。
3. Mac 点击「开始发送」。发送端自动识别活动的 USB NCM 接口，默认档位为 3840 × 2160、60 fps。两端应显示一致的 MTU，Windows 独立视频窗口支持 F11。
4. 先停止发送，再停止接收。待 Windows 显示「已停止」后再拔线或切回网桥。程序仅恢复自己临时切换的驱动。如果提示恢复失败，请在设备管理器中检查该 Mac 的 USB 复合设备驱动。

当前选择仅在本次运行有效。请仅用于可信设备直连。详见[传输方式与授权](docs/records/2026-12-20-transport-selection.md)和[4K60 短测结论](docs/records/2026-12-20-usb-ncm-jumbo.md)。

PoC 的 P0–P4 验收及功耗数据来自此前的 ScreenCaptureKit 版本。当前实时路径已改用 CGDisplayStream，并加入 TCP 键鼠和独立 UDP 系统音频。新版的帧率、功耗、音画同步和交互延迟仍待双机实测。

## 技术架构

- **客户端界面**：macOS 与 Windows 端均使用 Rust + GPUI（`0.3.0`，Rust 工具链固定于 `rust-toolchain.toml`）；GPUI 负责启停、重连、档位状态与实时遥测。
- **Rust 共享核心**（均启用 `unsafe_code = "forbid"`，零平台 SDK 依赖）：
  - `crates/stream-protocol`：32 字节公共包头、Hello/HelloAck/Nack/FrameMeta/AudioPcm/MouseInput/KeyboardInput 线格式；
  - `crates/stream-core`：有界 `SendRing`、平滑 `Pacer`、乱序重组与局部 Slice 1-RTT NACK 状态机；
  - `crates/stream-codec`：`Block12bppV1`（8×1 96-bit 固定码率 10-bit RGB）CPU 参考编解码器与黄金向量；
  - `crates/poc-session` / `crates/poc-control`：跨平台多档位会话调度、零拷贝发送抽象、持久化 JSONL 会话日志与共享 GPUI 面板。
- **传输层**：Thunderbolt / USB4 直连网桥（MTU `16000`），键鼠通过 TCP `47002` 回传。视频和会话控制使用 UDP `47000` / `47001`，`IP_DONTFRAG=1`，单包上限 15,972 B；macOS 侧通过原生 `sendmsg_x` 散射批量发包（默认 25 包/批次）+ 零自旋休眠式 Pacing。
- **平台原生媒体与交互路径**：
  - **macOS 发送端**（`platform/macos`）：CGDisplayStream `l10r` → IOSurface → `CVMetalTextureCache` 零拷贝 `R32Uint` 绑定 → 异步 Metal Compute 编码（基于 `dirtyRects` 元数据的局部 Slice 增量更新 + 滞回防抖 + 轮询滚刷防残影）→ 7 槽共享 `MTLBuffer` 零拷贝散射发包；CoreGraphics `CGEvent` 反向键鼠注入。
  - **Windows 接收端**（`platform/windows`）：Winsock 接收 + 2 槽异步 D3D12 HLSL Compute 局部解码至持久化 `R10G10B10A2_UNORM` UAV + DXGI `ALLOW_TEARING` 独立原生窗口呈现（支持 `F11` 无边框全屏与自动隐藏重复本地光标）+ Win32 键鼠事件采集。
  - **[系统音频](docs/protocol/audio-v1.md)** 通过 Core Audio tap → UDP `47003` → WASAPI 传输，使用独立线程和有界队列。

完整设计与协议文档见 [文档索引](docs/README.md)：[系统设计摘要](docs/design/system-overview.md)、[架构设计](docs/design/architecture.md)、[技术栈](docs/design/technology-stack.md)、[视频传输协议 v1](docs/protocol/video-transport-v1.md)、[12 bpp 编解码规范 v1](docs/protocol/codec-12bpp-v1.md)、[交互控制协议 v2](docs/protocol/interaction.md)。

## 实测结果摘要

测试环境：MacBook Air M4（macOS `26B131`，`bridge0` MTU `16000`）→ Windows 11（Ryzen 9 9900X + RTX 4070 Ti SUPER，`NlMtu 16000`）雷电直连，无 relay。

- **4K144 30 分钟连续烤机**（[PoC 验收报告](docs/records/2026-12-15-poc-acceptance.md)）：稳态呈现 **143.34 fps / 14.30 Gbps**（累计 255,014 帧 / 3.18 TB / 2.04 亿包），**0 过期帧、0 错、内存零泄漏**；0.5% 人工丢包 + 5 次会话重连 + Resize 演练下 1-RTT NACK 恢复率 **99.40%–99.55%**。
- **12 bpp 编解码校验**（[P3 实测记录](docs/records/2026-12-15-p3-codec-12bpp.md)）：CPU Oracle / Metal / HLSL 三端 **0 bit 差异**；10-bit 平滑渐变无损（∞ dB），IDE/AA 文字 50.95 dB，游戏纹理 44.44 dB。
- **macOS 功耗与资源优化**（[功耗优化记录](docs/records/2026-12-15-macos-power-optimization.md)，M4 `libIOReport` 硬件读数）：
  - 日常静止/微动桌面（脏 Slice）：整颗 M4 SoC 仅 **0.453 W**（仅比空载 0.294 W 高 0.159 W，GPU **0.088 W**）；
  - 144 Hz 高频局部窗口动画（占屏高 58%）：整颗 M4 SoC 功耗从 12.12 W 降至 **6.99 W（-42.3%）**，应用进程 CPU 从 73.5–103.1% 降至 **23.9–26.0%**，呈现仍保持 **143.25 fps / 0 NACK**；
  - 局部更新下软件分段与 GPU 耗时：Mac `callback_to_send` P50 **9.37 ms** / `gpu_encode` P50 **2.27 ms**，Windows `receive_to_upload` P50 **0.370 ms** / `gpu_decode` P50 **0.334 ms** / `present_call` P50 **0.132 ms**（本机分段计时，不含高速相机端到端光子延迟测量）。

## 仓库结构

```text
.
├── AGENTS.md                 # Agent 行为和项目约束
├── Cargo.toml                # Rust workspace（工具链固定于 rust-toolchain.toml）
├── Cargo.lock
├── crates/
│   ├── stream-protocol/      # 跨平台线格式协议 v1（视频 / 控制 / FrameMeta / MouseInput / KeyboardInput）
│   ├── stream-core/          # 共享会话、Pacer、SendRing 与局部 Slice 重组状态机
│   ├── stream-codec/         # Block12bppV1 CPU 参考实现与黄金测试向量
│   ├── poc-session/          # 多档位会话、零拷贝发包抽象与持久化 JSONL 日志
│   └── poc-control/          # 双端共享 GPUI 0.3.0 控制与遥测界面
├── platform/
│   ├── macos/                # CGDisplayStream + Core Audio + Metal R32Uint 编码 + sendmsg_x + CGEvent 键鼠注入
│   └── windows/              # Winsock + D3D12 HLSL 局部解码 + DXGI 独立呈现 + WASAPI + Win32 键鼠采集
├── docs/
│   ├── README.md             # 文档索引和过程记录入口
│   ├── design/               # 系统与架构设计
│   ├── protocol/             # 视频传输、12 bpp 编解码与交互控制协议
│   ├── plans/                # 分阶段 PoC 执行计划
│   └── records/              # 全阶段实测记录、功耗优化与 PoC 验收报告
├── tools/
│   ├── README.md             # 工具脚本组织约定
│   ├── network/              # 雷电网桥测速与 P0 UDP/NACK 压测工具
│   └── platform/             # 平台探针、双端串流脚本、打包脚本与日志汇总工具
└── results/                  # 原始实测归档（只增不改）
```

## 开发状态

- [x] P0：MTU 16000 零特权平滑 UDP + 有界 1-RTT NACK 传输底座与跨机 14.8 Gbps 实测
- [x] P1：macOS ScreenCaptureKit / Windows D3D12+DXGI 独立窗口探针与双端 GPUI 0.3.0 控制面
- [x] P2：1080p60 实时桌面直通、热路径瓶颈修复与真实雷电热插拔重连验证
- [x] P3：`Block12bppV1` 规范冻结、CPU Oracle 与 Metal / HLSL Compute 0-bit 一致性实测
- [x] P4：6 档位动态协商、4K144 阶梯调优、故障演练、30 分钟连续烤机验收与日常持久化日志
- [x] macOS CPU/GPU 功耗优化：零拷贝 `MTLBuffer` + `sendmsg_x(25)`、零自旋 Pacing、`R32Uint` 编码与 `dirtyRects` 增量 Slice
- [x] Windows → macOS 反向键鼠控制（TCP 47002，鼠标移动、多键、拖拽、双三击、纵横滚轮，键盘按下、重复、释放及失焦清理）
- [ ] `CGVirtualDisplay` 原生虚拟显示器托管（含与串流分辨率 1:1 对齐以消除系统缩放 GPU 开销）
- [ ] 自动链路建链与退出还原（macOS `bridge0` MTU 16000 重启/热插拔自愈）
- [ ] 高速相机端到端光子延迟（Glass-to-Glass）仪器实测与音频串流评估

## 构建与运行

双击 Windows 的 `windows-present-probe.exe` 与 Mac 的 `uuElite Capture Probe.app` 即可进入「设备」，`--stream` 仍兼容旧脚本。先在 Windows 点「开始接收」，再在 Mac 点「开始发送」。Windows 完成视频握手后才打开视频窗，关闭视频窗可停止接收并保留控制面。

在「设置 → 视频」选择串流分辨率和目标帧率，点击「应用」。Mac 可在连接前设置，Windows 在连接后读取 Mac 的可用档位。分辨率最高可选主显示器原生尺寸，受[编码与分包上限](docs/records/2026-12-18-stream-resolution.md)约束。原生大于当前桌面像素时会放大输出，应用不会改变 Mac 的显示模式。换档会短暂重连，设置仅在本次运行有效。

Windows 视频窗可自由调整大小，F11 切换全屏。画面保持串流宽高比并居中，黑边不接收远端点击或滚轮。

点击视频窗后通过 [Raw Input](docs/records/2026-12-18-video-viewport-raw-keyboard.md) 回传物理按键，文字由 Mac 输入法处理。Windows 仍可响应系统快捷键，Alt+F4 关闭本地视频窗。默认 Ctrl 对应 Command、Alt 对应 Option，Windows「设置」页可关闭 Ctrl 与 Command 互换。Mac 需允许 TCP 47002 入站并授予辅助功能权限，旧 UDP 鼠标端不兼容。仅在可信直连环境使用。

两端控制面底栏和 Windows 视频窗标题栏显示性能统计，F11 全屏时使用悬浮栏。「设置」可隐藏统计。Mac 系统音频默认 48 kHz，可关闭或切换到 96 kHz。两档均为 16 bit 双声道 PCM，每包 5 ms。Windows 默认跟随发送端。若未收到音频，可在 Windows「设备 → 系统音频」点击「允许接收音频」，按系统提示授权[本程序专用 UDP 47003 入站规则](docs/records/2026-12-18-audio-firewall.md)。Mac 需授予屏幕与系统音频录制权限。兼容性与计时口径见[变更记录](docs/records/2026-12-18-displaystream-audio.md)。

详细脚本参数与环境变量说明见 [tools/platform/README.md](tools/platform/README.md)。

```powershell
# 代码检查与单元测试
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace

# Windows 接收端构建与日常启动（默认自动协商 macOS 档位，按 F11 全屏）
cargo build --locked --release -p windows-present-probe
.\target\release\windows-present-probe.exe
```

```bash
# macOS 发送端构建、签名打包与日常启动（默认 4k144-12bpp，需先授予「屏幕录制」与「辅助功能」权限）
cargo build --locked --release -p macos-capture-probe
bash tools/platform/Bundle-CaptureProbe.sh release
open -n 'uuElite Capture Probe.app'
```

- 首次使用前需确认双端雷电网桥 MTU 为 `16000`（macOS 重启后若退回 1500，客户端会提示执行 `sudo ifconfig bridge0 mtu 16000`）。
- 日常使用会自动写入持久化 JSONL 会话日志（Windows：`%LOCALAPPDATA%\uuElite\logs\`；macOS：`~/Library/Logs/uuElite/`），可用 `python tools/platform/summarize_logs.py <日志目录>` 累计汇总。

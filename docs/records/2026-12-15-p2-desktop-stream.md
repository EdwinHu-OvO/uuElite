# P2 真实桌面直通链路实测

日期：2026-12-15。状态：**P2 退出标准通过，1080p BGRA 真实桌面直通可用；实测约 57.5 fps，尚未达到严格 60 fps，也未进入 P3。**

## 实现与环境

沿用 P1 的 M4 Mac16,12 / macOS 27.2.1、Windows 11 / Ryzen 9900X / RTX 4070 Ti SUPER、20 Gbps Thunderbolt 网桥。两端 Rust 1.100.0、GPUI 0.3.0、release 优化构建。Mac 工作目录和应用路径固定为 `/Users/edwinh/Projects/uuElite`；签名后的应用复用用户已有录屏授权。主显示器为现有 4608×2592 / 144 Hz 虚拟屏，ScreenCaptureKit 输出缩放至 1920×1080 BGRA，minimum interval 1/60，queueDepth=3。Windows 桌面 4K160，视频窗口独立 D3D12/DXGI，固定 1080p back buffer，窗口缩放采用 DXGI stretch，tearing 已支持。

- 新增 `crates/poc-session`，承载固定档位 Hello/Ack、250 ms 心跳、1 s 超时、latest-frame mailbox、三帧发送环与三帧接收重组。仍复用 P0 的分包、Pacer 和限时 NACK，不改线协议 v1。
- macOS `streaming.rs` 将真实 CVPixelBuffer 逐行复制为紧密 BGRA，通过安全 Rust 核心发送；Windows `streaming.rs` 配置高优收包线程和 64 MiB socket buffer，由原生呈现线程上传、等 fence、Present。
- GPUI 控制面接入真实 Start/Stop/Reconnect、帧率、码率、NACK 与分段延迟。共享 crate 不引入平台 SDK，输入注入、文件、音频、编解码和虚拟显示创建均未扩展。
- 复现脚本、变量与计量口径见 [tools/platform/README](../../tools/platform/README.md)，会话与 FFI 边界见 [P2 边界记录](2026-12-15-p2-session-boundaries.md)。

## 真实测试中发现并修复的问题

1. Windows 以 `Start-Process -WindowStyle Hidden` 启动时，原生窗口继承隐藏状态；显式 `ShowWindow` 后已目视确认 Mac 桌面、窗口 resize 和动画正常。
2. GPUI macOS 未启用字体后端，布局/色块存在但文字不绘制。按 [GPUI 官方排障说明](https://gpui.rs/docs/troubleshooting/)启用 `gpui_platform/font-kit`，新版实际画面已显示状态、按钮和统计文字。P1 的“窗口成功启动”不等于文字绘制已通过；本次补齐这一检查。
3. 停止期间不收 socket 会积累旧 Hello，恢复时发生多次旧会话切换；改为停止时持续排空控制/视频包，恢复时只采纳当前握手。
4. 新版 receiver 把上传后回收的 Vec 交回核心组装器复用；采集、重组、上传都保持有界。关闭任一 Windows 窗口会取消工作线程，统计线程写最终样本后 GPUI 再退出。
5. 两轮真实拔插分别发现 Mac `ENOBUFS (55)` 与 Windows `WSAEINVAL (10022)`。平台层现在针对临时网络错误清会话、销毁失效 socket，并每 200 ms 重试重建。第三轮真实拔插已在同一进程内自动恢复；不是重启进程伪装重连。
6. PowerShell 空环境变量仍可被 Rust `var_os().is_some()` 读到；故障/resize 开关改为明确比较 `"1"`。早期正常链路测试前 29 秒实际执行过故障序列，原始日志保留，不将该段计为连续长稳。
7. 首轮恢复后 601 s 长稳虽然零新增超时，但 Windows 私有内存从 166.4 分两次增至 182.7 MiB，暴露了罕见重叠帧下的惰性分配。最终改为会话初始化时预分配 3 个 staging 槽及 4 个输出缓冲，并增加 100 帧循环复用/重复预分配测试。旧轮数据不作为“内存无增长”的通过证据，使用新一轮完整长稳重新验收。

## 故障证据

- [首轮故障与 0.5% 丢包日志](../../results/20261215-152542-p2-windows/)：自动 stop/start/reconnect、25–29 秒双向断流模拟、强制 kill Mac 进程并重开、UI 手动 stop/start、两次窗口 resize。稳定丢包段 65.143–107.648 s，共请求缺包 6580，确认恢复 6545（99.468%），35 帧超时，完成/呈现均 2410 帧，56.70 fps，无 mailbox 替换。注入包含重传包，因此单次 NACK 无法恢复再次被丢弃的补包；过期帧丢弃，不积压。
- [首轮真实拔插接收日志](../../results/20261215-152858-p2-windows/)与 [Mac 日志](../../results/20261215-152859-p2-mac/)：Mac ENOBUFS 致命退出，Windows 超时清屏；保留为失败证据。
- [第二轮真实拔插接收日志](../../results/20261215-153555-p2-windows/)：Mac 已能等待地址恢复，Windows 旧 socket 返回 10022，随后补齐重建处理。
- 第三轮同进程恢复与后续长稳：[Windows](../../results/20261215-153817-p2-windows/)、[Mac](../../results/20261215-153603-p2-mac/)。Mac PID 69991、Windows PID 62408 在拔插前后保持不变；Windows 153.133 s / Mac 288.030 s 起新 session `2674270705` 持续恢复。两端 MTU 均仍为 16000；macOS 链路本地地址重新出现需要等待，不能把 1 s 会话超时当作物理链路恢复时间保证。
- 最终预分配版本再测 0.5% 随机丢包：[Windows 摘要](../../results/20261215-160600-p2-windows/summary-loss.json)、[Mac 原始日志](../../results/20261215-160601-p2-mac/)。稳定窗口 5.004–74.103 s，2,157,079 包，NACK 请求 10,579 个缺口，确认恢复 10,519（**99.433%**）；59 帧超时，3,916 帧完成且全部呈现（56.67 fps），无 mailbox 替换、无 fatal error、无会话重建。整轮两端正常退出，Windows 两次 resize 完成。与首轮相同，注入也作用于补包；未恢复帧到期丢弃，后续帧不受阻塞。

## 长稳与性能

软件时钟只在单机内相减；各分位数是最近 4096 样本，不能相加称为端到端光子延迟。所有试验均使用 release，目标 60 fps 与实测约 57–58 fps 必须区分。

预分配前的恢复后测试连续 **601.33 s**，34,628 帧完成、34,627 帧呈现，57.585 fps / 3.829 Gbps，新增超时 0、会话重建 0、fatal error 0、mailbox 替换 1。Windows 内存 166.37–182.75 MiB，Mac RSS 122.45–155.52 MiB，旧轮摘要：[Windows](../../results/20261215-153817-p2-windows/summary-stable.json)、[Mac](../../results/20261215-153603-p2-mac/summary-stable.json)。这是画面/恢复通过、内存未按严格退出标准通过的一轮。

最终预分配版本：[Windows](../../results/20261215-155353-p2-windows/summary-stable.json)、[Mac](../../results/20261215-155354-p2-mac/summary-stable.json)。先执行两端 stop/start/reconnect、接收端 4 s 双向断流模拟及两次 resize，取 50–680 s 稳定窗口，覆盖 **629.61 s（10 分 29 秒）**：

| 项目 | 最终实测 |
|---|---:|
| 接收完成帧 / 呈现帧 | 36,217 / 36,130 |
| 接收 / 呈现平均 fps | 57.523 / 57.385 |
| UDP 应用数据报平均码率（含协议头） | 3.825 Gbps |
| 新增重组超时 / fatal error / 会话重建 | 0 / 0 / 0 |
| 接收 latest mailbox 替换 | 87（0.240%，保留最新帧，不形成队列） |
| 发送端 mailbox 替换 | 3 |
| NACK / 请求缺口 / 重传确认恢复 | 7 / 37 / 15 |
| Windows private bytes | 207.51–208.05 MiB；首尾 207.63→207.90 MiB；线性趋势 +0.0034 MiB/min |
| Mac RSS | 153.05–161.03 MiB；首尾 157.56→156.66 MiB；趋势 −0.219 MiB/min |

这次没有出现旧轮的 8 MiB 级阶梯增长，内存只有小幅波动，无持续增长趋势。87 次待呈现帧替换大部分集中在一次呈现停顿期间，未定位该停顿的 OS/UI 原因；不将其写成零丢帧。NACK 是缺口检测，原包迟到可先于补包完成重组，因此不能用正常无注入段的 15/37 作为物理丢包恢复成功率；该段所有重组帧均未超时。

软件延迟（最终窗口最近 4096 个样本，单位 ms）：

| 分段 | P50 | P95 | P99 | Max |
|---|---:|---:|---:|---:|
| Mac 回调→拷贝完成（含 pixel lock） | 3.432 | 6.589 | 7.362 | 8.436 |
| Mac 回调→整帧发包完成 | 14.294 | 17.399 | 18.195 | 19.425 |
| Windows 重组完成→上传/fence 完成 | 2.536 | 6.170 | 9.088 | 15.177 |
| Windows Present 调用返回 | 0.161 | 0.247 | 0.296 | 0.404 |

两端统计区间由各自主机单调时钟独立选取，不能用两端窗口内的帧计数之差推导网络丢帧数。整轮启动与故障边界不计入以上稳定段。Max 仅为表中滚动窗口内最大值，原始每秒日志保留了更早的延迟峰值。

## 构建与检查

Windows 与 Mac 的 `cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、release build 均通过。核心三 crate 共 **17 项单元测试**。保存 [Windows workspace 测试输出与源文件/二进制校验值](../../results/20261215-155533-p2-validation/)。原始测试目录只新增，不覆盖旧材料。

## 限制

- P2 为 CPU 拷贝原始 BGRA 的纵向切片，尚未使用 IOSurface→Metal 编码零拷贝，也未实现 P3 12 bpp / P4 4K144。
- 当前仅接纳固定 MTU 16000/1080p60 profile。小 MTU/变更 IP 需要用户显式重配；禁止分片并对非临时 socket 错误显式报错，没有宣称 MTU 自动降档已实现。
- NACK requested/received 是缺口诊断估计，包含迟到、注入和真实丢包，不能直接写成精确原始链路丢包率。发端补包次数和接收确认恢复次数单独计量。
- 此次是现有显示器和实际桌面内容下的 release 实测，不是 debug/release 同场景 A/B，不能只凭构建模式解释全部性能差距。

## Phase 结论

P2 已打通真实采集→UDP/NACK→重组→原生 DXGI 呈现，完成 10 分 29 秒长稳、真实拔插自动恢复、强制结束对端、窗口缩放、启停与受控丢包验证，退出标准通过。当前能力是 1080p BGRA 约 57.5 fps；严格 60 fps、零呈现替换、GPU 编解码与 4K144 均不在已达成结论内。按本轮范围停止于 P2，尚未开始 P3。

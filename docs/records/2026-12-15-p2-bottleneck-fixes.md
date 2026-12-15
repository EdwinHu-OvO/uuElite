# P2 热路径瓶颈与呈现停顿修复记录

日期：2026-12-15。范围：针对 P2 首轮实测暴露的锁竞争、忙等/定时轮询延迟、单槽同步 GPU fence、Win32 模态消息阻塞及 UI 动画高频快照问题进行重构，不改动线协议 v1，不提前引入 P3 编解码或 P4 4K144。

## 修复项

1. **消除收包热路径 `Mutex` 优先级反转与重复解码**（`crates/stream-core/src/lib.rs`、`crates/poc-session/src/lib.rs`）：
   - 将高频单调计数（`frames`、`bytes`、`packets`、`nacks`、`requested`、`recovered`、`retransmitted`、`expired`、`injected`、`sessions`、`errors`）改为 `AtomicU64`，高优收包线程每包零互斥锁；
   - `Runtime::snapshot()` 仅持锁拷贝延迟环切片，释放锁后再排序与序列化 JSON；
   - `stream_core::Receiver` 新增 `on_packet(PacketRef, Instant)`，`poc-session` 收包仅解码一次并复用单次 `Instant::now()`；
   - 控制包/Hello/NACK 改为栈上固定数组编码，消除控制路径堆分配。
2. **消除 GPUI 144 Hz 动画触发的高频快照抖动**（`crates/poc-control/src/lib.rs`）：
   - `Control::render()` 缓存 `Runtime::snapshot()`，按 200 ms（5 Hz）或按钮操作刷新，不再在 `UUELITE_ANIMATE=1` 时随 144 Hz 动画每帧拷贝排序 4096 样本。
3. **邮箱 `Condvar` 唤醒与发送端 pacing 优化**（`crates/poc-session/src/lib.rs`、`platform/macos/src/streaming.rs`、`tools/platform/Run-MacStream.sh`）：
   - `Runtime` 增加 `Condvar`（`take_wait` / `wait_wakeup` / `request_quit` / `set_enabled`），替代两端 `sleep(100µs)` 轮询；
   - 发端默认包内 pacing 从 `800 MB/s`（6.4 Gbps）提升至 `1400 MB/s`（11.2 Gbps，仍低于 P0 实测的 14.76–17.7 Gbps 零丢包上限），NACK 补发同样经过 `Pacer` 平滑发送；
   - 发端切包完成后立即归还原始 BGRA 缓冲至采集池，不再等到整帧发完才回收；行 stride 紧密时走单次连续 `copy_from_slice`。
4. **Windows Win32 消息循环与 2 槽异步 D3D12 呈现解耦**（`platform/windows/src/present.rs`、`platform/windows/src/streaming.rs`）：
   - 独立 Win32 消息线程（`GetMessageW` + `WM_TIMER` 测试缩放）与 `THREAD_PRIORITY_ABOVE_NORMAL` D3D12 呈现线程分离；关闭窗口时 `WM_CLOSE` 先通知退出，待呈现线程 `wait_idle()` 并释放 `IDXGISwapChain3` 后再投递 `WM_APP_DESTROY` 销毁 `HWND`，避免 `WM_ENTERSIZEMOVE` 模态拖拽/缩放冻结呈现；
   - 改为 2 槽轮转（双 `ID3D12CommandAllocator` + 双预映射 `Upload` 缓冲 + 每槽 `fence_value`），复用槽前仅等待槽 `N-2` 的 fence，去掉每帧 `Present` 前的同步 CPU `gpu.wait()`；1920×1080 BGRA 行宽 `7680 B` 恰好 256 字节对齐，走单次连续写入。

> 口径说明：Windows `receive_to_upload_ms` 现度量“重组完成 → 2 槽异步上传拷贝并调用 `ExecuteCommandLists` 返回”（前序同槽 GPU fence 在复用前已确认完成，退出时 `wait_idle()`），不再包含每帧阻塞 CPU 等待当前帧 GPU fence 的时间；该数值仍为单机软件分段耗时，不是屏幕光子延迟。

## 实测对比（双机直连 release，MTU 16000，1080p60 BGRA）

设备与网络环境与 [P2 桌面直通报告](2026-12-15-p2-desktop-stream.md) 一致（M4 Mac16,12 → Ryzen 9900X + RTX 4070 Ti SUPER，Thunderbolt `bridge0 mtu 16000`）。

| 指标 | 修复前（629 s 稳态，800 MB/s） | 修复后干净 60 s（1400 MB/s + 2×resize） | 修复后 80 s 故障 + 0.5% 丢包 + 2×resize |
|---|---:|---:|---:|
| 原始结果目录 | `155353-win` / `155354-mac` | [202732-win](../../results/20261215-202732-p2-windows/) / [202744-mac](../../results/20261215-202744-p2-mac/) | [202941-win](../../results/20261215-202941-p2-windows/) / [202953-mac](../../results/20261215-202953-p2-mac/) |
| Windows `receive_to_upload_ms` P50 / P95 / P99 / Max | 2.536 / 6.170 / 9.088 / 15.177（全窗 41.126） | **0.402 / 0.510 / 0.571 / 0.814** | **0.397 / 0.475 / 0.528 / 2.751** |
| Windows `present_call_ms` P50 / P99 | 0.161 / 0.296 | **0.114 / 0.261** | **0.118 / 0.230** |
| Mac `callback_to_send_ms` P50 / P99 | 14.294 / 18.195 | **11.426 / 18.844**（净发包段 10.86 → 6.40 ms） | **11.480 / 19.061** |
| Mac CPU 占用（单核均值） | 68.8% | **44.0%** | — |
| Windows CPU 占用（单核均值） | 19.2% | **16.2%** | — |
| 接收端 mailbox 替换 / 错误 / 超时 | 87 / 0 / 0 | **0 / 0 / 0**（含 2×resize） | **0 / 0** / 40（0.5% 注入双丢） |
| 0.5% 注入 NACK 恢复率 | 99.433%（`160600`） | 0 丢包（`nacks=0`） | **99.184%**（5,347 / 5,391，发端 100% 命中补发） |
| 内存稳态 | Win 207.6→207.9 / Mac 157.6→156.7 MiB | Win 225.9→226.4 / Mac 151.6→149.2 MiB | Win 228.4→228.2 / Mac 152.0→152.3 MiB |

注：Windows 私有内存基线增加约 18 MiB 来自预映射的双槽上传缓冲与双命令分配器，全程有界持平；干净 60 s 首轮中 `reporter` 标准输出在 `t=2..33 s` 出现一次约 31 s 的文件写停顿（期间接收与呈现线程保持 57.6 fps 零替换零丢包），随后 80 s 故障轮全程逐秒输出 82 行无停顿。

## 构建验证与残留边界

- Windows 与 macOS 两端 `cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets -- -D warnings`、`cargo test --locked --workspace`（19/19：`stream-core` 10、`stream-protocol` 4、`poc-session` 5）与 release 构建全通过；Windows P1 `windows-present-probe 3` 回归验证通过（143.47 fps、`resize_count=2`、`tearing_supported=true`）。
- 未在本轮修改的 P2 结构性边界（留待 P3/P4 架构替换）：
  - 144 Hz 主屏在 `1/60` 最小帧间隔下的 vsync 量化（`144 / 2.5 = 57.6 fps`）；
  - macOS `CVPixelBuffer::lock(READ_ONLY)` GPU→CPU 表面同步耗时（约 3.4–5.0 ms P50），将在 P3 切换 `CVMetalTextureCache` + Metal Compute 12 bpp 编码后彻底移除。

# Windows 接收客户端

客户端界面使用 Rust + GPUI；此目录承载 Mac → Windows 接收路径的平台集成。职责规划如下：

- 集成 Winsock 网络接口和接收缓冲区，RIO 作为后续候选优化；
- 使用 D3D12 / HLSL 解码并通过 DXGI 呈现视频；GPUI 窗口渲染与高刷新率视频路径分层；
- 在视频窗通过 Win32 消息采集键鼠事件，经 TCP 47002 回传 macOS；
- 优先使用 Rust bindings 集成 Windows API，必要时再增加最小 C++ shim。

已实现 P1 独立 Win32 / D3D12 / DXGI 探针：CPU 移动色块、上传堆、GPU fence、144 Hz 提交节奏、tearing 查询/同步回退和 resize/关闭生命周期。入口见 [平台工具](../../tools/platform/README.md)。

GPUI 控制窗口位于 `crates/poc-control`，与原生 DXGI 窗口分离。GPUI / gpui_platform 精确锁定 0.3.0。双击 `windows-present-probe.exe`，在「设备」点「开始接收」。握手成功后创建视频窗并开启[键鼠回传](../../docs/protocol/interaction.md)。断开连接时销毁视频窗，关闭视频窗会停止接收，控制面仍可用。独立 WASAPI 线程接收 UDP 47003 上的[系统音频](../../docs/protocol/audio-v1.md)，默认跟随发送端。

连接后在「设置 → 视频」选择 Mac 提供的分辨率和目标帧率，点「应用」后经 UDP 47001 发送请求。新会话握手完成后重建视频窗口。详见[动态换档](../../docs/records/2026-12-18-stream-resolution.md)。

调整窗口大小或按 F11 全屏时，画面按本次握手的宽高比居中缩放，空白区域填黑。鼠标按实际画面区域映射，拖出画面仍能释放。视频窗获焦后用 Raw Input 接收键盘扫描码，失焦后注销。视频线程单独禁用本地输入法，控制面可继续输入中文。Alt+F4 在本地关闭视频窗。Windows 仍可响应系统快捷键。详见[等比呈现和前台键盘](../../docs/records/2026-12-18-video-viewport-raw-keyboard.md)。

音频启用但尚未收到有效包时，在「设备 → 系统音频」点击「允许接收音频」。通过系统 UAC 授权后，程序为当前可执行文件和网桥地址对添加[独立入站规则](../../docs/records/2026-12-18-audio-firewall.md)，限本地与远端 UDP 47003。已有匹配规则时重复检查不会再申请提权。

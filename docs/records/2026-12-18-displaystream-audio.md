# 双击启动、CGDisplayStream 和独立音频

2026-12-18。实时发送改用 CGDisplayStream，保留 ScreenCaptureKit 独立探针和 --codec-live 用于对照。双击进入控制面，视频握手后才创建 Windows 呈现窗。视频窗标题和控制面底栏从低频快照读取遥测，延迟只代表本机分段。音频按[音频协议 v1](../protocol/audio-v1.md)使用 UDP 47003，独立于视频、会话与键鼠路径。

## 视频边界

- Apple SDK 将 CGDisplayStream 标为 macOS 14 弃用、15 起淘汰。目标 Mac 的 CoreGraphics 运行库仍能解析相关符号。按名称动态加载，缺符号、创建返回空指针、Start 返回非零或首帧超时均明确报告，不把可解析当作采集可用。屏幕录制授权仍由系统控制。CGDisplayStream 无法像旧实时路径一样排除本机控制窗，测量空闲功耗时应最小化该窗口。
- 本机 C ABI 使用原生字节序。显示 ID 为 u32，宽高为 size_t，像素类型为 i32 FourCC 数值 l10r 或 BGRA，CGError 和帧状态为 i32，显示时间为 u64。属性字典中的最小帧间隔为 f64 秒。串行 dispatch 队列的 block 回调只处理完整帧。脏区指针和数量只在该次回调有效，CGRect 为 4 个 f64，缺失或无效时刷新全帧。
- 回调借用 IOSurface，跨回调使用前必须 CFRetain 和 IOSurfaceIncrementUseCount，Metal 完成后成对递减并释放。CVPixelBufferCreateWithIOSurface 只包装当前表面，CVReturn 为 i32，非零或空结果不能进入编码。即使丢弃已提交任务也等待 GPU 安全归还。停止后等 Stopped 状态再释放流。保留独立的 Metal 编码和 D3D12 呈现。
- 系统接口参考 [Apple CGDisplayStream](https://developer.apple.com/documentation/coregraphics/cgdisplaystreamcreatewithdispatchqueue?language=objc)、[Core Audio taps](https://developer.apple.com/documentation/coreaudio/capturing-system-audio-with-core-audio-taps) 和 [WASAPI 流标志](https://learn.microsoft.com/en-us/windows/win32/coreaudio/audclnt-streamflags-xxx-constants)。

## 启动、遥测与独立音频

双击两端的应用即进入 GPUI 设备页。保留 `--stream` 别名、数值参数探针和显式编解码诊断入口。Windows 收到有效 Hello 并分配会话后再创建原生窗口。旧窗口退出时不会取走下一会话的首帧。关闭视频窗停止接收，关闭控制面则退出应用。

每秒按实际时间差计算发送或呈现帧率与视频吞吐。P99 统计使用最近最多 4096 个本机样本，Mac 记录采集回调至发送及 GPU 编码，Windows 记录完整帧接收到上传及 GPU 解码。NACK 与过期为累计值。两端控制面底栏、Windows 视频窗标题栏及全屏悬浮栏读取这些快照，不在视频纹理上绘制。

双端音频工作线程独立运行。Mac 默认 48 kHz，可选 96 kHz 或关闭，Windows 默认跟随或可单独关闭播放。音频复用会话 ID，关闭 Windows 播放不会通知 Mac 停发。每包 5 ms，播放端初始缓冲 3 包，最多 12 包。音频未引入跨机时钟同步，设备重启、长时漂移及音画偏差仍需验证。采样率、统计开关均只在本次运行有效。

## 检查记录

Windows x64 和 macOS 27.2.1 arm64 使用 Rust 1.100.0，分别通过工作区格式检查、全目标 Clippy（拒绝警告）、40 项单元测试和本机 Release 构建。测试覆盖音频线格式、不同输入采样率的分包、乱序补静音、序号回绕、重连首帧和遥测计算。Windows PE 子系统检查为 GUI。Mac 仅核对本机 SDK、运行库导出及构建产物。

没有启动 GUI、录制屏幕或声音、发送实际键鼠或进行跨机性能测量。旧版 ScreenCaptureKit 的 P4 验收数字不能用于本次采集路径，也不能据此判断提速幅度。

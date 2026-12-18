# Windows 音频端口授权

2026-12-18。在同一个活动会话中，Mac JSONL 的音频发送计数增加至 79,558，Windows 的有效音频包计数仍为 0。Windows 已在网桥地址绑定 UDP 47003，入站默认阻止，现有 uuElite 专用入站规则只覆盖 UDP 47000、47001。绑定成功不能证明防火墙允许入站。

## 系统接口与范围

- Windows 通过 [ShellExecuteExW 的 runas 动词](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow)请求 UAC 授权。只运行当前程序的专用防火墙入口，不提升 GPUI、视频、键鼠或音频工作线程的权限。两项参数均为经过验证的 IPv4 单播地址，无任意命令、应用路径、端口或协议参数。用户取消和系统拒绝均保留原有权限。
- 使用 [INetFwRule](https://learn.microsoft.com/en-us/windows/win32/api/netfw/nn-netfw-inetfwrule) 和 [INetFwRules::Add](https://learn.microsoft.com/en-us/windows/win32/api/netfw/nf-netfw-inetfwrules-add) 写入独立入站规则。仅允许当前可执行文件、网桥本机和对端 IP、两端 UDP 47003、公用与专用网络。名称按地址对区分。重复操作先核对已有规则，遇到同名冲突、禁用或读取失败不覆盖。写入后再次核对。不会修改已有视频规则、显式阻止规则和系统全局策略。
- 采用 Rust Windows 绑定，本机字节序。Shell 结构大小、标志、等待结果和进程退出码为 u32，句柄为指针宽度。路径和参数是调用期间有效的 NUL 结尾 UTF-16。COM 字符串为 BSTR，协议和配置文件掩码为 i32，布尔值为 VARIANT_BOOL，HRESULT 为 i32。授权助手退出码 0 表示规则校验通过，非零返回错误。GUI 在独立线程等待，完成后关闭进程句柄，释放 COM 对象并平衡初始化。
- 不改变[音频线协议](../protocol/audio-v1.md)。Windows 等待首包时提示检查发送端和入站权限，实际收到本会话的有效音频包后才显示采样率。规则存在与音频已播放分开判断。

## 恢复收包后的观察

授权后同一视频会话中的 Windows 音频计数从 0 开始增加，播放端初始化为 48 kHz。随后 Mac 发送端日志在部分区间出现每秒约 90 包及大量丢弃。Mac 的丢弃计数包含采集队列满和 UDP 发送失败，不能直接解释为网络丢包。原发送线程同时受 HAL 回调和逐包睡眠两个节奏约束。改为按采样帧数每满 5 ms 直接发送，避免定时器迟醒导致队列堆积，保留有界队列及非阻塞 socket。

Mac 使用 libc 绑定对当前音频发送线程调用 pthread_set_qos_class_self_np，请求 USER_INITIATED。QoS 枚举为本机 u32，优先级偏移为 i32 的 0，返回 i32 错误号，非零时保留原调度并继续发送。不更改 HAL 回调线程或视频线程的优先级。

## 验证范围

在 Windows x64 上通过系统授权入口添加专用规则，读取 ActiveStore 确认规则已启用，重复检查返回成功且没有新增重复项。原视频规则仍为 47000 和 47001。用户已开启的 Windows 会话在同一会话 ID 下从 0 包增加到 7,833 包时，WASAPI 已按 48 kHz 初始化，视频呈现计数也持续增长。观察来自两端 JSONL，未录制或监听用户音频。

Windows x64 和 macOS 27.2.1 arm64 分别通过工作区 42 项和 41 项单元测试、Clippy、格式检查与 Release 构建。Mac 应用签名及 plist 检查通过。合成数据测试验证 48/96 kHz 下按 HAL 回调大小输入一秒样本时各产生 200 包，可连续供给 10 ms 播放读取。此处未重启用户进程，新发送节奏的实际包率、音质、96 kHz 设备兼容性和 GUI 点击流程尚待实机验证。

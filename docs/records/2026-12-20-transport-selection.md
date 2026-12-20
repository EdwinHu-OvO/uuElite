# 客户端选择网桥或 USB NCM

两个客户端默认走 Thunderbolt / USB4 网桥。仅在停止且传输资源已释放后允许切换。每次开始时固定传输方式，停止、打开失败或退出时清空会话并释放句柄。重新连接只重建当前链路的会话。USB 仅传输视频和会话控制，UDP 音频、TCP 输入和防火墙授权保留在网桥模式。两端均须选择同一方式，不会自动切换到局域网。

沿用 [UNM1](2026-12-19-usb-ncm-stream.md) 和 [巨帧模式](2026-12-20-usb-ncm-jumbo.md)。Windows 控制接口 0 在数据接口 alt 0 时请求 CDC GET/SET_MAX_DATAGRAM_SIZE，方向和请求号为 0xa1/0x87、0x21/0x88，值、索引为 0，正文为小端 u16，含以太网头共 16014 B。短读、设置失败或回读不一致时报告错误。Mac 读取系统 NCM 接口和实际 MTU，原 1500 分片仍可用。

Windows 仅在用户通过界面明确启动 USB 接收且没有可用 WinUSB 绑定时申请 UAC。授权子进程仅匹配唯一的 Apple 05AC:1905 复合父设备，使用 Windows SDK 原生 SetupAPI 结构、UTF-16 设备 ID 和 DWORD 字节长度。只允许在 usbccgp 且不存在既有 DeviceInterfaceGUIDs 时临时使用系统 winusb.inf，写入固定 REG_MULTI_SZ 接口 GUID。父进程与子进程用 Win32 事件和进程句柄同步，命令行只传十进制 u32 进程号。停止或父进程退出后清理本次 GUID 并尝试还原 usb.inf。已有的外部绑定不归客户端管理。取消、错误和恢复失败均须让用户可见。

手动启动 USB 时，Windows 默认协商 MTU 16000，Mac 选择活动的 AppleUSBDeviceNCM11Data 接口。保留 `UUELITE_NCM` 启动方式，Mac 端可指定接口名，Windows 可设为 `1`。无人值守启动不申请 UAC，需预先绑定。两端可指定 `UUELITE_NCM_MTU=1500` 复测原分片路径。每种传输方式单独保留本次运行的档位。

实机验收应覆盖选择 USB、取消和接受授权、4K60 出图、停止并恢复原驱动、切回网桥重新连接。前述短测使用实验分支的外部绑定工具，尚未验证新版 GUI 的完整授权和恢复流程。

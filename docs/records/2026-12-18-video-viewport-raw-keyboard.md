# Windows 视频等比呈现和前台键盘

2026-12-18。仅修改 Windows 串流视频窗，保持原生 D3D12 路径和 TCP 47002 [输入协议 v2](../protocol/interaction.md)。Mac 无需改变键位映射。

## 呈现与坐标

传统 HWND 交换链上的 [DXGI_SCALING_ASPECT_RATIO_STRETCH](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_2/ne-dxgi1_2-dxgi_scaling) 按拉伸处理。改用黑底父窗口和只承载 DXGI 的无边框 Win32 子窗口。父窗口裁掉子窗口区域，子窗口不接收输入。交换链尺寸仍取当前握手的像素宽高。每次客户区大小变化时以 i64 交叉相乘，最大化内接矩形，居中并取最近整数像素。最小化或零尺寸暂停呈现，恢复时重新计算。缩放和全屏不改变编码尺寸或会话。

Win32 坐标使用本机 i32，消息中鼠标坐标按两个有符号 i16 解出。接收滚轮前转换为客户区坐标。指针以视频矩形而非整个客户区归一化至 u16，首末像素分别对应 0 和 65535。黑边不转发移动、按下和滚轮。已开始的拖拽越界时钳制到画面边缘，保留抬起和失焦释放。黑边保留本地指针。

## 键盘边界

- 视频消息线程在首个顶层窗口创建前调用 [ImmDisableIME](https://learn.microsoft.com/en-us/windows/win32/api/imm/nf-imm-immdisableime)，线程 ID 为 u32，返回 BOOL。仅此线程禁用本地输入法，失败不修改全局设置。
- 本机测试中线程调用成功后，新窗口仍可获取默认输入上下文。创建视频窗后、显示前用 [ImmAssociateContextEx](https://learn.microsoft.com/en-us/windows/win32/api/imm/nf-imm-immassociatecontextex) 单独解除该窗口的关联。传入本机指针宽度 HWND、空 HIMC 和 u32 标志 0，返回 BOOL。失败时提示用户。只有父窗口接收键盘，不销毁线程共享的上下文。
- 仅在视频窗有键盘焦点期间注册 [RAWINPUTDEVICE](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-rawinputdevice)，通用桌面页 1、键盘用途 6 均为 u16。u32 标志为 NOLEGACY 和 NOHOTKEYS，不注册后台接收。进程中同类设备只能注册一个目标，存在其他键盘注册或注册失败时保留普通键消息。失焦和销毁时移除自身的注册并清空按键状态。仅处理当前前台窗口的键盘输入，不安装全局钩子。
- Windows ABI 采用本机字节序和 SDK 绑定。消息参数和句柄为指针宽度，[GetRawInputData](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getrawinputdata) 缓冲区大小、头长度与返回字节数为 u32。仅在读取成功、长度匹配且类型为键盘时访问联合体，借用句柄不跨消息保存，最后交给 DefWindowProcW 清理。MakeCode、Flags 和 VKey 为 u16。RI_KEY_BREAK 决定释放，E0/E1 表示扩展扫描码，重复按下按物理键状态判定。无效键、溢出和不支持的扩展码不进入协议。
- F11 和 Alt+F4 保留在本地。Windows 仍可能优先处理系统快捷键，例如 Alt+Tab 和 Ctrl+Alt+Del。应用没有接管安全桌面或关闭系统级快捷键。

## 验证范围

输入法检查在独立测试线程上禁用 IME，随后创建不可见的顶层窗口并解除关联。用 [ImmGetContext](https://learn.microsoft.com/en-us/windows/win32/api/imm/nf-imm-immgetcontext) 读取该窗口关联的本机指针宽度 `HIMC`，预期为空。若返回有效句柄，测试先调用 `ImmReleaseContext` 释放引用，再报告失败。测试不切换系统输入法。

Windows 10.0.26300 本机运行 `cargo test --locked --workspace -- --include-ignored`，56 项通过。隐藏窗口验证了解除关联后输入法上下文为空，消息窗口验证了键盘注册冲突和注销。使用 1920×1080 合成帧分别测试 BGRA 和 12 bpp 解码，在 1280×720、1840×640 和 621×940 客户区提交 DXGI 呈现，交换链保持 1920×1080。另有单元测试覆盖竖屏、超宽窗口、黑边、越界拖拽和按键状态。没有实际跨机操作、真实键盘输入、可见画面或帧率测量。

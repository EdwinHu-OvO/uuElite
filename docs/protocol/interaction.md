# 交互控制协议 v2（Windows → macOS）

自 2026-12-18 起，键盘和鼠标共用一条有序 TCP 连接。旧版 UDP 47002 不兼容，无回退。视频和会话控制仍按 [视频传输协议 v1](video-transport-v1.md) 使用 UDP 47000 / 47001，两端需同时更新才能回传输入。

## 传输边界与端口

- Windows 在视频握手后从 `UUELITE_BIND` 的临时端口主动连接 Mac 的 TCP 47002。两端设 `TCP_NODELAY`。Mac 只接受配置的对端 IP 和当前已启用、已连接、非零的视频会话。IP 和会话 ID 不提供身份认证或加密，仅限可信的直连网桥。
- 每帧固定 48 B，所有多字节整数大端。复用 32 B 公共头，`magic=UUE1`、头版本 1、`config_epoch=1`、`payload_len=16`、`slice_pkt_count=1`，填入消息类型和当前 `session_id:u32`，其余字段为零。拆包累积到整帧，粘包按帧处理，不按外部长度分配。错误类型、字段、会话或截断导致断开，不尝试字节流重同步。
- `11 InputHeartbeat` 和 `12 ReleaseAll` 的 16 B 载荷全零。首帧必须是心跳，Mac 在辅助功能授权和会话校验通过后原样应答一次。之后只有 Windows 发帧，空闲时周期发送心跳。超过 1.5 秒未收到完整帧则清理连接。输入断开独立重试，不中断视频。
- Windows 视频窗失焦发送 `ReleaseAll`。鼠标捕获被打断时只补发鼠标抬起。发送队列有界，溢出时断开，旧连接积压的事件不转入新连接。Mac 在释放消息、断线、停止、换会话及退出时释放所有已按下的键和鼠标按钮。

## `MouseInputPayload`（`MessageType::MouseInput = 9`，固定 16 字节，大端序）

保留 v1 的鼠标载荷布局，以下偏移从载荷开始计。

| 偏移 | 长度 | 类型 | 字段 | 说明 |
|---|---:|---|---|---|
| 0 | 4 | `u32` BE | `seq` | 鼠标序号，允许回绕，顺序由 TCP 保证 |
| 4 | 1 | `u8` | `kind` | `1 = Move`（含拖拽）、`2 = ButtonDown`、`3 = ButtonUp`、`4 = Wheel` |
| 5 | 1 | `u8` | `button` | `0 = None`、`1 = Left`、`2 = Right`、`3 = Middle`、`4 = Back (X1)`、`5 = Forward (X2)` |
| 6 | 1 | `u8` | `buttons_mask` | 当前按住的按键位掩码（bit0=Left, bit1=Right, bit2=Middle, bit3=X1, bit4=X2），用于在拖拽期间保持状态同步 |
| 7 | 1 | `u8` | `reserved` | 必须为 `0`，非零按解码错误拒绝 |
| 8 | 2 | `u16` BE | `x_norm` | 画面内归一化 X 坐标 `0..=65535`，映射到 macOS 主显示逻辑区域 `[origin.x, origin.x + width)` |
| 10 | 2 | `u16` BE | `y_norm` | 画面内归一化 Y 坐标 `0..=65535`，映射到 macOS 主显示逻辑区域 `[origin.y, origin.y + height)` |
| 12 | 2 | `i16` BE | `wheel_x` | 水平滚动增量（Win32 `WHEEL_DELTA = 120` 刻度，正值向右） |
| 14 | 2 | `i16` BE | `wheel_y` | 垂直滚动增量（Win32 `WHEEL_DELTA = 120` 刻度，正值向上） |

## 坐标与手感策略

- Windows 以当前串流宽高比居中显示，按画面矩形换算 `u16` 绝对坐标。每轴首末像素映射到 0 和 65535，单像素轴映射到 0。黑边内的移动、按下和滚轮不回传。拖动出画面时坐标停在边缘，抬起仍发回 Mac。
- 拖拽支持：当 `buttons_mask` 包含 Left/Right/Middle/Other 时，macOS 自动发送对应的 `LeftMouseDragged` / `RightMouseDragged` / `OtherMouseDragged` 事件以完整兼容窗口拖动、框选与文本选择。

## 键盘载荷（`10 KeyboardInput`，16 B）

| 偏移 | 宽度 | 字段 | 规则 |
|---|---|---|---|
| 0 | 2 | `scan_code:u16` | PC Set 1 物理键码，普通键为 0x00xx，扩展键为 0xE0xx，低字节在 1..=127，Pause 使用 0xE11D |
| 2 | 1 | `action:u8` | 1 按下、2 抬起、3 自动重复 |
| 3 | 1 | `caps_lock:u8` | Windows 大写锁定状态，0 或 1，用于远端事件标志，不改系统锁定状态 |
| 4 | 12 | `reserved` | 全零 |

Windows 视频窗在前台且有焦点时使用 [Raw Input](../records/2026-12-18-video-viewport-raw-keyboard.md) 读取物理扫描码。视频线程请求禁用本地 IME，不做字符翻译。Raw Input 注册冲突或失败时退回普通键盘消息，两个路径不会重复发送。失焦时注销并发出 `ReleaseAll`。F11 本地切换全屏，Alt+F4 本地关闭，Windows 仍可处理系统组合键。

左、右修饰键分开处理，默认在 Windows 端互换 Ctrl 与 Win 的扫描码，对应 Mac 的 Command 与 Control，可在设置页关闭。Alt 对应 Option。按键位置由 Mac 当前键盘布局和输入法解释，不传字符或 IME 文本。格式有效但没有对应键的扫描码忽略，未按下的键不重复或抬起。

## macOS 系统边界

CoreGraphics C ABI 使用本机字节序。`CGEventCreateKeyboardEvent` 接收可空事件源指针、`CGKeyCode:u16` 和 `bool`，返回的事件指针为空时跳过。用 `CGEventSetFlags` 写入 `u64` 修饰位，左右同类修饰键取并集，鼠标和滚轮共用此状态。自动重复使用 `CGEventSetIntegerValueField`（字段 `u32`，值 `i64`）。事件经 `CGEventPost(kCGHIDEventTap)` 投递并用 `CFRelease` 释放。辅助功能权限缺失时拒绝键鼠连接，视频仍可运行。

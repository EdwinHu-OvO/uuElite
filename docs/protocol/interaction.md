# 交互控制协议 v1（Windows → macOS）

本协议定义 Windows 接收端向 macOS 发送端回传的实时键鼠交互消息，当前阶段先冻结 **鼠标控制（`MouseInput`）**。

## 传输边界与端口

- **方向**：单向 Windows（接收呈现端）→ macOS（采集控制端）。
- **传输**：独立 UDP 端口 `47002`（避免与 47000 视频流发包批次或 47001 控制轮询互相阻塞；macOS 侧独立阻塞 `recv` 线程零 CPU 空等、微秒级唤醒）。
- **安全与会话边界**：复用 [视频传输协议 v1](video-transport-v1.md) 的 32 字节公共 `PacketHeader`（`MAGIC = "UUE1"`、`VERSION = 1`、`config_epoch = 1`）；macOS 侧严格校验 `session_id == 当前活跃 session_id`，丢弃非当前会话或畸形报文。
- **权限边界**：macOS 通过 CoreGraphics `CGEventCreateMouseEvent` / `CGEventCreateScrollWheelEvent` + `CGEventPost(kCGHIDEventTap)` 注入事件，需要系统「辅助功能（Accessibility）」权限；未授权时仅提示警告，不影响视频串流。

## `MouseInputPayload`（`MessageType::MouseInput = 9`，固定 16 字节，大端序）

总 UDP 载荷长度 = 32 B 公共包头 + 16 B 载荷 = **48 字节**。

| 偏移 | 长度 | 类型 | 字段 | 说明 |
|---|---:|---|---|---|
| 0 | 4 | `u32` BE | `seq` | 单调递增序号（wrap-safe）；`Move` 事件乱序到达时丢弃旧序号，按键/滚轮事件始终生效 |
| 4 | 1 | `u8` | `kind` | `1 = Move`（含拖拽）、`2 = ButtonDown`、`3 = ButtonUp`、`4 = Wheel` |
| 5 | 1 | `u8` | `button` | `0 = None`、`1 = Left`、`2 = Right`、`3 = Middle`、`4 = Back (X1)`、`5 = Forward (X2)` |
| 6 | 1 | `u8` | `buttons_mask` | 当前按住的按键位掩码（bit0=Left, bit1=Right, bit2=Middle, bit3=X1, bit4=X2），用于在拖拽期间保持状态同步 |
| 7 | 1 | `u8` | `reserved` | 必须为 `0`，非零按解码错误拒绝 |
| 8 | 2 | `u16` BE | `x_norm` | 画面内归一化 X 坐标 `0..=65535`，映射到 macOS 主显示逻辑区域 `[origin.x, origin.x + width)` |
| 10 | 2 | `u16` BE | `y_norm` | 画面内归一化 Y 坐标 `0..=65535`，映射到 macOS 主显示逻辑区域 `[origin.y, origin.y + height)` |
| 12 | 2 | `i16` BE | `wheel_x` | 水平滚动增量（Win32 `WHEEL_DELTA = 120` 刻度，正值向右） |
| 14 | 2 | `i16` BE | `wheel_y` | 垂直滚动增量（Win32 `WHEEL_DELTA = 120` 刻度，正值向上） |

## 坐标与手感策略

- 使用归一化绝对坐标 `u16`（精度 1/65535 ≈ 0.058 px @ 4K），无论 Windows 窗口任意缩放或 macOS HiDPI 逻辑倍率如何变化，指针位置严格 1:1 对齐显示内容，无漂移。
- 拖拽支持：当 `buttons_mask` 包含 Left/Right/Middle/Other 时，macOS 自动发送对应的 `LeftMouseDragged` / `RightMouseDragged` / `OtherMouseDragged` 事件以完整兼容窗口拖动、框选与文本选择。
- 键盘事件留待下一增量扩展（复用 47002 端口与公共包头，新增 `MessageType`）。

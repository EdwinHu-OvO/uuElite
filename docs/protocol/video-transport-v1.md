# Video Transport Protocol v1

状态：P0 冻结草案（2026-12-14）

本协议用于 uuElite 的 Mac → Windows 视频数据和 Windows → Mac 控制/NACK 通道。所有整数均使用网络字节序（Big-Endian），所有计数和 ID 使用固定宽度。协议只承载消息语义；UDP 地址、端口和会话发现由外层配置提供。

## UDP 和数据报边界

- IPv4/UDP，发送端设置 `IP_DONTFRAG=1`。
- 默认 UDP 数据报上限为 15,972 字节，包含 32 字节公共包头和载荷。
- 允许协商降档到 8,972 或 1,472 字节；接收端必须拒绝超过已协商上限的数据报。
- `payload_len` 是载荷字节数，不包含公共包头。`32 + payload_len` 必须等于收到的数据报长度。
- `payload_len` 必须不超过 65,475（IPv4 UDP 数据报最大 65,507 字节，再扣除 32 字节公共头），实现默认还限制为当前会话的 `max_udp_payload - 32`。

## 公共包头（32 字节）

| 偏移 | 宽度 | 字段 | 规则 |
|---:|---:|---|---|
| 0 | 4 | `magic` | ASCII `UUE1` |
| 4 | 1 | `version` | 固定为 `1` |
| 5 | 1 | `msg_type` | 见消息类型表 |
| 6 | 2 | `flags` | bit 0 表示这是一次 NACK 补发；其余未知位保留并忽略 |
| 8 | 4 | `session_id` | 随机会话 ID；旧会话包丢弃 |
| 12 | 2 | `config_epoch` | 协商配置版本；较旧 epoch 的数据包丢弃 |
| 14 | 2 | `payload_len` | Big-Endian 载荷长度 |
| 16 | 4 | `frame_id` | 发送端单调递增帧 ID，按 32 位序列号比较 |
| 20 | 1 | `slice_id` | Slice 编号 |
| 21 | 1 | `pkt_idx` | Slice 内包编号，从 0 开始 |
| 22 | 1 | `slice_pkt_count` | Slice 总包数，范围 1..=64 |
| 23 | 1 | `reserved` | 必须为 0；非零包拒绝 |
| 24 | 8 | `tx_timestamp_us` | 发送端单调时钟微秒，回绕由实现处理 |

未知 `version`、未知 `msg_type`、错误 magic、保留字段非零、长度不一致、Slice 包数为 0 或大于 64 的数据报必须丢弃并计入解析错误。解析失败不能改变当前会话状态。

## 消息类型

控制通道扩展 `14 DisplayInfo` 与 `15 VideoRequest` 的字段、档位约束和兼容策略见[串流分辨率与动态换档](../records/2026-12-18-stream-resolution.md)。
`1 Hello`、`2 HelloAck`、`3 VideoData`、`4 VideoParity`、`5 Nack`、`6 Heartbeat`、`7 Goodbye`。`VideoParity` 的 XOR 语义保留在协议中，但 P0 默认关闭。

后续扩展中，`8 FrameMeta` 用于视频局部更新。类型 9–12 属于 [TCP 键鼠通道](interaction.md)，`13 AudioPcm` 属于[独立音频 UDP 端口](audio-v1.md)。视频接收器不处理这些键鼠或音频包。

`Hello` 和 `HelloAck` 使用相同的固定 22 字节载荷。载荷字段依次为：`protocol_version:u8`、`codec:u8`、`pixel_format:u8`、`flags:u8`、`width:u16`、`height:u16`、`fps_num:u16`、`fps_den:u16`、`slice_width:u16`、`slice_height:u16`、`max_udp_payload:u16`、`max_catchup_us:u16`、`reserved:u16`。所有整数均为 Big-Endian，`reserved` 必须为 0。

编码值：`codec=1 RawPassthrough`、`codec=2 Block12bppV1`；`pixel_format=1 BGRA8`、`pixel_format=2 ARGB2101010LEPacked`。载荷中的 `flags` 位 0 表示启用 NACK，位 1 表示启用 XOR parity。未知能力位被忽略，无法支持的必选能力由 `HelloAck` 拒绝。

`Nack` 使用 16 字节固定载荷：`frame_id:u32`、`slice_id:u8`、`slice_pkt_count:u8`、`reserved[2]`、`missing_mask:u64`。位图最低位对应 `pkt_idx=0`。只允许请求 `slice_pkt_count` 范围内的位；超出位必须拒绝。每个 Slice 在其截止时间前最多发送一次 NACK。

`Heartbeat` 和 `Goodbye` 当前载荷为空；将来扩展必须增加版本化载荷，不得改变现有字段含义。

## 兼容性与会话规则

接收端先校验公共头和会话 ID，再解析消息载荷。收到旧 `session_id`、旧 `config_epoch` 或截止时间已过的 Slice 时丢弃，不发送 NACK。新会话必须从 `Hello` 开始；`HelloAck` 之后双方使用协商出的 MTU、Slice 几何和 pacing 参数。未知 flags 位不改变已知语义，未知 payload 尾部不得被静默解释为已定义字段。

发送端最多保留最近 3 帧的完整压缩包槽。接收端最多保留 3 个在途帧槽。NACK 只用于在 Slice 截止时间前补发一次；无法及时补齐的 Slice 随帧淘汰，不能阻塞后续帧。

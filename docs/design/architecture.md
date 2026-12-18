# uuElite 架构设计

状态：初稿 v0.1。本文把用户提供的方案细化为可验证的模块边界；协议、编解码和性能门槛尚未冻结。

目标平台：macOS 发送、Windows 接收，通过 Thunderbolt / USB4 网桥直连。

## 1. 目标与边界

系统目标是在 Mac 上采集桌面画面，经低延迟视频通道送到 Windows 显示，并将 Windows 键鼠事件送回 Mac。设计目标档为 3840×2160、144 Hz、10-bit RGB 4:4:4，近无损质量；运行环境可能不支持该档位，因此会话必须协商可用分辨率、刷新率、颜色格式、编解码档位和链路预算。

当前范围包括显示采集、GPU 编码/解码、视频和系统音频传输、错误处理、呈现、反向输入控制和诊断。文件传输、跨互联网中继、多接收端和通用屏幕录制不在本版范围。

关键设计原则：

- Rust 共享后端承载协议语义、会话状态、包序列、切片重组、恢复策略和统计；GPU、显示、系统采集、输入注入和操作系统网络接口由原生端负责。
- 视频主路径是 Mac → Windows；反向通道承载控制、协商和必要的诊断反馈。
- 采用最新帧优先和有界缓冲。过期数据不能排队等待重传而阻塞新画面。
- 分阶段开放目标档位。未验证的 12 bpp 编码、9 KB IP MTU、零拷贝和延迟数字都属于假设，不是兼容性保证。

## 2. 部署与连接模型

每次会话由 Mac 作为发送端、Windows 作为接收端。两端绑定用户选择的 Thunderbolt / USB4 网络接口及其地址；接口选择和地址应可配置，不能写死为某一组 `169.254.x.x` 地址。初期可使用显式地址配置，自动发现不属于首个纵向切片的前置条件。

网络能力探测应分开记录：IP MTU、允许的 UDP 数据报大小、持续单向有效载荷、包率、丢包和突发丢包、时延分布，以及视频满载时的反向控制流表现。`IP MTU=9000` 是待测配置；需避免 IP 分片，并考虑 IPv4/IPv6、隧道头和网卡实际配置对 UDP 载荷上限的影响。

初始目标是同一台接收机、单一活动会话。控制输入默认关闭，用户明确配对并授权后才可注入。断线、权限撤销、显示器变化和 GPU 设备重置都应使会话进入可诊断的降级或停止状态。

## 3. 软件分层与职责

| 层 | 位置 | 职责与边界 |
|---|---|---|
| 客户端 UI | `platform/macos`、`platform/windows` | 两端都使用 Rust + GPUI 管理连接、状态、配置和诊断界面；具体技术选型见 [技术栈](technology-stack.md)。 |
| 协议模型 | `crates/stream-protocol` | 版本协商、消息字段、边界验证、控制消息认证语义；不得依赖平台 SDK。 |
| 会话核心 | `crates/stream-core` | 状态机、帧/切片序列、过期策略、FEC 管理、节奏策略、能力协商、统计和错误分类。 |
| macOS 平台适配 | `platform/macos` | CGDisplayStream、Core Audio、显示源、IOSurface、Metal、BSD UDP socket 集成、事件注入和权限提示；Rust bindings 优先，必要时使用最小 Objective-C/Objective-C++ shim。 |
| Windows 平台适配 | `platform/windows` | UDP socket 集成、D3D12/HLSL、DXGI、WASAPI、Win32 键鼠消息、设备和呈现状态管理；Rust bindings 优先，必要时使用最小 C++ shim。 |
| Native shim 边界 | 需要时添加 | 仅用于 Rust bindings 无法安全或完整暴露的平台接口；明确 C ABI 版本、错误返回和缓冲区租约，禁止 panic 穿越 ABI。客户端与共享后端本身优先直接链接 Rust crate。 |
| 工具与测量 | `tools/network`、`results/` | 可复现的网络测试脚本、命令记录和原始结果。 |

两端客户端都由 GPUI 绘制控制界面；视频帧不经过普通 UI 控件树逐帧上传。Windows 接收端的 DXGI swap chain 与 GPUI 窗口如何共存、Mac 上 Metal 编码和 GPUI Metal 上下文如何共享或隔离，需要先做平台原型。跨平台 UI 状态不直接持有 GPU/socket 原生对象。

平台 API 通过 Rust bindings 或最小 native shim 接入。边界上的缓冲区必须明确长度、对齐、线程规则和所有权租期；初版可显式复制，只有测量证明复制是瓶颈后再引入借用缓冲区或平台共享资源。资源不可在发送完成或 GPU fence 前复用。

当前交互协议留有空白草稿：[交互协议](../protocol/interaction.md)。本文只约束架构安全边界，不预设具体事件枚举或 wire fields。

实时路径采用 CGDisplayStream，旧 ScreenCaptureKit 探针仅用于对照。系统兼容性、色彩空间、传递函数、实际队列深度与采集帧率需在目标机器验证，见[变更记录](../records/2026-12-18-displaystream-audio.md)。

## 4. 运行时数据流

```mermaid
flowchart LR
  subgraph Mac[macOS 发送端]
    Source[显示源 / 可选虚拟显示]
    Capture[CGDisplayStream + IOSurface]
    Tap[Core Audio 系统声音]
    MEncode[Metal 预处理与编码]
    MSlots[有界共享帧槽]
    CoreTx[Rust 会话 / 分片 / FEC / pacing]
    MacUdp[原生 UDP 发送适配器]
    Source --> Capture --> MEncode --> MSlots --> CoreTx --> MacUdp
    Inject[原生输入注入]
    CoreRx[Rust 控制验证]
    Inject <-- CoreRx
  end
  subgraph Link[Thunderbolt / USB4 IP 网桥]
    UDP[视频 UDP 47000]
    Audio[系统音频 UDP 47003]
    Keyboard[键鼠 TCP 47002]
  end
  subgraph Win[Windows 接收端]
    WinUdp[Winsock 接收适配器]
    CoreRxW[Rust 验包 / 重组 / FEC / 帧截止时间]
    Upload[D3D12 上传与解码]
    Present[DXGI 呈现]
    Input[Win32 消息]
    Sound[WASAPI]
    WinUdp --> CoreRxW --> Upload --> Present
    Input --> CoreTxW[Rust 控制序列与会话]
  end
  MacUdp --> UDP --> WinUdp
  Tap --> Audio --> Sound
  CoreTxW --> Keyboard --> CoreRx
  CoreTx <--> Control[会话与 NACK UDP 47001] <--> CoreRxW
```

图中的 `Winsock RIO`、Metal shared buffer、GPU 直写和批量发送是候选优化路径。普通 Winsock、普通上传堆和显式复制作为可运行基线保留；测量后逐项替换，确保优化失败时仍有功能正确的路径。

## 5. 会话与协商

建议会话状态为 `Idle → Discovering → Connecting → Negotiating → Streaming`，并包含 `Degraded`、`Stopping`、`Failed` 状态。状态转换只由 Rust 会话核心判定；平台端通过事件回报采集、socket、GPU、权限和呈现错误。

建立视频流前交换带版本的会话描述，至少包含：

- 协议版本、会话随机标识和 nonce；
- 双方角色及可用编解码档；
- 分辨率、刷新率、输入像素格式、色彩空间/传递函数；
- 最大不分片 UDP 数据报、目标码率、切片几何和 FEC 档；
- 当前会话是否启用输入控制，以及认证/加密能力。

协商失败时应给出具体原因，不允许两端各自假定相同的配置。断线重连创建新会话标识；旧会话的数据报应被丢弃。帧时间戳使用发送端单调时钟；未完成时钟同步前不能用接收端时钟直接计算单向传输延迟。

## 6. 视频格式与编解码

### 6.1 候选固定码率块格式

附件提出每 8 个水平相邻的 10-bit RGB 像素编码为 96 bit（12 字节），即 12 bpp。3840 像素每行有 480 块，每行压缩后 5760 字节；3840×2160 一帧为 12,441,600 字节；144 Hz 的纯视频负载约 14.33 Gbit/s。上述算术对应候选格式，不证明编码对所有输入均能在质量门槛内表示。

块格式草案由 8-bit 头、30-bit RGB 锚点和 58-bit 残差载荷组成。头字段是 2-bit 模式、2-bit 量化 shift、4-bit 查表索引。模式草案包括一般 DPCM、纯色块和双色块。一般模式将 YCoCg-R 差分 ZigZag 后写入模板位宽。所有位位置、字节序、补码/移位语义、保留模式、非法字段行为、色彩范围和舍入规则必须形成与语言无关的规范。

编码器不能静默截断超出位宽的残差。若 `shift=0..3` 和模板表都无法表示某块，必须选择已定义的逃逸/替代编码档，或拒绝该帧并报告原因；不能将越界值打包成看似有效的数据。量化导致的误差应有明确上限和测量语料。至少覆盖随机噪点、渐变、文字边缘、HDR/SDR、色彩极值、每个模板边界和每种模式。

建立 Rust CPU 参考实现作为规范 oracle，再分别实现 Metal 与 HLSL。双方共享黄金向量，编码/解码输出逐位比对；GPU 实现不得各自解释位布局。位精确可逆只适用于无量化的输入条件；含有右移量化的档位应称近无损并报告误差，而不是数学无损。

### 6.2 帧切片

候选帧按行划成 32 个纵向 Slice：16 个 68 行、16 个 67 行，总计 2160 行。3840 宽下每个 Slice 约 386–392 kB。该分法便于并行与先到先解，但切片数、行边界和每片截止时间都属于可协商配置；接收端需根据 session descriptor 验证，不从包号推测配置。

每个 Slice 独立拥有帧号、Slice 编号、数据包数量、期望字节数和截止时间。收到完整 Slice 或成功恢复后即可排入 GPU；超时或无法恢复时保留显示缓冲区该区域的上一份有效内容，并计入丢片指标。接收队列仅保留有限数量的在途帧，较旧且尚未呈现的帧可以直接丢弃。

## 7. 传输、分片与容错

当前 PoC 使用[视频传输协议 v1](../protocol/video-transport-v1.md)、[音频协议 v1](../protocol/audio-v1.md) 和 [TCP 键鼠协议 v2](../protocol/interaction.md)。音频按会话 ID 过滤，设备和网络异常只影响音频线程。身份认证与加密尚未实现，限可信直连使用。

直接注入自定义 Ethernet II 巨帧（EtherType `0x88B5`）的实验备选已正式放弃作为主路径（详见[传输层最终决策方案](../records/2026-12-14-transport-final-decision.md)）。最终选定的主传输方案为 **Thunderbolt / USB4 网桥上的零特权 IPv4/UDP + MTU 16000（默认 15,972-byte 不分片 UDP 载荷、`IP_DONTFRAG=1`）+ 发端防突发平滑 pacing（`max_catchup_us=20 µs`、Mac `SO_SNDBUF=4 MiB`）+ Windows 64 MiB `SO_RCVBUF` 高优接收 + 限时 1-RTT NACK 兜底**。该方案在 MTU 16000 下实测达到 **18.96 Gbit/s L2（物理上限 18.99 Gbit/s 的 99.85%）**，14.76 / 16.0 / 17.7 Gbit/s 30 秒单向均 0 丢包，满载 1000 Hz 反向控制/NACK RTT P50 0.17–0.18 ms、P99 0.34–0.42 ms（详见[MTU 16000 UDP 实测记录](../records/2026-12-14-udp-mtu16000-baseline.md)）。30 分钟长稳与重启/热插拔 MTU 持久化仍作为 PoC 验收项。

在已定案的 16000 IP MTU 下，IPv4 头 20 字节、UDP 头 8 字节、32 字节候选协议头时，单包应用载荷上限约 15,940 字节；对 68 行 Slice（391,680 字节）仅需 **25 个数据包**（最后一包短于满载包）。若会话协商回退到 9000 MTU（8972 字节 UDP 载荷），则按协商值动态调整每片包数（约 44 包），不允许写死单一 MTU。

容错以 **限时 1-RTT NACK** 为主兜底（仅在剩余 Slice 截止时间足以完成往返时触发，超时即弃片保新帧，不阻塞后续帧）。单 XOR 奇偶包保留为协议可选扩展（开启时每 Slice 恢复最多 1 个丢包，不能恢复 2 个及以上丢包）；规范需说明 NACK 位图、可选 XOR 覆盖范围、短包补零方式与截止时间策略。

候选 12 bpp 档的 32 片 XOR 冗余约为 2.3%；附件给出的总线速预算约 14.76 Gbit/s，还包括约 3% 的封装/开销估算。链路阶段需以数据包实测重新计算该值。pacing 在每帧周期内平滑发送，不把整帧一次性突发到网卡队列；控制小包可优先调度，但不假设操作系统或交换驱动保证了优先级。

静止 Slice 心跳/哈希跳过先关闭。若发送端已更新参考哈希而更新包丢失，后续“未变化”心跳会让接收端永久保留旧图。重新启用前必须定义接收端基线确认、周期性强制刷新或修复请求、哈希版本与碰撞处理，并验证丢包后收敛。

## 8. Windows GPU 解码与呈现

接收的压缩数据进入有界的 CPU/上传缓冲区，D3D12 compute shader 按块解析 3×`uint32` 并输出解码像素。先使用标准上传堆和明确的资源状态/fence；只有硬件能力查询和性能测量支持时才使用 GPU Upload / ReBAR 等路径。每个资源在 GPU fence 完成前不得复用。

输出使用 DXGI swap chain。可变刷新率和 tearing 需运行时查询支持并按支持结果创建与呈现；不支持时走同步呈现回退。`Present(0, ALLOW_TEARING)` 不等价于零等待、零撕裂或固定 0.22 ms 呈现时间，需分别测量队列深度、Present 阻塞和显示器扫描延迟。

## 9. 反向控制与安全边界

Raw Input 事件按统一事件模型映射为鼠标移动/按键、滚轮和键盘事件，再由 Mac 原生层注入。协议中的裸 `magic + seq_id` 不能认证控制包。控制功能开放前必须具备显式配对、会话认证、消息完整性保护、反重放窗口、事件速率限制、权限失败反馈和用户可见的断开控制；不能仅因 Thunderbolt 是直连链路就信任任意 UDP 数据报。具体密码套件和密钥生命周期另行决策，不自创加密算法。

输入注入需要操作系统授权。每次会话要显示输入控制已启用状态，失去授权或焦点策略不满足时停止注入，但视频接收可继续。按键按下/释放须成对处理；连接中断时释放已注入的按键与鼠标按钮，避免远端留下持续按压状态。

## 10. 缓冲、延迟与内存预算

候选发送侧三帧压缩槽约 37.3 MB；接收侧至少需要有限的包槽、组装区、GPU 上传区和呈现纹理。确切数量根据驱动和帧队列测量决定，必须限制总内存并记录 high-water mark。无界 channel 或自动排队多帧会直接增加输入到显示的延迟，禁止使用。

附件列出的 0.20/0.20/0.18/0.40/0.22 ms 分段和 1.20 ms 软件总和是估算。项目需记录采集回调、Metal 完成、包发送/接收、Slice 完成、D3D fence、Present 调用与返回时间；跨机器单向时间需基于同步后的时钟并报告误差。玻璃到玻璃延迟另用外部高速摄影/光电方式测量，不从软件时间相加推断。

性能门槛至少同时记录 P50/P95/P99、帧周期、帧丢弃率、Slice 超时率、FEC 恢复数、每包有效载荷、码率、CPU/GPU 时间、队列深度和控制流 RTT。测试报告必须注明设备、操作系统、驱动、显示器刷新率、接口 MTU 和工具版本。

## 11. 错误和恢复

| 故障 | 处理 |
|---|---|
| 网桥断开 / 对端不可达 | 停止发送新帧，清空旧会话数据，释放输入状态，显示断线并支持显式重连。 |
| 配置/协议不兼容 | 拒绝进入 Streaming，返回机器可读原因；不忽略未知必要字段。 |
| 单 Slice 数据包丢失 | 若同片其余包及 XOR 到达则恢复，否则在截止时间丢片并保留该区域上一份有效画面。 |
| 过期帧或队列积压 | 丢弃过期内容并保持最新帧优先；记录丢弃原因，不做无限重试。 |
| 捕获权限撤销 / 显示变化 | 暂停会话，重新探测配置；显示原因并等待用户处理。 |
| GPU 设备移除 / fence 超时 | 使会话降级或停止，释放失效资源，禁止复用未完成 buffer。 |
| 输入权限丢失 / 连接中断 | 立即停止注入并释放所有已按下输入状态。 |

## 12. 验证计划与冻结条件

- **协议**：边界值和畸形包测试、版本不兼容、帧号回绕、重连旧包、长度溢出和解析 fuzz；未知字段策略必须明确。
- **编解码**：CPU 参考 oracle、黄金向量、属性测试、Metal/HLSL 差分比对；测最大/平均误差和代表性画质语料。
- **网络**：不同 UDP 大小扫描、长时持续负载、受控丢包/突发丢包、双向并发控制流、断线重连；记录有效吞吐与延迟分布。
- **端到端**：先降低分辨率/刷新率，再逐步达到 4K144；检查内存上界、无界排队、GPU fence、Present 行为和降级路径。
- **安全与权限**：无配对包、伪造/重放包、速率滥用、权限撤销、断开时按键释放和用户关闭远控。

最终冻结 wire format 前需由协议文档定义所有字段和错误语义；冻结编码前需有 CPU oracle 和质量门槛；宣布 4K144 前需有至少 30 分钟的目标档稳定运行结果和可复现测量报告。

## 13. 外部 API 参考

- [Apple：Capturing screen content in macOS](https://developer.apple.com/documentation/screencapturekit/capturing-screen-content-in-macos)
- [Apple：Capture HDR content with ScreenCaptureKit（WWDC24）](https://developer.apple.com/videos/play/wwdc2024/10088/?time=521)
- [Microsoft：Winsock functions（含 RIO APIs）](https://learn.microsoft.com/en-us/windows/desktop/WinSock/winsock-functions)
- [Microsoft：Variable refresh rate displays](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/variable-refresh-rate-displays)

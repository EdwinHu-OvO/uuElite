# P2 低档位直通会话边界

日期：2026-12-15。状态：已实现并通过 P2，证据与限制见 [实测报告](2026-12-15-p2-desktop-stream.md)。

- 复用协议 v1，固定 `RawPassthrough/Bgra8`、1920×1080、60/1、1920×36 Slice（30 Slice，每片 276480 B，默认 15972 UDP 下 18 包）。像素逐行紧密排列 B/G/R/A 各 u8，平台行 padding 不进入网络，alpha 保留。默认配置不接受未实现的编解码/格式；不修改 interaction.md。
- Hello/HelloAck 采用已冻结 22-byte 载荷；Hello.session_id 非零、epoch=1。控制与视频端口分别 47001/47000，只接收显式配置对端。重复相同 Hello 只回 Ack，新 session 先丢弃旧组装/待呈现帧再接纳。心跳 250 ms，1 秒无对端活动停止旧会话并清空旧画面；发端重新 Hello，不无限缓存断线期间的帧。
- Sender 重传仍最多三帧，同一 Slice/缺口一次 NACK；P2 原始帧只经容量为 1 的 latest-frame mailbox 交接，覆写回收旧缓冲。采集回调不得阻塞网络，GPU 上传只有 fence 完成后可重用。关闭/停止通过原子取消通知，所有 socket 读操作有超时；控制 UI 不等待网络/GPU。
- 新增共享 `poc-session` 仅包含安全 Rust 会话/网络协作和诊断状态，保持 unsafe forbid，无平台 SDK；socket 调优和媒体访问由平台模块实现。
- macOS 在完整 BGRA CVPixelBuffer 的 read-only 锁生命周期内校验宽高、FourCC、row stride 与总长度，再逐行复制；native 指针不跨回调。Windows 以 BGRA 上传固定 1080p back buffers，DXGI stretch 适应窗口大小；GUI 与视频线程分别持有各自窗口/设备。
- 软件计时只比较同一主机单调时钟：callback→发送完成、重组完成→上传/fence 完成→Present 返回。统计有界滚动样本，输出明确其窗口；跨机单向延迟不做无同步时钟相减。
- P2 先固定当前验证过的 MTU 16000 链路。检测到 EMSGSIZE 等错误必须显示并停止/重新协商，不能静默 IP 分片。1080p60 低档实测不当作 P4 4K144 成果。
- 发端包内 pacing 为 800 MB/s（6.4 Gbps 瞬时预算；实际平均约 3.8 Gbps）。接收帧截止 20 ms，NACK RTT 预算 200 µs，发送补包只允许最近三帧且距原发送不超过 40 ms。停止期间排空 socket，避免旧 Hello 堆积后连续切换会话。
- 热插拔是平台生命周期边界：macOS ENOBUFS/EADDRNOTAVAIL、Windows WSAEINVAL/WSAENETRESET 等实测临时错误要求释放原 socket、清会话、200 ms 后重建；等待本地链路地址重新出现，禁止拿旧 session 继续显示。非临时错误仍明确报错结束。固定地址发生变化时需显式重配，尚未实现自动发现。
- 两个工作线程和统计线程均退出后才关闭 GPUI 主循环；GPU fence 有 5 秒超时。统计样本上限 4096，采集 mailbox 1、原始帧回收池 3、发送环 3、接收在途槽 3；日志逐秒写文件而非积压在内存。
- `recovered` 只计接收端已确认的 NACK 恢复，`retransmitted` 计发端补发尝试；UI 显示 requested/received 的 NACK 缺口估计，无法区分物理丢包、调度延迟导致的迟到及人为注入，不宣称精确原始网络丢包率。
- 长稳曾观察到罕见重叠帧触发核心惰性分配，Windows private bytes 分两次上升约 16 MiB。P2 接收会话建立时现调用 `Receiver::preallocate_buffers()` 预留三个 staging 槽和四个完成帧缓冲；方法不改变线协议或容量上限，P0 默认路径仍可按需分配。增加 100 帧复用测试，验证重复预留幂等、完成后仍为 3/4 个有界空闲缓冲。

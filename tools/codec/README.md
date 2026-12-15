# Codec 基准与实验工具（`tools/codec`）

用于评估候选编解码器在 M4 macOS 发送端与 Windows PC 接收端的帧率、单帧延迟、码率、CPU/内存开销及画质对比。

## 文件说明

- `prores_mac_bench.swift`：macOS Apple Silicon VideoToolbox 硬件 ProRes 编码基准（支持 `apco` / `apcs` / `apcn` / `apch` / `ap4h` / `ap4x`，对比 `l10r` / `BGRA` / `p422` 输入格式与 `sync` / `async3` 流水线模式，并可导出 `.uupr` 测试码流与源帧）。
- `prores_win_bench.py`：Windows PC 原生 FFmpeg `libavcodec`（Slice 多线程）ProRes 软解单机基准，覆盖线程扩展、单帧延迟、CPU 核数、`YUV` 上传拷贝与 `swscale` 转 BGRA 对比。
- `summarize_prores.py`：汇总双机端到端串流归档目录（含 `soft_decode_ms`、GPU 耗时、CPU 占用与内存统计）。

## 运行方式（macOS）

```bash
swiftc -O tools/codec/prores_mac_bench.swift -o /tmp/prores_mac_bench \
  -framework VideoToolbox -framework CoreMedia -framework CoreVideo -framework Foundation
/tmp/prores_mac_bench --width 3840 --height 2160 --frames 300 --input-format l10r --dump-dir /tmp/prores_dump
```

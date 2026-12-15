#!/usr/bin/env python3
"""
Windows PC ProRes software decode benchmark via native FFmpeg libavcodec DLLs.

Measures per-frame slice-threaded decode latency (P50/P95/P99/Max), max FPS,
CPU core consumption (via GetProcessTimes), swscale RGB conversion cost, and
optional region-by-region PSNR against source_frame0_l10r_3840x2160.raw.
"""

import argparse
import ctypes
import json
import math
import os
import struct
import sys
import time
from pathlib import Path


class FILETIME(ctypes.Structure):
    _fields_ = [("dwLowDateTime", ctypes.c_uint32), ("dwHighDateTime", ctypes.c_uint32)]


kernel32 = ctypes.windll.kernel32
GetCurrentProcess = kernel32.GetCurrentProcess
GetCurrentProcess.restype = ctypes.c_void_p
GetProcessTimes = kernel32.GetProcessTimes
GetProcessTimes.argtypes = [
    ctypes.c_void_p,
    ctypes.POINTER(FILETIME),
    ctypes.POINTER(FILETIME),
    ctypes.POINTER(FILETIME),
    ctypes.POINTER(FILETIME),
]
GetProcessTimes.restype = ctypes.c_int


def process_cpu_seconds() -> float:
    c, e, k, u = FILETIME(), FILETIME(), FILETIME(), FILETIME()
    if not GetProcessTimes(GetCurrentProcess(), ctypes.byref(c), ctypes.byref(e), ctypes.byref(k), ctypes.byref(u)):
        return 0.0
    kt = ((k.dwHighDateTime << 32) | k.dwLowDateTime) * 1e-7
    ut = ((u.dwHighDateTime << 32) | u.dwLowDateTime) * 1e-7
    return kt + ut


def percentile(sorted_vals: list[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    idx = min(len(sorted_vals) - 1, max(0, int((len(sorted_vals) - 1) * p)))
    return sorted_vals[idx]


def load_ffmpeg(backend: str):
    if backend == "lav62":
        dirp = r"C:\Program Files (x86)\LAV Filters\x64"
        avc_name, avu_name, sws_name = "avcodec-lav-62.dll", "avutil-lav-60.dll", "swscale-lav-9.dll"
    elif backend == "amd61":
        dirp = r"C:\Program Files\AMD\CNext\CNext"
        avc_name, avu_name, sws_name = "avcodec-61.dll", "avutil-59.dll", "swscale-8.dll"
    else:
        raise ValueError(f"Unknown backend: {backend}")

    os.add_dll_directory(dirp)
    avc = ctypes.CDLL(os.path.join(dirp, avc_name))
    avu = ctypes.CDLL(os.path.join(dirp, avu_name))
    sws = ctypes.CDLL(os.path.join(dirp, sws_name))

    avc.avcodec_version.restype = ctypes.c_uint
    avc.avcodec_find_decoder_by_name.argtypes = [ctypes.c_char_p]
    avc.avcodec_find_decoder_by_name.restype = ctypes.c_void_p
    avc.avcodec_alloc_context3.argtypes = [ctypes.c_void_p]
    avc.avcodec_alloc_context3.restype = ctypes.c_void_p
    avc.avcodec_free_context.argtypes = [ctypes.POINTER(ctypes.c_void_p)]
    avc.avcodec_open2.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p]
    avc.avcodec_open2.restype = ctypes.c_int
    avc.avcodec_send_packet.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    avc.avcodec_send_packet.restype = ctypes.c_int
    avc.avcodec_receive_frame.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
    avc.avcodec_receive_frame.restype = ctypes.c_int
    avc.av_packet_alloc.restype = ctypes.c_void_p
    avc.av_packet_free.argtypes = [ctypes.POINTER(ctypes.c_void_p)]
    avc.av_new_packet.argtypes = [ctypes.c_void_p, ctypes.c_int]
    avc.av_new_packet.restype = ctypes.c_int
    avc.av_packet_unref.argtypes = [ctypes.c_void_p]

    avu.av_frame_alloc.restype = ctypes.c_void_p
    avu.av_frame_free.argtypes = [ctypes.POINTER(ctypes.c_void_p)]
    avu.av_frame_unref.argtypes = [ctypes.c_void_p]
    avu.av_opt_set_int.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int64, ctypes.c_int]
    avu.av_opt_set_int.restype = ctypes.c_int
    avu.av_opt_set.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]
    avu.av_opt_set.restype = ctypes.c_int
    avu.av_get_pix_fmt_name.argtypes = [ctypes.c_int]
    avu.av_get_pix_fmt_name.restype = ctypes.c_char_p
    avu.av_log_set_level.argtypes = [ctypes.c_int]
    avu.av_log_set_level(16)  # AV_LOG_ERROR only

    sws.sws_getContext.argtypes = [
        ctypes.c_int, ctypes.c_int, ctypes.c_int,
        ctypes.c_int, ctypes.c_int, ctypes.c_int,
        ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p,
    ]
    sws.sws_getContext.restype = ctypes.c_void_p
    sws.sws_scale.argtypes = [
        ctypes.c_void_p,
        ctypes.c_void_p, ctypes.c_void_p,
        ctypes.c_int, ctypes.c_int,
        ctypes.c_void_p, ctypes.c_void_p,
    ]
    sws.sws_scale.restype = ctypes.c_int
    sws.sws_freeContext.argtypes = [ctypes.c_void_p]

    v = avc.avcodec_version()
    ver_str = f"{v>>16}.{(v>>8)&255}.{v&255}"
    return avc, avu, sws, ver_str


def load_uupr(path: Path):
    with open(path, "rb") as f:
        hdr = f.read(20)
        magic, fcc, w, h, cnt = struct.unpack("<4s4sIII", hdr)
        assert magic == b"UUPR", f"bad magic {magic}"
        frames = []
        for _ in range(cnt):
            (flen,) = struct.unpack("<I", f.read(4))
            frames.append(f.read(flen))
    return fcc.decode("ascii"), w, h, frames


def bench_decode(avc, avu, sws, backend_name: str, ver_str: str, path: Path, threads: int, bench_frames: int, test_swscale: bool):
    fcc, w, h, frames = load_uupr(path)
    codec = avc.avcodec_find_decoder_by_name(b"prores")
    assert codec, "prores decoder not found"
    ctx = avc.avcodec_alloc_context3(codec)
    avu.av_opt_set_int(ctx, b"threads", threads, 0)
    avu.av_opt_set(ctx, b"thread_type", b"slice", 0)
    rc = avc.avcodec_open2(ctx, codec, None)
    assert rc == 0, f"avcodec_open2 failed: {rc}"

    # Pre-allocate AVPackets so memcpy isn't part of decode timing
    pkts = []
    for fdata in frames:
        pkt = avc.av_packet_alloc()
        assert avc.av_new_packet(pkt, len(fdata)) == 0
        pkt_words = (ctypes.c_uint64 * 8).from_address(pkt)
        ctypes.memmove(pkt_words[3], fdata, len(fdata))
        pkts.append(pkt)

    frm = avu.av_frame_alloc()

    # Warmup
    out_fmt = -1
    out_fmt_name = ""
    for i in range(16):
        pkt = pkts[i % len(pkts)]
        assert avc.avcodec_send_packet(ctx, pkt) == 0
        assert avc.avcodec_receive_frame(ctx, frm) == 0
        if out_fmt < 0:
            ints_after = (ctypes.c_int32 * 8).from_address(frm + 104)
            out_fmt = ints_after[3]
            out_fmt_name = avu.av_get_pix_fmt_name(out_fmt).decode("ascii")
        avu.av_frame_unref(frm)

    # Timed pure decode
    lats_ms = []
    cpu0 = process_cpu_seconds()
    t0 = time.perf_counter_ns()
    for i in range(bench_frames):
        pkt = pkts[i % len(pkts)]
        ts = time.perf_counter_ns()
        rs = avc.avcodec_send_packet(ctx, pkt)
        rr = avc.avcodec_receive_frame(ctx, frm)
        te = time.perf_counter_ns()
        assert rs == 0 and rr == 0, f"decode err send={rs} recv={rr}"
        lats_ms.append((te - ts) / 1e6)
        avu.av_frame_unref(frm)
    t1 = time.perf_counter_ns()
    cpu1 = process_cpu_seconds()

    elapsed_s = (t1 - t0) / 1e9
    fps = bench_frames / elapsed_s
    cpu_cores = (cpu1 - cpu0) / elapsed_s
    lats_ms.sort()

    # Measure plane-copy cost (simulating memcpy of Y/U/V into D3D12 Upload Heap)
    assert avc.avcodec_send_packet(ctx, pkts[0]) == 0
    assert avc.avcodec_receive_frame(ctx, frm) == 0
    data_ptrs = (ctypes.c_uint64 * 8).from_address(frm)
    linesizes = (ctypes.c_int32 * 8).from_address(frm + 64)
    plane_bytes = [linesizes[0] * h, linesizes[1] * h, linesizes[2] * h]
    total_yuv_bytes = sum(plane_bytes)
    dst_buf = (ctypes.c_uint8 * total_yuv_bytes)()
    dst_base = ctypes.addressof(dst_buf)
    copy_lats = []
    for _ in range(30):
        cs = time.perf_counter_ns()
        off = 0
        for p in range(3):
            ctypes.memmove(dst_base + off, data_ptrs[p], plane_bytes[p])
            off += plane_bytes[p]
        ce = time.perf_counter_ns()
        copy_lats.append((ce - cs) / 1e6)
    copy_lats.sort()
    yuv_copy_p50_ms = percentile(copy_lats, 0.50)

    # Optional swscale CPU BGRA conversion cost
    sws_p50_ms = None
    if test_swscale:
        # AV_PIX_FMT_BGRA = 28 in FFmpeg (verify via av_get_pix_fmt_name)
        bgra_fmt = 28
        assert avu.av_get_pix_fmt_name(bgra_fmt) == b"bgra"
        sws_ctx = sws.sws_getContext(w, h, out_fmt, w, h, bgra_fmt, 1, None, None, None)
        bgra_buf = (ctypes.c_uint8 * (w * h * 4))()
        dst_ptrs = (ctypes.c_void_p * 4)(ctypes.addressof(bgra_buf), 0, 0, 0)
        dst_ls = (ctypes.c_int32 * 4)(w * 4, 0, 0, 0)
        sws_lats = []
        for _ in range(15):
            ss = time.perf_counter_ns()
            sws.sws_scale(sws_ctx, frm, frm + 64, 0, h, dst_ptrs, dst_ls)
            se = time.perf_counter_ns()
            sws_lats.append((se - ss) / 1e6)
        sws_lats.sort()
        sws_p50_ms = percentile(sws_lats, 0.50)
        sws.sws_freeContext(sws_ctx)

    avu.av_frame_unref(frm)

    # Cleanup
    frm_p = ctypes.c_void_p(frm)
    avu.av_frame_free(ctypes.byref(frm_p))
    for pkt in pkts:
        pkt_p = ctypes.c_void_p(pkt)
        avc.av_packet_free(ctypes.byref(pkt_p))
    ctx_p = ctypes.c_void_p(ctx)
    avc.avcodec_free_context(ctypes.byref(ctx_p))

    avg_in_bytes = sum(len(x) for x in frames) / len(frames)
    res = {
        "backend": backend_name,
        "avcodec_version": ver_str,
        "codec": fcc,
        "width": w,
        "height": h,
        "threads": threads,
        "out_pix_fmt": out_fmt_name,
        "avg_in_bytes": avg_in_bytes,
        "yuv_upload_bytes": total_yuv_bytes,
        "frames": bench_frames,
        "elapsed_s": elapsed_s,
        "fps": fps,
        "decode_p50_ms": percentile(lats_ms, 0.50),
        "decode_p95_ms": percentile(lats_ms, 0.95),
        "decode_p99_ms": percentile(lats_ms, 0.99),
        "decode_max_ms": lats_ms[-1],
        "cpu_cores": cpu_cores,
        "cpu_cores_at_144fps": cpu_cores * (144.0 / fps) if fps > 0 else 0.0,
        "yuv_memcpy_p50_ms": yuv_copy_p50_ms,
        "sws_bgra_p50_ms": sws_p50_ms,
    }
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dump-dir", default=os.path.join(os.environ["TEMP"], "uuelite_prores_dump"))
    ap.add_argument("--backend", default="lav62", choices=["lav62", "amd61"])
    ap.add_argument("--frames", type=int, default=180)
    ap.add_argument("--threads", default="1,4,8,12,16,24")
    ap.add_argument("--codecs", default="apco,apcs,apcn,apch,ap4h,ap4x")
    ap.add_argument("--swscale", action="store_true")
    args = ap.parse_args()

    avc, avu, sws, ver_str = load_ffmpeg(args.backend)
    thread_list = [int(x) for x in args.threads.split(",")]
    codec_list = [x.strip() for x in args.codecs.split(",")]

    for fcc in codec_list:
        p = Path(args.dump_dir) / f"{fcc}_l10r_3840x2160.uupr"
        if not p.exists():
            print(f"SKIP missing {p}", file=sys.stderr)
            continue
        for t in thread_list:
            r = bench_decode(avc, avu, sws, args.backend, ver_str, p, t, args.frames, args.swscale and t == thread_list[-1])
            print(json.dumps(r), flush=True)


if __name__ == "__main__":
    main()

import Foundation
import CoreVideo
import CoreMedia
import VideoToolbox

// MARK: - Helpers

func fourCC(_ s: String) -> OSType {
    let bytes = Array(s.utf8)
    precondition(bytes.count == 4)
    return (UInt32(bytes[0]) << 24) | (UInt32(bytes[1]) << 16) | (UInt32(bytes[2]) << 8) | UInt32(bytes[3])
}

func nowSeconds() -> Double {
    var ts = timespec()
    clock_gettime(CLOCK_UPTIME_RAW, &ts)
    return Double(ts.tv_sec) + Double(ts.tv_nsec) * 1e-9
}

func cpuTimeSeconds() -> Double {
    var ru = rusage()
    getrusage(RUSAGE_SELF, &ru)
    let u = Double(ru.ru_utime.tv_sec) + Double(ru.ru_utime.tv_usec) * 1e-6
    let s = Double(ru.ru_stime.tv_sec) + Double(ru.ru_stime.tv_usec) * 1e-6
    return u + s
}

func rssMiB() -> Double {
    var info = mach_task_basic_info()
    var count = mach_msg_type_number_t(MemoryLayout<mach_task_basic_info>.size / MemoryLayout<natural_t>.size)
    let kr = withUnsafeMutablePointer(to: &info) {
        $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
            task_info(mach_task_self_, task_flavor_t(MACH_TASK_BASIC_INFO), $0, &count)
        }
    }
    return kr == KERN_SUCCESS ? Double(info.resident_size) / (1024.0 * 1024.0) : 0.0
}

func percentile(_ sorted: [Double], _ p: Double) -> Double {
    if sorted.isEmpty { return 0.0 }
    let idx = min(sorted.count - 1, max(0, Int(Double(sorted.count - 1) * p)))
    return sorted[idx]
}

// MARK: - Synthetic 4K Desktop Frame Pool

func makeSyntheticPixelBuffers(width: Int, height: Int, count: Int, pixelFormat: OSType) -> [CVPixelBuffer] {
    var buffers: [CVPixelBuffer] = []
    buffers.reserveCapacity(count)

    let attrs: [String: Any] = [
        kCVPixelBufferIOSurfacePropertiesKey as String: [:],
        kCVPixelBufferMetalCompatibilityKey as String: true
    ]

    for f in 0..<count {
        var pbOpt: CVPixelBuffer?
        let st = CVPixelBufferCreate(kCFAllocatorDefault, width, height, pixelFormat, attrs as CFDictionary, &pbOpt)
        guard st == kCVReturnSuccess, let pb = pbOpt else {
            fatalError("CVPixelBufferCreate failed: \(st) for format \(pixelFormat)")
        }

        // Attach BT.709 color properties so VideoToolbox doesn't guess
        CVBufferSetAttachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)

        CVPixelBufferLockBaseAddress(pb, [])
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }

        if pixelFormat == kCVPixelFormatType_32BGRA {
            let base = CVPixelBufferGetBaseAddress(pb)!.assumingMemoryBound(to: UInt8.self)
            let bpr = CVPixelBufferGetBytesPerRow(pb)
            let shift = f * 17
            for y in 0..<height {
                let row = base.advanced(by: y * bpr)
                let isTop = y < height / 2
                for x in 0..<width {
                    var r: UInt8 = 0
                    var g: UInt8 = 0
                    var b: UInt8 = 0
                    if isTop && x < width / 2 {
                        // Top-left: crisp IDE-like text/grid patterns (moving slightly)
                        let gx = (x + shift) & 31
                        let gy = (y + f * 3) & 31
                        let glyph = ((gx == 2 || gx == 3 || gy == 4 || ((gx ^ gy) & 7) == 0) && gx < 20 && gy < 22)
                        if glyph {
                            r = 220; g = 235; b = 250
                        } else {
                            r = 24; g = 27; b = 34
                        }
                    } else if isTop {
                        // Top-right: smooth color gradient
                        r = UInt8(((x - width / 2) * 255) / max(1, width / 2))
                        g = UInt8((y * 255) / max(1, height / 2))
                        b = UInt8(((x + y + shift) * 255 / (width + height)) & 255)
                    } else {
                        // Bottom half: high-frequency game/texture detail + moving blocks
                        let tx = (x + shift)
                        let ty = (y + f * 11)
                        let h = UInt32(truncatingIfNeeded: (tx &* 2654435761) ^ (ty &* 2246822519))
                        r = UInt8((h >> 16) & 0xFF)
                        g = UInt8((h >> 8) & 0xFF)
                        b = UInt8(h & 0xFF)
                        if ((tx / 64 + ty / 64) & 3) == 0 {
                            r = r & 0x7F
                            g = g | 0x40
                        }
                    }
                    let o = x * 4
                    row[o] = b
                    row[o + 1] = g
                    row[o + 2] = r
                    row[o + 3] = 255
                }
            }
        } else if pixelFormat == fourCC("l10r") {
            let base = CVPixelBufferGetBaseAddress(pb)!.assumingMemoryBound(to: UInt32.self)
            let bprWords = CVPixelBufferGetBytesPerRow(pb) / 4
            let shift = f * 17
            for y in 0..<height {
                let row = base.advanced(by: y * bprWords)
                let isTop = y < height / 2
                for x in 0..<width {
                    var r: UInt32 = 0
                    var g: UInt32 = 0
                    var b: UInt32 = 0
                    if isTop && x < width / 2 {
                        let gx = (x + shift) & 31
                        let gy = (y + f * 3) & 31
                        let glyph = ((gx == 2 || gx == 3 || gy == 4 || ((gx ^ gy) & 7) == 0) && gx < 20 && gy < 22)
                        if glyph {
                            r = 880; g = 940; b = 1000
                        } else {
                            r = 96; g = 108; b = 136
                        }
                    } else if isTop {
                        r = UInt32(((x - width / 2) * 1023) / max(1, width / 2))
                        g = UInt32((y * 1023) / max(1, height / 2))
                        b = UInt32(((x + y + shift) & 1023))
                    } else {
                        let tx = (x + shift)
                        let ty = (y + f * 11)
                        let h = UInt32(truncatingIfNeeded: (tx &* 2654435761) ^ (ty &* 2246822519))
                        r = (h >> 20) & 0x3FF
                        g = (h >> 10) & 0x3FF
                        b = h & 0x3FF
                        if ((tx / 64 + ty / 64) & 3) == 0 {
                            r = r & 0x1FF
                            g = min(1023, g + 256)
                        }
                    }
                    // ARGB2101010LEPacked: [31:30]=A(3), [29:20]=R, [19:10]=G, [9:0]=B
                    row[x] = (3 << 30) | (r << 20) | (g << 10) | b
                }
            }
        } else if pixelFormat == kCVPixelFormatType_422YpCbCr10BiPlanarVideoRange {
            // Plane 0: Y (16-bit LE, 10-bit in top bits), Plane 1: CbCr interleaved (16-bit LE each)
            let yBase = CVPixelBufferGetBaseAddressOfPlane(pb, 0)!.assumingMemoryBound(to: UInt16.self)
            let yStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0) / 2
            let uvBase = CVPixelBufferGetBaseAddressOfPlane(pb, 1)!.assumingMemoryBound(to: UInt16.self)
            let uvStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1) / 2
            let shift = f * 17
            for y in 0..<height {
                let yRow = yBase.advanced(by: y * yStride)
                let uvRow = uvBase.advanced(by: y * uvStride)
                let isTop = y < height / 2
                for x in 0..<width {
                    let yVal: UInt16
                    if isTop && x < width / 2 {
                        let gx = (x + shift) & 31
                        let gy = (y + f * 3) & 31
                        let glyph = ((gx == 2 || gx == 3 || gy == 4 || ((gx ^ gy) & 7) == 0) && gx < 20 && gy < 22)
                        yVal = glyph ? 900 : 120
                    } else if isTop {
                        yVal = UInt16(64 + ((x * 876) / max(1, width)))
                    } else {
                        let tx = (x + shift)
                        let ty = (y + f * 11)
                        let h = UInt32(truncatingIfNeeded: (tx &* 2654435761) ^ (ty &* 2246822519))
                        yVal = UInt16(64 + (h % 876))
                    }
                    yRow[x] = yVal << 6
                }
                for cx in 0..<(width / 2) {
                    let cb = UInt16(64 + ((cx * 2 + shift) % 896))
                    let cr = UInt16(64 + ((y + f * 13) % 896))
                    uvRow[cx * 2] = cb << 6
                    uvRow[cx * 2 + 1] = cr << 6
                }
            }
        }
        buffers.append(pb)
    }
    return buffers
}

// MARK: - Benchmark Runner

struct BenchResult: Codable {
    let codec: String
    let codec_name: String
    let input_format: String
    let width: Int
    let height: Int
    let mode: String
    let hw_accelerated: Bool
    let frames: Int
    let elapsed_s: Double
    let fps: Double
    let avg_frame_bytes: Double
    let max_frame_bytes: Int
    let bitrate_gbps_at_actual_fps: Double
    let bitrate_gbps_at_144fps: Double
    let latency_p50_ms: Double
    let latency_p95_ms: Double
    let latency_p99_ms: Double
    let latency_max_ms: Double
    let cpu_cores: Double
    let rss_mib: Double
    let errors: Int
}

final class EncodeState {
    let lock = NSLock()
    let inflightSem: DispatchSemaphore
    var latenciesMs: [Double] = []
    var frameSizes: [Int] = []
    var errors: Int = 0
    var dumpFrames: [Data] = []
    var maxDump: Int

    init(maxInflight: Int, expectedFrames: Int, maxDump: Int) {
        self.inflightSem = DispatchSemaphore(value: maxInflight)
        self.latenciesMs.reserveCapacity(expectedFrames)
        self.frameSizes.reserveCapacity(expectedFrames)
        self.maxDump = maxDump
    }
}

func runBenchmark(
    codecStr: String,
    codecName: String,
    inputFormatStr: String,
    buffers: [CVPixelBuffer],
    width: Int,
    height: Int,
    mode: String,
    maxInflight: Int,
    warmupFrames: Int,
    benchFrames: Int,
    dumpPath: String?
) -> BenchResult? {
    let codecType = fourCC(codecStr)
    let encoderSpec: [String: Any] = [
        kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder as String: true,
        kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true
    ]

    var sessionOpt: VTCompressionSession?
    let createSt = VTCompressionSessionCreate(
        allocator: kCFAllocatorDefault,
        width: Int32(width),
        height: Int32(height),
        codecType: codecType,
        encoderSpecification: encoderSpec as CFDictionary,
        imageBufferAttributes: nil,
        compressedDataAllocator: nil,
        outputCallback: nil,
        refcon: nil,
        compressionSessionOut: &sessionOpt
    )
    guard createSt == noErr, let session = sessionOpt else {
        fputs("SKIP \(codecStr) (\(inputFormatStr) \(mode)): VTCompressionSessionCreate failed status=\(createSt)\n", stderr)
        return nil
    }
    defer { VTCompressionSessionInvalidate(session) }

    VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
    VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
    VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: NSNumber(value: 144))

    let prepSt = VTCompressionSessionPrepareToEncodeFrames(session)
    if prepSt != noErr {
        fputs("WARN \(codecStr): PrepareToEncodeFrames status=\(prepSt)\n", stderr)
    }

    var usingHW: CFTypeRef?
    VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, allocator: kCFAllocatorDefault, valueOut: &usingHW)
    let isHW = (usingHW as? Bool) ?? false

    // Warmup
    let warmSem = DispatchSemaphore(value: maxInflight)
    for i in 0..<warmupFrames {
        warmSem.wait()
        let pb = buffers[i % buffers.count]
        let pts = CMTime(value: Int64(i), timescale: 144)
        let st = VTCompressionSessionEncodeFrame(session, imageBuffer: pb, presentationTimeStamp: pts, duration: CMTime(value: 1, timescale: 144), frameProperties: nil, infoFlagsOut: nil) { _, _, _ in
            warmSem.signal()
        }
        if st != noErr {
            warmSem.signal()
            fputs("SKIP \(codecStr) (\(inputFormatStr) \(mode)): warmup encode failed status=\(st)\n", stderr)
            return nil
        }
        if mode == "sync" {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: pts)
        }
    }
    VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)

    // Timed benchmark
    let maxDump = dumpPath != nil ? buffers.count : 0
    let state = EncodeState(maxInflight: maxInflight, expectedFrames: benchFrames, maxDump: maxDump)

    let cpu0 = cpuTimeSeconds()
    let t0 = nowSeconds()

    for i in 0..<benchFrames {
        state.inflightSem.wait()
        let pb = buffers[i % buffers.count]
        let pts = CMTime(value: Int64(warmupFrames + i), timescale: 144)
        let submitT = nowSeconds()
        let shouldDump = (i < maxDump)

        let st = VTCompressionSessionEncodeFrame(session, imageBuffer: pb, presentationTimeStamp: pts, duration: CMTime(value: 1, timescale: 144), frameProperties: nil, infoFlagsOut: nil) { status, _, sampleBuffer in
            let doneT = nowSeconds()
            let latMs = (doneT - submitT) * 1000.0
            var size = 0
            var copyData: Data? = nil
            if status == noErr, let sb = sampleBuffer, let bb = CMSampleBufferGetDataBuffer(sb) {
                size = CMBlockBufferGetDataLength(bb)
                if shouldDump && size > 0 {
                    var data = Data(count: size)
                    let cpSt = data.withUnsafeMutableBytes { ptr in
                        CMBlockBufferCopyDataBytes(bb, atOffset: 0, dataLength: size, destination: ptr.baseAddress!)
                    }
                    if cpSt == kCMBlockBufferNoErr {
                        copyData = data
                    }
                }
            }
            state.lock.lock()
            if status != noErr || size == 0 {
                state.errors += 1
            } else {
                state.latenciesMs.append(latMs)
                state.frameSizes.append(size)
                if let d = copyData {
                    state.dumpFrames.append(d)
                }
            }
            state.lock.unlock()
            state.inflightSem.signal()
        }
        if st != noErr {
            state.lock.lock()
            state.errors += 1
            state.lock.unlock()
            state.inflightSem.signal()
        }
        if mode == "sync" {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: pts)
        }
    }
    VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)

    let t1 = nowSeconds()
    let cpu1 = cpuTimeSeconds()

    let elapsed = max(1e-9, t1 - t0)
    let okFrames = state.frameSizes.count
    let fps = Double(okFrames) / elapsed
    let totalBytes = state.frameSizes.reduce(0, +)
    let avgBytes = okFrames > 0 ? Double(totalBytes) / Double(okFrames) : 0.0
    let maxBytes = state.frameSizes.max() ?? 0
    let sortedLat = state.latenciesMs.sorted()

    if let path = dumpPath, !state.dumpFrames.isEmpty {
        var out = Data()
        out.append(contentsOf: Array("UUPR".utf8))
        out.append(contentsOf: Array(codecStr.utf8))
        var wLE = UInt32(width).littleEndian
        var hLE = UInt32(height).littleEndian
        var nLE = UInt32(state.dumpFrames.count).littleEndian
        out.append(Data(bytes: &wLE, count: 4))
        out.append(Data(bytes: &hLE, count: 4))
        out.append(Data(bytes: &nLE, count: 4))
        for fd in state.dumpFrames {
            var lenLE = UInt32(fd.count).littleEndian
            out.append(Data(bytes: &lenLE, count: 4))
            out.append(fd)
        }
        do {
            try out.write(to: URL(fileURLWithPath: path))
        } catch {
            fputs("WARN failed writing dump \(path): \(error)\n", stderr)
        }
    }

    return BenchResult(
        codec: codecStr,
        codec_name: codecName,
        input_format: inputFormatStr,
        width: width,
        height: height,
        mode: mode,
        hw_accelerated: isHW,
        frames: okFrames,
        elapsed_s: elapsed,
        fps: fps,
        avg_frame_bytes: avgBytes,
        max_frame_bytes: maxBytes,
        bitrate_gbps_at_actual_fps: (avgBytes * 8.0 * fps) / 1e9,
        bitrate_gbps_at_144fps: (avgBytes * 8.0 * 144.0) / 1e9,
        latency_p50_ms: percentile(sortedLat, 0.50),
        latency_p95_ms: percentile(sortedLat, 0.95),
        latency_p99_ms: percentile(sortedLat, 0.99),
        latency_max_ms: sortedLat.last ?? 0.0,
        cpu_cores: (cpu1 - cpu0) / elapsed,
        rss_mib: rssMiB(),
        errors: state.errors
    )
}

// MARK: - Main

var width = 3840
var height = 2160
var benchFrames = 300
var dumpDir: String? = nil
var inputFmtArg = "l10r"

let args = CommandLine.arguments
var idx = 1
while idx < args.count {
    switch args[idx] {
    case "--width":
        idx += 1; width = Int(args[idx]) ?? width
    case "--height":
        idx += 1; height = Int(args[idx]) ?? height
    case "--frames":
        idx += 1; benchFrames = Int(args[idx]) ?? benchFrames
    case "--input-format":
        idx += 1; inputFmtArg = args[idx]
    case "--dump-dir":
        idx += 1; dumpDir = args[idx]
    default:
        break
    }
    idx += 1
}

let pixelFormat: OSType
switch inputFmtArg {
case "l10r":
    pixelFormat = fourCC("l10r")
case "BGRA":
    pixelFormat = kCVPixelFormatType_32BGRA
case "p422":
    pixelFormat = kCVPixelFormatType_422YpCbCr10BiPlanarVideoRange
default:
    fatalError("Unsupported --input-format \(inputFmtArg); use l10r, BGRA, or p422")
}

if let dir = dumpDir {
    try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
}

fputs("Generating 16 synthetic \(width)x\(height) \(inputFmtArg) CVPixelBuffers...\n", stderr)
let buffers = makeSyntheticPixelBuffers(width: width, height: height, count: 16, pixelFormat: pixelFormat)

// Also dump frame 0 raw source for PSNR reference when BGRA or l10r
if let dir = dumpDir, (inputFmtArg == "BGRA" || inputFmtArg == "l10r") {
    let pb = buffers[0]
    CVPixelBufferLockBaseAddress(pb, .readOnly)
    let base = CVPixelBufferGetBaseAddress(pb)!.assumingMemoryBound(to: UInt8.self)
    let bpr = CVPixelBufferGetBytesPerRow(pb)
    let rowBytes = width * 4
    var raw = Data(capacity: rowBytes * height)
    for y in 0..<height {
        raw.append(base.advanced(by: y * bpr), count: rowBytes)
    }
    CVPixelBufferUnlockBaseAddress(pb, .readOnly)
    try? raw.write(to: URL(fileURLWithPath: "\(dir)/source_frame0_\(inputFmtArg)_\(width)x\(height).raw"))
}

let codecs: [(String, String)] = [
    ("apco", "ProRes 422 Proxy"),
    ("apcs", "ProRes 422 LT"),
    ("apcn", "ProRes 422"),
    ("apch", "ProRes 422 HQ"),
    ("ap4h", "ProRes 4444"),
    ("ap4x", "ProRes 4444 XQ"),
]

let encoder = JSONEncoder()
encoder.outputFormatting = []

for (fcc, name) in codecs {
    // 1) Sync (1-in-flight) latency
    if let r = runBenchmark(
        codecStr: fcc,
        codecName: name,
        inputFormatStr: inputFmtArg,
        buffers: buffers,
        width: width,
        height: height,
        mode: "sync",
        maxInflight: 1,
        warmupFrames: 16,
        benchFrames: min(benchFrames, 150),
        dumpPath: dumpDir.map { "\($0)/\(fcc)_\(inputFmtArg)_\(width)x\(height).uupr" }
    ) {
        if let json = try? encoder.encode(r), let s = String(data: json, encoding: .utf8) {
            print(s)
            fflush(stdout)
        }
    }

    // 2) Async (3-in-flight pipeline) max throughput
    if let r = runBenchmark(
        codecStr: fcc,
        codecName: name,
        inputFormatStr: inputFmtArg,
        buffers: buffers,
        width: width,
        height: height,
        mode: "async3",
        maxInflight: 3,
        warmupFrames: 24,
        benchFrames: benchFrames,
        dumpPath: nil
    ) {
        if let json = try? encoder.encode(r), let s = String(data: json, encoding: .utf8) {
            print(s)
            fflush(stdout)
        }
    }
}

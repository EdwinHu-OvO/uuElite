use apple_cf::cv::{CVMetalTexture, CVMetalTextureCache, CVPixelBuffer};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLComputeCommandEncoder,
    MTLComputePipelineState, MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLOrigin,
    MTLPixelFormat, MTLRegion, MTLResourceOptions, MTLSize, MTLTexture, MTLTextureDescriptor,
    MTLTextureUsage,
};
use screencapturekit::{
    cm::{CMSampleBufferExt, CMSampleBufferSCExt, SCFrameStatus},
    cv::CVPixelBufferLockFlags,
    prelude::*,
};
use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use stream_codec::{
    decode_block_strict, encode_frame_rgb10a2, slice_geometries, vectors, Block96, Rgb10,
    BLOCK_BYTES, BLOCK_PIXELS, BLOCK_WORDS,
};

const MSL_SOURCE: &str = include_str!("shaders/codec_12bpp_v1.metal");

#[repr(C)]
#[derive(Clone, Copy)]
struct EncodeParams {
    width: u32,
    blocks_per_row: u32,
    row_start: u32,
    row_count: u32,
    block_base: u32,
}

pub struct MetalCodecEncoder {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pso_r32uint: Retained<ProtocolObject<dyn MTLComputePipelineState>>,
    pso_packed: Retained<ProtocolObject<dyn MTLComputePipelineState>>,
    texture_cache: CVMetalTextureCache,
    device_name: String,
}

impl MetalCodecEncoder {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let device = MTLCreateSystemDefaultDevice().ok_or("No Metal device available")?;
        let device_name = device.name().to_string();
        let queue = device
            .newCommandQueue()
            .ok_or("Failed to create Metal command queue")?;
        let source = NSString::from_str(MSL_SOURCE);
        let library = device
            .newLibraryWithSource_options_error(&source, None)
            .map_err(|e| format!("MSL compile failed: {e}"))?;
        let fn_r32 = library
            .newFunctionWithName(&NSString::from_str("cs_encode_12bpp_v1_r32uint"))
            .ok_or("Missing cs_encode_12bpp_v1_r32uint")?;
        let fn_packed = library
            .newFunctionWithName(&NSString::from_str("cs_encode_12bpp_v1_packed_rgb10a2"))
            .ok_or("Missing cs_encode_12bpp_v1_packed_rgb10a2")?;
        let pso_r32uint = device
            .newComputePipelineStateWithFunction_error(&fn_r32)
            .map_err(|e| format!("PSO r32uint failed: {e}"))?;
        let pso_packed = device
            .newComputePipelineStateWithFunction_error(&fn_packed)
            .map_err(|e| format!("PSO packed failed: {e}"))?;

        let device_ptr: *mut c_void = Retained::as_ptr(&device) as *mut c_void;
        let texture_cache = unsafe { CVMetalTextureCache::with_device(device_ptr) }
            .map_err(|code| format!("CVMetalTextureCacheCreate failed: {code}"))?;

        Ok(Self {
            device,
            queue,
            pso_r32uint,
            pso_packed,
            texture_cache,
            device_name,
        })
    }

    fn alloc_shared_buffer(
        &self,
        bytes: usize,
    ) -> Result<Retained<ProtocolObject<dyn MTLBuffer>>, Box<dyn std::error::Error>> {
        self.device
            .newBufferWithLength_options(bytes, MTLResourceOptions::StorageModeShared)
            .ok_or_else(|| format!("MTLBuffer allocation failed ({bytes} bytes)").into())
    }

    fn upload_bgr10a2_texture(
        &self,
        width: u32,
        height: u32,
        bgr10a2_pixels: &[u32],
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, Box<dyn std::error::Error>> {
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::R32Uint,
                width as usize,
                height as usize,
                false,
            )
        };
        desc.setUsage(MTLTextureUsage::ShaderRead);
        let tex = self
            .device
            .newTextureWithDescriptor(&desc)
            .ok_or("Failed to allocate R32Uint texture")?;
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width: width as usize,
                height: height as usize,
                depth: 1,
            },
        };
        unsafe {
            tex.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                region,
                0,
                NonNull::new_unchecked(bgr10a2_pixels.as_ptr() as *mut c_void),
                width as usize * 4,
            );
        }
        Ok(tex)
    }

    /// Encode a Metal texture into `dst` across the provided slice list.
    /// Returns `(gpu_elapsed_us, wall_elapsed_us)`.
    fn encode_texture_slices(
        &self,
        tex: &ProtocolObject<dyn MTLTexture>,
        dst: &ProtocolObject<dyn MTLBuffer>,
        width: u32,
        slices: &[(u32, u32, u32)],
    ) -> Result<(f64, f64), Box<dyn std::error::Error>> {
        let wall_start = Instant::now();
        let cmd = self
            .queue
            .commandBuffer()
            .ok_or("Failed to create MTLCommandBuffer")?;
        let enc = cmd
            .computeCommandEncoder()
            .ok_or("Failed to create MTLComputeCommandEncoder")?;
        enc.setComputePipelineState(&self.pso_r32uint);
        unsafe {
            enc.setTexture_atIndex(Some(tex), 0);
            enc.setBuffer_offset_atIndex(Some(dst), 0, 0);
        }
        let blocks_per_row = width / BLOCK_PIXELS as u32;
        for &(row_start, row_count, block_base) in slices {
            let params = EncodeParams {
                width,
                blocks_per_row,
                row_start,
                row_count,
                block_base,
            };
            unsafe {
                enc.setBytes_length_atIndex(
                    NonNull::from(&params).cast(),
                    std::mem::size_of::<EncodeParams>(),
                    1,
                );
            }
            let grid = MTLSize {
                width: blocks_per_row as usize,
                height: row_count as usize,
                depth: 1,
            };
            let tg = MTLSize {
                width: 32,
                height: 4,
                depth: 1,
            };
            enc.dispatchThreads_threadsPerThreadgroup(grid, tg);
        }
        enc.endEncoding();
        cmd.commit();
        cmd.waitUntilCompleted();
        let wall_us = wall_start.elapsed().as_secs_f64() * 1e6;
        let gpu_us = (cmd.GPUEndTime() - cmd.GPUStartTime()) * 1e6;
        Ok((gpu_us, wall_us))
    }

    fn encode_packed_rgb10a2(
        &self,
        src_pixels: &[u32],
        width: u32,
        height: u32,
    ) -> Result<Vec<u32>, Box<dyn std::error::Error>> {
        let src_buf = self.alloc_shared_buffer(src_pixels.len() * 4)?;
        unsafe {
            let ptr = src_buf.contents().as_ptr().cast::<u32>();
            std::slice::from_raw_parts_mut(ptr, src_pixels.len()).copy_from_slice(src_pixels);
        }
        let total_blocks = (width as usize / BLOCK_PIXELS) * height as usize;
        let dst_buf = self.alloc_shared_buffer(total_blocks * BLOCK_BYTES)?;
        let cmd = self
            .queue
            .commandBuffer()
            .ok_or("Failed to create MTLCommandBuffer")?;
        let enc = cmd
            .computeCommandEncoder()
            .ok_or("Failed to create MTLComputeCommandEncoder")?;
        enc.setComputePipelineState(&self.pso_packed);
        let blocks_per_row = width / BLOCK_PIXELS as u32;
        let params = EncodeParams {
            width,
            blocks_per_row,
            row_start: 0,
            row_count: height,
            block_base: 0,
        };
        unsafe {
            enc.setBuffer_offset_atIndex(Some(&*src_buf), 0, 0);
            enc.setBuffer_offset_atIndex(Some(&*dst_buf), 0, 1);
            enc.setBytes_length_atIndex(
                NonNull::from(&params).cast(),
                std::mem::size_of::<EncodeParams>(),
                2,
            );
        }
        enc.dispatchThreads_threadsPerThreadgroup(
            MTLSize {
                width: blocks_per_row as usize,
                height: height as usize,
                depth: 1,
            },
            MTLSize {
                width: 32,
                height: 4,
                depth: 1,
            },
        );
        enc.endEncoding();
        cmd.commit();
        cmd.waitUntilCompleted();
        let words = total_blocks * BLOCK_WORDS;
        let out = unsafe {
            let ptr = dst_buf.contents().as_ptr().cast::<u32>();
            std::slice::from_raw_parts(ptr, words).to_vec()
        };
        Ok(out)
    }

    /// Zero-copy bind a live ScreenCaptureKit `l10r` CVPixelBuffer via `CVMetalTextureCache`
    /// and encode into a bounded shared `MTLBuffer` across 32 slices.
    pub fn encode_cv_pixel_buffer_l10r(
        &self,
        pixel: &CVPixelBuffer,
        dst: &ProtocolObject<dyn MTLBuffer>,
        slices: &[(u32, u32, u32)],
    ) -> Result<(f64, f64, f64), Box<dyn std::error::Error>> {
        let width = pixel.width();
        let height = pixel.height();
        let bind_start = Instant::now();
        let cv_tex = self
            .texture_cache
            .create_texture_from_image(pixel, MTLPixelFormat::R32Uint.0, width, height, 0)
            .map_err(|code| format!("CVMetalTextureCacheCreateTextureFromImage failed: {code}"))?;
        let raw_mtl = cv_tex.texture();
        if raw_mtl.is_null() {
            return Err("CVMetalTextureGetTexture returned null".into());
        }
        let bind_us = bind_start.elapsed().as_secs_f64() * 1e6;
        // Borrowed +0 pointer valid for the lifetime of `cv_tex`.
        let mtl_tex: &ProtocolObject<dyn MTLTexture> =
            unsafe { &*(raw_mtl as *const ProtocolObject<dyn MTLTexture>) };
        let (gpu_us, wall_us) = self.encode_texture_slices(mtl_tex, dst, width as u32, slices)?;
        drop(cv_tex);
        Ok((bind_us, gpu_us, wall_us))
    }
}

/// Reusable shared `MTLBuffer` slot owned by the live 12 bpp encoder pipeline.
pub struct MetalEncodeSlot(Retained<ProtocolObject<dyn MTLBuffer>>);

// Metal shared buffers are safe to hand off between submit and retire threads when
// synchronized by command buffer completion.
unsafe impl Send for MetalEncodeSlot {}

/// Immutable GPU-completed encoded frame backed directly by a shared `MTLBuffer` slot.
/// Automatically recycles the underlying `MTLBuffer` back to `free_tx` when all `Arc`
/// references (mailbox, active TX, and NACK retransmit ring) drop.
pub struct SharedMetalSlot {
    slot: Option<MetalEncodeSlot>,
    frame_bytes: usize,
    free_tx: std::sync::mpsc::SyncSender<MetalEncodeSlot>,
}

// After `cmd.waitUntilCompleted()`, the buffer contents are immutable until `Drop`
// returns the slot to the encoder pool.
unsafe impl Send for SharedMetalSlot {}
unsafe impl Sync for SharedMetalSlot {}

impl AsRef<[u8]> for SharedMetalSlot {
    fn as_ref(&self) -> &[u8] {
        let slot = self.slot.as_ref().expect("slot present until Drop");
        unsafe {
            let ptr = slot.0.contents().as_ptr().cast::<u8>();
            std::slice::from_raw_parts(ptr, self.frame_bytes)
        }
    }
}

impl Drop for SharedMetalSlot {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            let _ = self.free_tx.send(slot);
        }
    }
}

/// In-flight asynchronous Metal 12 bpp encode command buffer and its retained texture/output slot.
pub struct PendingMetalEncode {
    cmd: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
    _cv_tex: CVMetalTexture,
    slot: MetalEncodeSlot,
    frame_bytes: usize,
}

unsafe impl Send for PendingMetalEncode {}

impl PendingMetalEncode {
    /// Block until GPU encoding finishes, returning an immutable zero-copy `SharedMetalSlot`
    /// and GPU execution time in ms. Drops the command buffer and `CVMetalTexture` immediately.
    pub fn wait_completed_zero_copy(
        self,
        free_tx: std::sync::mpsc::SyncSender<MetalEncodeSlot>,
    ) -> (SharedMetalSlot, f64) {
        self.cmd.waitUntilCompleted();
        let gpu_ms = (self.cmd.GPUEndTime() - self.cmd.GPUStartTime()) * 1000.0;
        let Self {
            slot, frame_bytes, ..
        } = self;
        (
            SharedMetalSlot {
                slot: Some(slot),
                frame_bytes,
                free_tx,
            },
            gpu_ms,
        )
    }

    /// Release the command buffer and `CVMetalTexture`, returning the output slot for reuse.
    pub fn into_slot(self) -> MetalEncodeSlot {
        self.cmd.waitUntilCompleted();
        self.slot
    }
}

/// Stateful zero-copy Metal 12 bpp live encoder supporting pipelined asynchronous submission.
pub struct LiveMetalEncoder {
    encoder: MetalCodecEncoder,
    width: u32,
    height: u32,
    frame_bytes: usize,
}

// Accessed exclusively inside a Mutex on the display callback queue.
unsafe impl Send for LiveMetalEncoder {}

impl LiveMetalEncoder {
    pub fn new(
        width: u32,
        height: u32,
        frame_bytes: usize,
        slot_count: usize,
    ) -> Result<(Self, Vec<MetalEncodeSlot>), Box<dyn std::error::Error>> {
        let encoder = MetalCodecEncoder::new()?;
        let mut slots = Vec::with_capacity(slot_count);
        for _ in 0..slot_count {
            slots.push(MetalEncodeSlot(encoder.alloc_shared_buffer(frame_bytes)?));
        }
        Ok((
            Self {
                encoder,
                width,
                height,
                frame_bytes,
            },
            slots,
        ))
    }

    pub fn device_name(&self) -> &str {
        &self.encoder.device_name
    }

    /// Submit a live IOSurface-backed `l10r` `CVPixelBuffer` zero-copy to the Metal command queue
    /// without blocking on GPU completion, encoding only the specified `(row_start, row_count, block_base)` runs.
    pub fn submit_l10r_runs(
        &self,
        pixel: &CVPixelBuffer,
        slot: MetalEncodeSlot,
        runs: &[(u32, u32, u32)],
    ) -> Result<PendingMetalEncode, (String, MetalEncodeSlot)> {
        let width = pixel.width();
        let height = pixel.height();
        if self.width as usize != width || self.height as usize != height {
            return Err(("pixel dimensions changed during Metal encode".into(), slot));
        }
        let cv_tex = match self.encoder.texture_cache.create_texture_from_image(
            pixel,
            MTLPixelFormat::R32Uint.0,
            width,
            height,
            0,
        ) {
            Ok(tex) => tex,
            Err(code) => {
                return Err((
                    format!("CVMetalTextureCacheCreateTextureFromImage failed: {code}"),
                    slot,
                ));
            }
        };
        let raw_mtl = cv_tex.texture();
        if raw_mtl.is_null() {
            return Err(("CVMetalTextureGetTexture returned null".into(), slot));
        }
        let Some(cmd) = self.encoder.queue.commandBuffer() else {
            return Err(("Failed to create MTLCommandBuffer".into(), slot));
        };
        let Some(enc) = cmd.computeCommandEncoder() else {
            return Err(("Failed to create MTLComputeCommandEncoder".into(), slot));
        };
        // Borrowed +0 pointer valid for the lifetime of `cv_tex` (retained inside PendingMetalEncode).
        let mtl_tex: &ProtocolObject<dyn MTLTexture> =
            unsafe { &*(raw_mtl as *const ProtocolObject<dyn MTLTexture>) };
        enc.setComputePipelineState(&self.encoder.pso_r32uint);
        unsafe {
            enc.setTexture_atIndex(Some(mtl_tex), 0);
            enc.setBuffer_offset_atIndex(Some(&*slot.0), 0, 0);
        }
        let blocks_per_row = self.width / BLOCK_PIXELS as u32;
        for &(row_start, row_count, block_base) in runs {
            if row_count == 0 {
                continue;
            }
            let params = EncodeParams {
                width: self.width,
                blocks_per_row,
                row_start,
                row_count,
                block_base,
            };
            unsafe {
                enc.setBytes_length_atIndex(
                    NonNull::from(&params).cast(),
                    std::mem::size_of::<EncodeParams>(),
                    1,
                );
            }
            enc.dispatchThreads_threadsPerThreadgroup(
                MTLSize {
                    width: blocks_per_row as usize,
                    height: row_count as usize,
                    depth: 1,
                },
                MTLSize {
                    width: 32,
                    height: 4,
                    depth: 1,
                },
            );
        }
        enc.endEncoding();
        cmd.commit();
        Ok(PendingMetalEncode {
            cmd,
            _cv_tex: cv_tex,
            slot,
            frame_bytes: self.frame_bytes,
        })
    }
}

fn read_u32_buffer(buf: &ProtocolObject<dyn MTLBuffer>, word_count: usize) -> Vec<u32> {
    unsafe {
        let ptr = buf.contents().as_ptr().cast::<u32>();
        std::slice::from_raw_parts(ptr, word_count).to_vec()
    }
}

fn diff_words(expected: &[u32], actual: &[u32]) -> (usize, Option<serde_json::Value>) {
    let mut mismatches = 0usize;
    let mut first = None;
    for (idx, (&e, &a)) in expected.iter().zip(actual.iter()).enumerate() {
        if e != a {
            mismatches += 1;
            if first.is_none() {
                first = Some(serde_json::json!({
                    "word_index": idx,
                    "block_index": idx / 3,
                    "expected_hex": format!("0x{e:08x}"),
                    "actual_hex": format!("0x{a:08x}"),
                }));
            }
        }
    }
    (mismatches, first)
}

fn stats_us(mut values: Vec<f64>) -> serde_json::Value {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return serde_json::Value::Null;
    }
    let p = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
    serde_json::json!({
        "n": values.len(),
        "min_us": p(0.0),
        "p50_us": p(0.5),
        "p95_us": p(0.95),
        "p99_us": p(0.99),
        "max_us": p(1.0),
    })
}

pub fn run_verify() -> Result<(), Box<dyn std::error::Error>> {
    let encoder = MetalCodecEncoder::new()?;

    // 1. Golden vectors 0-bit parity: BOTH packed RGB10A2 buffer AND BGR10A2Unorm texture.
    let mut golden = vectors::golden_blocks();
    let blocks_per_row = 16u32;
    while !golden.len().is_multiple_of(blocks_per_row as usize) {
        golden.push(golden[0]);
    }
    let g_width = blocks_per_row * BLOCK_PIXELS as u32;
    let g_height = (golden.len() / blocks_per_row as usize) as u32;
    let mut g_rgb10a2 = Vec::with_capacity(golden.len() * BLOCK_PIXELS);
    let mut g_bgr10a2 = Vec::with_capacity(golden.len() * BLOCK_PIXELS);
    for blk in &golden {
        for p in blk {
            g_rgb10a2.push(p.pack_rgb10a2());
            g_bgr10a2.push(p.pack_bgr10a2());
        }
    }
    let g_cpu_encoded = encode_frame_rgb10a2(g_width, g_height, &g_rgb10a2).unwrap();
    let g_gpu_packed = encoder.encode_packed_rgb10a2(&g_rgb10a2, g_width, g_height)?;
    let (golden_packed_mismatches, golden_packed_diff) = diff_words(&g_cpu_encoded, &g_gpu_packed);

    let g_tex = encoder.upload_bgr10a2_texture(g_width, g_height, &g_bgr10a2)?;
    let g_dst = encoder.alloc_shared_buffer(golden.len() * BLOCK_BYTES)?;
    encoder.encode_texture_slices(&g_tex, &g_dst, g_width, &[(0, g_height, 0)])?;
    let g_gpu_tex = read_u32_buffer(&g_dst, g_cpu_encoded.len());
    let (golden_tex_mismatches, golden_tex_diff) = diff_words(&g_cpu_encoded, &g_gpu_tex);

    // 2. 4K (3840x2160) full-frame 0-bit parity + 3-slot bounded shared buffer timing.
    let width = 3840u32;
    let height = 2160u32;
    let frame_4k_rgb = vectors::generate_test_frame_rgb10a2(width, height);
    let frame_4k_bgr: Vec<u32> = frame_4k_rgb
        .iter()
        .map(|&w| Rgb10::unpack_rgb10a2(w).pack_bgr10a2())
        .collect();
    let cpu_4k_encoded = encode_frame_rgb10a2(width, height, &frame_4k_rgb).unwrap();

    let tex_4k = encoder.upload_bgr10a2_texture(width, height, &frame_4k_bgr)?;
    let frame_bytes = (width as usize / BLOCK_PIXELS) * height as usize * BLOCK_BYTES;
    let slots = [
        encoder.alloc_shared_buffer(frame_bytes)?,
        encoder.alloc_shared_buffer(frame_bytes)?,
        encoder.alloc_shared_buffer(frame_bytes)?,
    ];
    let slice_defs = slice_geometries(width, height, 32).unwrap();
    let slices_32: Vec<(u32, u32, u32)> = slice_defs
        .iter()
        .map(|s| (s.row_start, s.row_count, s.block_offset as u32))
        .collect();
    let single_slice = [(0u32, height, 0u32)];

    encoder.encode_texture_slices(&tex_4k, &slots[0], width, &slices_32)?;
    let gpu_4k_encoded = read_u32_buffer(&slots[0], cpu_4k_encoded.len());
    let (frame4k_mismatches, frame4k_diff) = diff_words(&cpu_4k_encoded, &gpu_4k_encoded);

    // Benchmark 4K: 20 warmup + 200 measured iterations across 3 bounded shared slots.
    let warmup = 20usize;
    let iters = 200usize;
    let mut single_gpu_us = Vec::with_capacity(iters);
    let mut single_wall_us = Vec::with_capacity(iters);
    let mut slice32_gpu_us = Vec::with_capacity(iters);
    let mut slice32_wall_us = Vec::with_capacity(iters);

    for i in 0..(warmup + iters) {
        let slot = &slots[i % slots.len()];
        let (gpu_us, wall_us) =
            encoder.encode_texture_slices(&tex_4k, slot, width, &single_slice)?;
        if i >= warmup {
            single_gpu_us.push(gpu_us);
            single_wall_us.push(wall_us);
        }
    }
    for i in 0..(warmup + iters) {
        let slot = &slots[i % slots.len()];
        let (gpu_us, wall_us) = encoder.encode_texture_slices(&tex_4k, slot, width, &slices_32)?;
        if i >= warmup {
            slice32_gpu_us.push(gpu_us);
            slice32_wall_us.push(wall_us);
        }
    }

    // Also benchmark a realistic 4K desktop/IDE frame (no 25% uniform white noise)
    // by tiling the top-left 1920x1080 IDE/AA-text quadrant across 3840x2160.
    let mut frame_4k_ide_bgr = vec![0u32; width as usize * height as usize];
    for y in 0..height as usize {
        let sy = y % 1080;
        let src_row = &frame_4k_bgr[sy * width as usize..sy * width as usize + 1920];
        let dst_row = &mut frame_4k_ide_bgr[y * width as usize..(y + 1) * width as usize];
        dst_row[..1920].copy_from_slice(src_row);
        dst_row[1920..].copy_from_slice(src_row);
    }
    let tex_4k_ide = encoder.upload_bgr10a2_texture(width, height, &frame_4k_ide_bgr)?;
    let mut ide_single_gpu_us = Vec::with_capacity(iters);
    let mut ide_slice32_gpu_us = Vec::with_capacity(iters);
    for i in 0..(warmup + iters) {
        let slot = &slots[i % slots.len()];
        let (gpu_us, _) = encoder.encode_texture_slices(&tex_4k_ide, slot, width, &single_slice)?;
        if i >= warmup {
            ide_single_gpu_us.push(gpu_us);
        }
    }
    for i in 0..(warmup + iters) {
        let slot = &slots[i % slots.len()];
        let (gpu_us, _) = encoder.encode_texture_slices(&tex_4k_ide, slot, width, &slices_32)?;
        if i >= warmup {
            ide_slice32_gpu_us.push(gpu_us);
        }
    }

    let report = serde_json::json!({
        "schema": 1,
        "codec": "Block12bppV1",
        "platform": "macos-metal-compute",
        "metal_device": encoder.device_name,
        "shared_buffer_slots": slots.len(),
        "slot_bytes": frame_bytes,
        "golden_vectors": {
            "blocks": golden.len(),
            "words": g_cpu_encoded.len(),
            "packed_buffer_mismatched_words": golden_packed_mismatches,
            "packed_buffer_first_diff": golden_packed_diff,
            "bgr10a2_texture_mismatched_words": golden_tex_mismatches,
            "bgr10a2_texture_first_diff": golden_tex_diff,
        },
        "frame_4k": {
            "width": width,
            "height": height,
            "blocks": cpu_4k_encoded.len() / BLOCK_WORDS,
            "compressed_bytes": frame_bytes,
            "mismatched_words": frame4k_mismatches,
            "first_diff": frame4k_diff,
        },
        "timing_4k_mixed_4quadrant": {
            "single_dispatch_gpu_us": stats_us(single_gpu_us),
            "single_dispatch_wall_us": stats_us(single_wall_us),
            "slices_32_gpu_us": stats_us(slice32_gpu_us),
            "slices_32_wall_us": stats_us(slice32_wall_us),
        },
        "timing_4k_ide_desktop": {
            "single_dispatch_gpu_us": stats_us(ide_single_gpu_us),
            "slices_32_gpu_us": stats_us(ide_slice32_gpu_us),
        },
    });
    println!("{}", serde_json::to_string_pretty(&report)?);

    if golden_packed_mismatches != 0 || golden_tex_mismatches != 0 || frame4k_mismatches != 0 {
        return Err("Metal encoder bit-parity verification failed".into());
    }
    Ok(())
}

/// Live ScreenCaptureKit 4K `l10r` -> `CVMetalTextureCache` zero-copy -> Metal Compute encode probe.
pub fn run_live_probe() -> Result<(), Box<dyn std::error::Error>> {
    if !super::capture::screen_access() {
        return Err("screen_capture_permission_denied".into());
    }
    let width = 3840usize;
    let height = 2160usize;
    let frame_bytes = (width / BLOCK_PIXELS) * height * BLOCK_BYTES;
    let slice_defs = slice_geometries(width as u32, height as u32, 32).unwrap();
    let slices_32: Vec<(u32, u32, u32)> = slice_defs
        .iter()
        .map(|s| (s.row_start, s.row_count, s.block_offset as u32))
        .collect();

    struct LiveState {
        encoder: MetalCodecEncoder,
        slots: [Retained<ProtocolObject<dyn MTLBuffer>>; 3],
        slices: Vec<(u32, u32, u32)>,
        slot_idx: usize,
        bind_us: Vec<f64>,
        gpu_us: Vec<f64>,
        wall_us: Vec<f64>,
        failures: u64,
        live_parity_checked: bool,
        live_parity_mismatched_words: usize,
        live_strict_decode_errors: usize,
        dirty_samples: Vec<serde_json::Value>,
    }
    // Accessed strictly under Mutex inside ScreenCaptureKit callback.
    unsafe impl Send for LiveState {}

    let encoder = MetalCodecEncoder::new()?;
    let device_name = encoder.device_name.clone();
    let slots = [
        encoder.alloc_shared_buffer(frame_bytes)?,
        encoder.alloc_shared_buffer(frame_bytes)?,
        encoder.alloc_shared_buffer(frame_bytes)?,
    ];
    let state = Arc::new(Mutex::new(LiveState {
        encoder,
        slots,
        slices: slices_32,
        slot_idx: 0,
        bind_us: Vec::with_capacity(512),
        gpu_us: Vec::with_capacity(512),
        wall_us: Vec::with_capacity(512),
        failures: 0,
        live_parity_checked: false,
        live_parity_mismatched_words: 0,
        live_strict_decode_errors: 0,
        dirty_samples: Vec::new(),
    }));

    struct LiveHandler(Arc<Mutex<LiveState>>);
    impl SCStreamOutputTrait for LiveHandler {
        fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
            if !matches!(kind, SCStreamOutputType::Screen)
                || sample.frame_status() != Some(SCFrameStatus::Complete)
            {
                return;
            }
            let Some(pixel) = sample.pixel_buffer() else {
                return;
            };
            let Ok(mut st) = self.0.lock() else {
                return;
            };
            if st.dirty_samples.len() < 5 {
                if let Some(info) = sample.frame_info() {
                    let rects: Vec<[f64; 4]> = info
                        .dirty_rects
                        .unwrap_or_default()
                        .into_iter()
                        .map(|r| [r.origin.x, r.origin.y, r.size.width, r.size.height])
                        .collect();
                    let cr = info
                        .content_rect
                        .map(|r| [r.origin.x, r.origin.y, r.size.width, r.size.height]);
                    st.dirty_samples.push(serde_json::json!({
                        "pixel_size": [pixel.width(), pixel.height()],
                        "scale_factor": info.scale_factor,
                        "content_scale": info.content_scale,
                        "content_rect": cr,
                        "dirty_rects": rects,
                    }));
                }
            }
            let idx = st.slot_idx % st.slots.len();
            st.slot_idx += 1;
            let res = {
                let LiveState {
                    encoder,
                    slots,
                    slices,
                    ..
                } = &*st;
                encoder.encode_cv_pixel_buffer_l10r(&pixel, &slots[idx], slices)
            };
            match res {
                Ok((b, g, w)) => {
                    if st.bind_us.len() < st.bind_us.capacity() {
                        st.bind_us.push(b);
                        st.gpu_us.push(g);
                        st.wall_us.push(w);
                    }
                    if !st.live_parity_checked {
                        let word_count = (3840 / BLOCK_PIXELS) * 2160 * BLOCK_WORDS;
                        let gpu_words = read_u32_buffer(&st.slots[idx], word_count);
                        let mut strict_err = 0usize;
                        for chunk in gpu_words.as_chunks::<BLOCK_WORDS>().0 {
                            if decode_block_strict(Block96 { words: *chunk }).is_err() {
                                strict_err += 1;
                            }
                        }
                        st.live_strict_decode_errors = strict_err;
                        if let Ok(guard) = pixel.lock(CVPixelBufferLockFlags::READ_ONLY) {
                            if let Some(raw) = unsafe { guard.as_slice() } {
                                let stride = pixel.bytes_per_row();
                                let mut rgb_pixels = Vec::with_capacity(3840 * 2160);
                                for y in 0..2160usize {
                                    let row = &raw[y * stride..y * stride + 3840 * 4];
                                    for px in row.as_chunks::<4>().0 {
                                        let bgr = u32::from_le_bytes(*px);
                                        rgb_pixels.push(Rgb10::unpack_bgr10a2(bgr).pack_rgb10a2());
                                    }
                                }
                                let cpu_words =
                                    encode_frame_rgb10a2(3840, 2160, &rgb_pixels).unwrap();
                                let (mismatches, _) = diff_words(&cpu_words, &gpu_words);
                                st.live_parity_mismatched_words = mismatches;
                                st.live_parity_checked = true;
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!("live CVMetalTextureCache encode error: {e}");
                    st.failures += 1;
                }
            }
        }
    }

    let content = SCShareableContent::get()?;
    let main_id = super::capture::main_display();
    let display = content
        .displays()
        .into_iter()
        .find(|d| d.display_id() == main_id)
        .ok_or("Main display not available")?;
    let filter = SCContentFilter::create()
        .with_display(&display)
        .with_excluding_windows(&[])
        .build()?;
    let config = SCStreamConfiguration::new()
        .with_width(width as u32)
        .with_height(height as u32)
        .with_pixel_format(PixelFormat::l10r)
        .with_queue_depth(3)
        .with_shows_cursor(true)
        .with_minimum_frame_interval(&CMTime::new(1, 144));

    let mut stream = SCStream::new(&filter, &config)?;
    stream.add_output_handler(LiveHandler(state.clone()), SCStreamOutputType::Screen)?;
    stream.start_capture()?;
    std::thread::sleep(Duration::from_secs(3));
    stream.stop_capture()?;

    let st = state.lock().map_err(|_| "live state lock poisoned")?;
    let report = serde_json::json!({
        "schema": 1,
        "codec": "Block12bppV1",
        "platform": "macos-screencapturekit-cvmetaltexturecache",
        "metal_device": device_name,
        "requested_format": "l10r",
        "requested_size": [width, height],
        "encoded_frames": st.bind_us.len(),
        "failures": st.failures,
        "live_parity_checked": st.live_parity_checked,
        "live_parity_mismatched_words": st.live_parity_mismatched_words,
        "live_strict_decode_errors": st.live_strict_decode_errors,
        "cvmetal_bind_us": stats_us(st.bind_us.clone()),
        "metal_encode_32slices_gpu_us": stats_us(st.gpu_us.clone()),
        "metal_encode_32slices_wall_us": stats_us(st.wall_us.clone()),
        "dirty_rect_samples": st.dirty_samples,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);

    if st.bind_us.is_empty()
        || st.failures != 0
        || !st.live_parity_checked
        || st.live_parity_mismatched_words != 0
        || st.live_strict_decode_errors != 0
    {
        return Err("Live CVMetalTextureCache zero-copy encode check failed".into());
    }
    Ok(())
}

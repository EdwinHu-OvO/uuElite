use poc_session::{Runtime, StreamProfile};
use screencapturekit::{cm::CMSampleBuffer, cv::CVPixelBuffer};
use std::{
    ffi::c_void,
    ptr,
    sync::{
        atomic::{AtomicI64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFStringRef = *const c_void;
type CFBooleanRef = *const c_void;
type CFNumberRef = *const c_void;
type CVImageBufferRef = *const c_void;
type CMSampleBufferRef = *const c_void;
type CMBlockBufferRef = *const c_void;
type VTCompressionSessionRef = *mut c_void;
type VTEncodeInfoFlags = u32;
type CMVideoCodecType = u32;

const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const MAX_INFLIGHT_FRAMES: usize = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

impl CMTime {
    const fn new(value: i64, timescale: i32) -> Self {
        Self {
            value,
            timescale,
            flags: 1, // kCMTimeFlags_Valid
            epoch: 0,
        }
    }
}

type VTCompressionOutputCallback = unsafe extern "C" fn(
    output_callback_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: OSStatus,
    info_flags: VTEncodeInfoFlags,
    sample_buffer: CMSampleBufferRef,
);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: CFBooleanRef;
    static kCFBooleanFalse: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFBooleanGetValue(boolean: CFBooleanRef) -> u8;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    static kCMTimeInvalid: CMTime;

    fn CMSampleBufferGetDataBuffer(sbuf: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMBlockBufferGetDataLength(the_buffer: CMBlockBufferRef) -> usize;
    fn CMBlockBufferGetDataPointer(
        the_buffer: CMBlockBufferRef,
        offset: usize,
        length_at_offset_out: *mut usize,
        total_length_out: *mut usize,
        data_pointer_out: *mut *mut u8,
    ) -> OSStatus;
    fn CMBlockBufferCopyDataBytes(
        the_source_buffer: CMBlockBufferRef,
        offset_to_data: usize,
        data_length: usize,
        destination: *mut c_void,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    static kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: CFStringRef;
    static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: CFStringRef;
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder: CFStringRef;

    fn VTCompressionSessionCreate(
        allocator: CFAllocatorRef,
        width: i32,
        height: i32,
        codec_type: CMVideoCodecType,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attributes: CFDictionaryRef,
        compressed_data_allocator: CFAllocatorRef,
        output_callback: Option<VTCompressionOutputCallback>,
        output_callback_ref_con: *mut c_void,
        compression_session_out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTSessionSetProperty(
        session: CFTypeRef,
        property_key: CFStringRef,
        property_value: CFTypeRef,
    ) -> OSStatus;
    fn VTSessionCopyProperty(
        session: CFTypeRef,
        property_key: CFStringRef,
        allocator: CFAllocatorRef,
        property_value_out: *mut CFTypeRef,
    ) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: CVImageBufferRef,
        presentation_timestamp: CMTime,
        duration: CMTime,
        frame_properties: CFDictionaryRef,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut VTEncodeInfoFlags,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(
        session: VTCompressionSessionRef,
        complete_until_pts: CMTime,
    ) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);
}

struct PendingProResFrame {
    _sample: CMSampleBuffer,
    sid: u32,
    at: Instant,
    submit_at: Instant,
}

struct CallbackState {
    rt: Arc<Runtime>,
    profile: StreamProfile,
    inflight: Arc<AtomicUsize>,
    scratch: Mutex<CallbackScratch>,
}

struct CallbackScratch {
    copy_buf: Vec<u8>,
    ranges: Vec<(u8, u8, usize, usize)>,
}

unsafe extern "C" fn vt_output_callback(
    output_callback_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: OSStatus,
    _info_flags: VTEncodeInfoFlags,
    sample_buffer: CMSampleBufferRef,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if output_callback_ref_con.is_null() {
            if !source_frame_ref_con.is_null() {
                unsafe {
                    drop(Box::from_raw(
                        source_frame_ref_con.cast::<PendingProResFrame>(),
                    ))
                };
            }
            return;
        }
        let ctx = unsafe { &*(output_callback_ref_con.cast::<CallbackState>()) };
        let pending = if source_frame_ref_con.is_null() {
            None
        } else {
            Some(unsafe { Box::from_raw(source_frame_ref_con.cast::<PendingProResFrame>()) })
        };
        ctx.inflight.fetch_sub(1, Ordering::AcqRel);

        let Some(job) = pending else {
            return;
        };
        if ctx.rt.quit.load(Ordering::Acquire) {
            return;
        }
        if status != 0 || sample_buffer.is_null() {
            ctx.rt
                .fail(format!("VideoToolbox ProRes callback status={status}"));
            return;
        }
        let encode_ms = job.submit_at.elapsed().as_secs_f64() * 1000.0;
        let block = unsafe { CMSampleBufferGetDataBuffer(sample_buffer) };
        if block.is_null() {
            ctx.rt
                .fail("ProRes CMSampleBufferGetDataBuffer returned null");
            return;
        }
        let total_len = unsafe { CMBlockBufferGetDataLength(block) };
        if total_len == 0 {
            return;
        }

        let mut length_at_offset: usize = 0;
        let mut total_out: usize = 0;
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let ptr_st = unsafe {
            CMBlockBufferGetDataPointer(
                block,
                0,
                &mut length_at_offset,
                &mut total_out,
                &mut data_ptr,
            )
        };

        let Ok(mut scratch_guard) = ctx.scratch.lock() else {
            return;
        };
        let scratch = &mut *scratch_guard;
        let bytes: &[u8] = if ptr_st == 0 && !data_ptr.is_null() && length_at_offset >= total_len {
            unsafe { std::slice::from_raw_parts(data_ptr, total_len) }
        } else {
            if scratch.copy_buf.len() < total_len {
                scratch.copy_buf.resize(total_len, 0);
            }
            let cp_st = unsafe {
                CMBlockBufferCopyDataBytes(
                    block,
                    0,
                    total_len,
                    scratch.copy_buf.as_mut_ptr().cast(),
                )
            };
            if cp_st != 0 {
                ctx.rt
                    .fail(format!("CMBlockBufferCopyDataBytes failed: {cp_st}"));
                return;
            }
            &scratch.copy_buf[..total_len]
        };

        ctx.rt.record_gpu_encode_ms(encode_ms);
        if let Err(err) =
            ctx.rt
                .publish_variable_frame(&ctx.profile, job.sid, job.at, bytes, &mut scratch.ranges)
        {
            ctx.rt.fail(err);
        } else {
            ctx.rt.captured.fetch_add(1, Ordering::Relaxed);
            ctx.rt.record_capture(job.at);
        }
    }));
}

/// Live hardware-accelerated VideoToolbox ProRes encoder on Apple Silicon.
pub struct LiveProResEncoder {
    session: VTCompressionSessionRef,
    callback_state: *mut CallbackState,
    inflight: Arc<AtomicUsize>,
    pts_counter: AtomicI64,
    fps_num: i32,
    width: usize,
    height: usize,
}

// Guarded by a Mutex on the ScreenCaptureKit callback queue; VideoToolbox session is drained on Drop.
unsafe impl Send for LiveProResEncoder {}

impl LiveProResEncoder {
    pub fn new(
        rt: Arc<Runtime>,
        profile: StreamProfile,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let fourcc_bytes = profile
            .codec
            .prores_fourcc()
            .ok_or("LiveProResEncoder requires a ProRes CodecMode")?;
        let codec_type = u32::from_be_bytes(fourcc_bytes);
        let width = i32::from(profile.width);
        let height = i32::from(profile.height);
        let fps_num = i32::from(profile.fps_num);

        let inflight = Arc::new(AtomicUsize::new(0));
        let callback_state = Box::into_raw(Box::new(CallbackState {
            rt,
            profile: profile.clone(),
            inflight: inflight.clone(),
            scratch: Mutex::new(CallbackScratch {
                copy_buf: Vec::new(),
                ranges: Vec::with_capacity(profile.total_packets as usize),
            }),
        }));

        unsafe {
            let keys = [
                kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder.cast(),
                kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder.cast(),
            ];
            let vals = [kCFBooleanTrue.cast(), kCFBooleanTrue.cast()];
            let spec = CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                2,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );

            let mut session: VTCompressionSessionRef = ptr::null_mut();
            let create_st = VTCompressionSessionCreate(
                ptr::null(),
                width,
                height,
                codec_type,
                spec,
                ptr::null(),
                ptr::null(),
                Some(vt_output_callback),
                callback_state.cast(),
                &mut session,
            );
            if !spec.is_null() {
                CFRelease(spec);
            }
            if create_st != 0 || session.is_null() {
                drop(Box::from_raw(callback_state));
                return Err(format!(
                    "VTCompressionSessionCreate({}) failed: status={create_st}",
                    String::from_utf8_lossy(&fourcc_bytes)
                )
                .into());
            }

            let _ = VTSessionSetProperty(
                session.cast(),
                kVTCompressionPropertyKey_RealTime,
                kCFBooleanTrue,
            );
            let _ = VTSessionSetProperty(
                session.cast(),
                kVTCompressionPropertyKey_AllowFrameReordering,
                kCFBooleanFalse,
            );
            let fps_cf = CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_SINT32_TYPE,
                (&fps_num as *const i32).cast(),
            );
            if !fps_cf.is_null() {
                let _ = VTSessionSetProperty(
                    session.cast(),
                    kVTCompressionPropertyKey_ExpectedFrameRate,
                    fps_cf,
                );
                CFRelease(fps_cf);
            }

            let prep_st = VTCompressionSessionPrepareToEncodeFrames(session);
            if prep_st != 0 {
                eprintln!("WARN VTCompressionSessionPrepareToEncodeFrames status={prep_st}");
            }

            let mut hw_ref: CFTypeRef = ptr::null();
            let hw_st = VTSessionCopyProperty(
                session.cast(),
                kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                ptr::null(),
                &mut hw_ref,
            );
            let hw_accel = if hw_st == 0 && !hw_ref.is_null() {
                let v = CFBooleanGetValue(hw_ref) != 0;
                CFRelease(hw_ref);
                v
            } else {
                false
            };

            println!(
                "prores_live_encoder_ready codec={} hw_accelerated={} profile={} max_inflight={}",
                String::from_utf8_lossy(&fourcc_bytes),
                hw_accel,
                profile.name,
                MAX_INFLIGHT_FRAMES
            );

            Ok(Self {
                session,
                callback_state,
                inflight,
                pts_counter: AtomicI64::new(0),
                fps_num,
                width: usize::from(profile.width),
                height: usize::from(profile.height),
            })
        }
    }

    /// Asynchronously submit a live ScreenCaptureKit `CVPixelBuffer` to M4 hardware ProRes.
    /// Returns `Ok(false)` if the bounded in-flight limit is reached (frame skipped).
    pub fn submit_frame(
        &self,
        pixel: &CVPixelBuffer,
        sample: CMSampleBuffer,
        sid: u32,
        at: Instant,
    ) -> Result<bool, String> {
        if pixel.width() != self.width || pixel.height() != self.height {
            return Err(format!(
                "ProRes input dimensions {}x{} != expected {}x{}",
                pixel.width(),
                pixel.height(),
                self.width,
                self.height
            ));
        }
        let prev = self.inflight.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_INFLIGHT_FRAMES {
            self.inflight.fetch_sub(1, Ordering::AcqRel);
            return Ok(false);
        }

        let pts_val = self.pts_counter.fetch_add(1, Ordering::Relaxed);
        let pts = CMTime::new(pts_val, self.fps_num);
        let dur = CMTime::new(1, self.fps_num);
        let job = Box::into_raw(Box::new(PendingProResFrame {
            _sample: sample,
            sid,
            at,
            submit_at: Instant::now(),
        }));

        let st = unsafe {
            VTCompressionSessionEncodeFrame(
                self.session,
                pixel.as_ptr().cast(),
                pts,
                dur,
                ptr::null(),
                job.cast(),
                ptr::null_mut(),
            )
        };
        if st != 0 {
            unsafe { drop(Box::from_raw(job)) };
            self.inflight.fetch_sub(1, Ordering::AcqRel);
            return Err(format!(
                "VTCompressionSessionEncodeFrame failed: status={st}"
            ));
        }
        Ok(true)
    }
}

impl Drop for LiveProResEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = VTCompressionSessionCompleteFrames(self.session, kCMTimeInvalid);
            VTCompressionSessionInvalidate(self.session);
            CFRelease(self.session.cast());
            drop(Box::from_raw(self.callback_state));
        }
    }
}

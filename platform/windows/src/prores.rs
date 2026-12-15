use std::{
    ffi::{c_char, c_int, c_void, CStr, OsStr},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
    time::Instant,
};
use windows::{
    core::{PCSTR, PCWSTR},
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{
            GetProcAddress, LoadLibraryExW, SetDllDirectoryW, LOAD_WITH_ALTERED_SEARCH_PATH,
        },
    },
};

type AvcodecVersionFn = unsafe extern "C" fn() -> u32;
type AvcodecFindDecoderByNameFn = unsafe extern "C" fn(*const c_char) -> *const c_void;
type AvcodecAllocContext3Fn = unsafe extern "C" fn(*const c_void) -> *mut c_void;
type AvcodecFreeContextFn = unsafe extern "C" fn(*mut *mut c_void);
type AvcodecOpen2Fn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) -> c_int;
type AvcodecSendPacketFn = unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int;
type AvcodecReceiveFrameFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type AvPacketAllocFn = unsafe extern "C" fn() -> *mut c_void;
type AvPacketFreeFn = unsafe extern "C" fn(*mut *mut c_void);
type AvNewPacketFn = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type AvPacketUnrefFn = unsafe extern "C" fn(*mut c_void);

type AvFrameAllocFn = unsafe extern "C" fn() -> *mut c_void;
type AvFrameFreeFn = unsafe extern "C" fn(*mut *mut c_void);
type AvFrameUnrefFn = unsafe extern "C" fn(*mut c_void);
type AvOptSetIntFn = unsafe extern "C" fn(*mut c_void, *const c_char, i64, c_int) -> c_int;
type AvOptSetFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int) -> c_int;
type AvGetPixFmtNameFn = unsafe extern "C" fn(c_int) -> *const c_char;
type AvLogSetLevelFn = unsafe extern "C" fn(c_int);

struct FfmpegApi {
    _avc_mod: HMODULE,
    _avu_mod: HMODULE,
    avcodec_version: AvcodecVersionFn,
    avcodec_find_decoder_by_name: AvcodecFindDecoderByNameFn,
    avcodec_alloc_context3: AvcodecAllocContext3Fn,
    avcodec_free_context: AvcodecFreeContextFn,
    avcodec_open2: AvcodecOpen2Fn,
    avcodec_send_packet: AvcodecSendPacketFn,
    avcodec_receive_frame: AvcodecReceiveFrameFn,
    av_packet_alloc: AvPacketAllocFn,
    av_packet_free: AvPacketFreeFn,
    av_new_packet: AvNewPacketFn,
    av_packet_unref: AvPacketUnrefFn,
    av_frame_alloc: AvFrameAllocFn,
    av_frame_free: AvFrameFreeFn,
    av_frame_unref: AvFrameUnrefFn,
    av_opt_set_int: AvOptSetIntFn,
    av_opt_set: AvOptSetFn,
    av_get_pix_fmt_name: AvGetPixFmtNameFn,
    av_log_set_level: AvLogSetLevelFn,
    backend_label: String,
}

impl Drop for FfmpegApi {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self._avc_mod);
            let _ = FreeLibrary(self._avu_mod);
        }
    }
}

fn wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

unsafe fn load_sym<T: Copy>(module: HMODULE, name: &'static [u8]) -> Result<T, String> {
    let proc = unsafe { GetProcAddress(module, PCSTR(name.as_ptr())) };
    let Some(f) = proc else {
        let label = CStr::from_bytes_with_nul(name)
            .map(|c| c.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(format!("missing FFmpeg symbol {label}"));
    };
    Ok(unsafe { std::mem::transmute_copy(&f) })
}

fn try_load_pair(dir: &Path, avc_dll: &str, avu_dll: &str) -> Result<FfmpegApi, String> {
    let avc_path = dir.join(avc_dll);
    let avu_path = dir.join(avu_dll);
    if !avc_path.exists() || !avu_path.exists() {
        return Err(format!(
            "DLL pair missing in {} ({avc_dll}, {avu_dll})",
            dir.display()
        ));
    }
    unsafe {
        let dir_w = wide_null(dir.as_os_str());
        let _ = SetDllDirectoryW(PCWSTR(dir_w.as_ptr()));
        let avu_w = wide_null(avu_path.as_os_str());
        let avu_mod = LoadLibraryExW(PCWSTR(avu_w.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH)
            .map_err(|e| format!("LoadLibraryExW({}) failed: {e}", avu_path.display()))?;
        let avc_w = wide_null(avc_path.as_os_str());
        let avc_mod =
            match LoadLibraryExW(PCWSTR(avc_w.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH) {
                Ok(m) => m,
                Err(e) => {
                    let _ = FreeLibrary(avu_mod);
                    return Err(format!(
                        "LoadLibraryExW({}) failed: {e}",
                        avc_path.display()
                    ));
                }
            };

        let avcodec_version: AvcodecVersionFn = load_sym(avc_mod, b"avcodec_version\0")?;
        let ver = avcodec_version();
        let backend_label = format!(
            "{} ({}.{}.{})",
            avc_dll,
            ver >> 16,
            (ver >> 8) & 0xFF,
            ver & 0xFF
        );

        Ok(FfmpegApi {
            _avc_mod: avc_mod,
            _avu_mod: avu_mod,
            avcodec_version,
            avcodec_find_decoder_by_name: load_sym(avc_mod, b"avcodec_find_decoder_by_name\0")?,
            avcodec_alloc_context3: load_sym(avc_mod, b"avcodec_alloc_context3\0")?,
            avcodec_free_context: load_sym(avc_mod, b"avcodec_free_context\0")?,
            avcodec_open2: load_sym(avc_mod, b"avcodec_open2\0")?,
            avcodec_send_packet: load_sym(avc_mod, b"avcodec_send_packet\0")?,
            avcodec_receive_frame: load_sym(avc_mod, b"avcodec_receive_frame\0")?,
            av_packet_alloc: load_sym(avc_mod, b"av_packet_alloc\0")?,
            av_packet_free: load_sym(avc_mod, b"av_packet_free\0")?,
            av_new_packet: load_sym(avc_mod, b"av_new_packet\0")?,
            av_packet_unref: load_sym(avc_mod, b"av_packet_unref\0")?,
            av_frame_alloc: load_sym(avu_mod, b"av_frame_alloc\0")?,
            av_frame_free: load_sym(avu_mod, b"av_frame_free\0")?,
            av_frame_unref: load_sym(avu_mod, b"av_frame_unref\0")?,
            av_opt_set_int: load_sym(avu_mod, b"av_opt_set_int\0")?,
            av_opt_set: load_sym(avu_mod, b"av_opt_set\0")?,
            av_get_pix_fmt_name: load_sym(avu_mod, b"av_get_pix_fmt_name\0")?,
            av_log_set_level: load_sym(avu_mod, b"av_log_set_level\0")?,
            backend_label,
        })
    }
}

fn load_ffmpeg_api() -> Result<FfmpegApi, String> {
    let mut candidates: Vec<(PathBuf, &'static str, &'static str)> = Vec::new();
    if let Ok(custom) = std::env::var("UUELITE_FFMPEG_DIR") {
        let dir = PathBuf::from(custom);
        candidates.push((dir.clone(), "avcodec-62.dll", "avutil-60.dll"));
        candidates.push((dir.clone(), "avcodec-lav-62.dll", "avutil-lav-60.dll"));
        candidates.push((dir.clone(), "avcodec-61.dll", "avutil-59.dll"));
    }
    candidates.push((
        PathBuf::from(r"C:\Program Files (x86)\LAV Filters\x64"),
        "avcodec-lav-62.dll",
        "avutil-lav-60.dll",
    ));
    candidates.push((
        PathBuf::from(r"C:\Program Files\AMD\CNext\CNext"),
        "avcodec-61.dll",
        "avutil-59.dll",
    ));

    let mut last_err = String::from("no FFmpeg candidate directories");
    for (dir, avc, avu) in candidates {
        match try_load_pair(&dir, avc, avu) {
            Ok(api) => return Ok(api),
            Err(e) => last_err = e,
        }
    }
    Err(format!("Failed to load FFmpeg libavcodec DLL: {last_err}"))
}

#[derive(Debug, Clone, Copy)]
pub struct DecodedYuvLayout {
    pub soft_decode_ms: f64,
    pub is_444: bool,
    pub u_word_offset: u32,
    pub v_word_offset: u32,
}

pub struct ProResSoftDecoder {
    api: FfmpegApi,
    ctx: *mut c_void,
    pkt: *mut c_void,
    frame: *mut c_void,
    threads: i64,
}

impl ProResSoftDecoder {
    pub fn new(default_threads: i64) -> Result<Self, String> {
        let api = load_ffmpeg_api()?;
        let threads = std::env::var("UUELITE_PRORES_THREADS")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(default_threads)
            .clamp(1, 32);

        unsafe {
            (api.av_log_set_level)(16); // AV_LOG_ERROR
            let codec = (api.avcodec_find_decoder_by_name)(c"prores".as_ptr());
            if codec.is_null() {
                return Err(format!(
                    "FFmpeg {} does not include 'prores' decoder",
                    api.backend_label
                ));
            }
            let ctx = (api.avcodec_alloc_context3)(codec);
            if ctx.is_null() {
                return Err("avcodec_alloc_context3 returned null".into());
            }
            let _ = (api.av_opt_set_int)(ctx, c"threads".as_ptr(), threads, 0);
            let _ = (api.av_opt_set)(ctx, c"thread_type".as_ptr(), c"slice".as_ptr(), 0);
            let rc = (api.avcodec_open2)(ctx, codec, ptr::null_mut());
            if rc < 0 {
                let mut ctx_p = ctx;
                (api.avcodec_free_context)(&mut ctx_p);
                return Err(format!("avcodec_open2 failed: {rc}"));
            }
            let pkt = (api.av_packet_alloc)();
            let frame = (api.av_frame_alloc)();
            if pkt.is_null() || frame.is_null() {
                if !pkt.is_null() {
                    let mut p = pkt;
                    (api.av_packet_free)(&mut p);
                }
                if !frame.is_null() {
                    let mut f = frame;
                    (api.av_frame_free)(&mut f);
                }
                let mut ctx_p = ctx;
                (api.avcodec_free_context)(&mut ctx_p);
                return Err("av_packet_alloc / av_frame_alloc failed".into());
            }
            let _ = (api.avcodec_version)();
            println!(
                "prores_soft_decoder_ready backend=\"{}\" threads={threads} thread_type=slice",
                api.backend_label
            );
            Ok(Self {
                api,
                ctx,
                pkt,
                frame,
                threads,
            })
        }
    }

    pub fn backend_label(&self) -> &str {
        &self.api.backend_label
    }

    pub fn threads(&self) -> i64 {
        self.threads
    }

    /// Software-decode one ProRes bitstream frame and copy Y/U/V 10-bit planes into `dst_upload`.
    pub fn decode_into_upload(
        &mut self,
        bitstream: &[u8],
        dst_upload: &mut [u8],
        expected_w: u32,
        expected_h: u32,
    ) -> Result<DecodedYuvLayout, String> {
        let len_i32 =
            c_int::try_from(bitstream.len()).map_err(|_| "bitstream too large for AVPacket")?;
        unsafe {
            (self.api.av_packet_unref)(self.pkt);
            let rc = (self.api.av_new_packet)(self.pkt, len_i32);
            if rc < 0 {
                return Err(format!("av_new_packet failed: {rc}"));
            }
            // FFmpeg 5/6/7/8 x64 AVPacket layout: buf(8), pts(8), dts(8), data(8), size(4)
            let pkt_words = self.pkt.cast::<u64>();
            let pkt_data = *pkt_words.add(3) as *mut u8;
            if pkt_data.is_null() {
                return Err("AVPacket.data is null".into());
            }
            ptr::copy_nonoverlapping(bitstream.as_ptr(), pkt_data, bitstream.len());

            let t0 = Instant::now();
            let rs = (self.api.avcodec_send_packet)(self.ctx, self.pkt);
            if rs < 0 {
                return Err(format!("avcodec_send_packet failed: {rs}"));
            }
            let rr = (self.api.avcodec_receive_frame)(self.ctx, self.frame);
            let soft_decode_ms = t0.elapsed().as_secs_f64() * 1000.0;
            if rr < 0 {
                return Err(format!("avcodec_receive_frame failed: {rr}"));
            }

            // FFmpeg 5/6/7/8 x64 AVFrame layout:
            // offset 0:   uint8_t *data[8] (64 bytes)
            // offset 64:  int linesize[8]  (32 bytes)
            // offset 96:  uint8_t **extended_data (8 bytes)
            // offset 104: int width, height, nb_samples, format
            let data_ptrs = self.frame.cast::<*const u8>();
            let linesizes = self.frame.cast::<u8>().add(64).cast::<i32>();
            let header_ints = self.frame.cast::<u8>().add(104).cast::<i32>();
            let dec_w = *header_ints.add(0) as u32;
            let dec_h = *header_ints.add(1) as u32;
            let pix_fmt = *header_ints.add(3);

            if dec_w != expected_w || dec_h != expected_h {
                (self.api.av_frame_unref)(self.frame);
                return Err(format!(
                    "decoded dimensions {dec_w}x{dec_h} != expected {expected_w}x{expected_h}"
                ));
            }
            let fmt_ptr = (self.api.av_get_pix_fmt_name)(pix_fmt);
            let fmt_name = if fmt_ptr.is_null() {
                ""
            } else {
                CStr::from_ptr(fmt_ptr).to_str().unwrap_or("")
            };
            let is_444 = match fmt_name {
                "yuv422p10le" => false,
                "yuv444p10le" | "yuva444p10le" => true,
                other => {
                    (self.api.av_frame_unref)(self.frame);
                    return Err(format!("unsupported ProRes output pixel format '{other}'"));
                }
            };

            let w = expected_w as usize;
            let h = expected_h as usize;
            let y_row_bytes = w * 2;
            let c_row_bytes = if is_444 { w * 2 } else { w };
            let y_plane_bytes = y_row_bytes * h;
            let c_plane_bytes = c_row_bytes * h;
            let total_bytes = y_plane_bytes + c_plane_bytes * 2;
            if dst_upload.len() < total_bytes {
                (self.api.av_frame_unref)(self.frame);
                return Err(format!(
                    "upload buffer {} < required YUV bytes {total_bytes}",
                    dst_upload.len()
                ));
            }

            let y_src = *data_ptrs.add(0);
            let u_src = *data_ptrs.add(1);
            let v_src = *data_ptrs.add(2);
            let y_ls = *linesizes.add(0) as usize;
            let u_ls = *linesizes.add(1) as usize;
            let v_ls = *linesizes.add(2) as usize;

            copy_plane(
                y_src,
                y_ls,
                &mut dst_upload[..y_plane_bytes],
                y_row_bytes,
                h,
            );
            copy_plane(
                u_src,
                u_ls,
                &mut dst_upload[y_plane_bytes..y_plane_bytes + c_plane_bytes],
                c_row_bytes,
                h,
            );
            copy_plane(
                v_src,
                v_ls,
                &mut dst_upload[y_plane_bytes + c_plane_bytes..total_bytes],
                c_row_bytes,
                h,
            );

            (self.api.av_frame_unref)(self.frame);

            Ok(DecodedYuvLayout {
                soft_decode_ms,
                is_444,
                u_word_offset: (y_plane_bytes / 4) as u32,
                v_word_offset: ((y_plane_bytes + c_plane_bytes) / 4) as u32,
            })
        }
    }
}

unsafe fn copy_plane(
    src: *const u8,
    src_stride: usize,
    dst: &mut [u8],
    row_bytes: usize,
    height: usize,
) {
    unsafe {
        if src_stride == row_bytes {
            ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), row_bytes * height);
        } else {
            for y in 0..height {
                ptr::copy_nonoverlapping(
                    src.add(y * src_stride),
                    dst.as_mut_ptr().add(y * row_bytes),
                    row_bytes,
                );
            }
        }
    }
}

impl Drop for ProResSoftDecoder {
    fn drop(&mut self) {
        unsafe {
            if !self.frame.is_null() {
                (self.api.av_frame_free)(&mut self.frame);
            }
            if !self.pkt.is_null() {
                (self.api.av_packet_free)(&mut self.pkt);
            }
            if !self.ctx.is_null() {
                (self.api.avcodec_free_context)(&mut self.ctx);
            }
        }
    }
}

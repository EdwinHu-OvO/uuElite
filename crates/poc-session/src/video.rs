//! Shared display limits, selectable profiles and session-bound profile requests.
use super::{Runtime, StreamProfile, MAX_PAYLOAD};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use stream_codec::{BLOCK_BYTES, BLOCK_PIXELS};
pub use stream_protocol::display::{DisplayInfo, Size, VideoTarget};
use stream_protocol::MAX_SLICE_PACKETS;

const SLICES: u8 = 32;

fn supported(size: Size) -> bool {
    if !size.valid() || !usize::from(size.width).is_multiple_of(BLOCK_PIXELS) {
        return false;
    }
    let rows = usize::from(size.height).div_ceil(usize::from(SLICES));
    rows * (usize::from(size.width) / BLOCK_PIXELS) * BLOCK_BYTES
        <= MAX_PAYLOAD * usize::from(MAX_SLICE_PACKETS)
}

pub fn resolutions(display: DisplayInfo) -> Vec<Size> {
    let max = display.native.unwrap_or(display.desktop);
    if !max.valid() {
        return vec![];
    }
    let edge = u32::from(max.width.max(max.height));
    let mut sizes = Vec::new();
    let mut add = |mut size: Size| {
        size.width -= size.width % BLOCK_PIXELS as u16;
        if size.width <= max.width
            && size.height <= max.height
            && supported(size)
            && !sizes.contains(&size)
        {
            sizes.push(size);
        }
    };
    for length in [1280u32, 1920, 2560, 3200, 3840] {
        if length < edge {
            let scale = |v| ((u32::from(v) * length + edge / 2) / edge) as u16;
            add(Size {
                width: scale(max.width),
                height: scale(max.height),
            });
        }
    }
    add(display.desktop);
    add(max);
    sizes.sort_unstable_by_key(|s| s.pixels());
    sizes
}

impl StreamProfile {
    pub fn target(&self) -> VideoTarget {
        VideoTarget {
            size: Size {
                width: self.width,
                height: self.height,
            },
            fps: self.fps_num,
        }
    }

    pub fn for_target(target: VideoTarget) -> Option<Self> {
        let VideoTarget { size, fps } = target;
        if !supported(size) || !VideoTarget::RATES.contains(&fps) {
            return None;
        }
        // These geometries are already on the wire. Keep their original slice
        // counts, pacing and deadlines for compatibility with existing receivers.
        Some(match (size.width, size.height, fps) {
            (1920, 1080, 60) => Self::p4_1080p60_12bpp(),
            (2560, 1440, 120) => Self::p4_1440p120_12bpp(),
            (3840, 2160, 60) => Self::p4_4k60_12bpp(),
            (3840, 2160, 120) => Self::p4_4k120_12bpp(),
            (3840, 2160, 144) => Self::p4_4k144_12bpp(),
            (w, h, f) => Self::codec_12bpp(
                &format!("{w}x{h}@{f}-12bpp"),
                w,
                h,
                f,
                SLICES,
                2050,
                1000u64
                    .div_ceil(u64::from(f))
                    .max(10)
                    .max((u64::from(size.pixels()) * 3).div_ceil(4_100_000) + 4),
            ),
        })
    }

    pub fn default_for_display(display: DisplayInfo) -> Option<Self> {
        let size = resolutions(display)
            .into_iter()
            .rev()
            .find(|s| s.width.max(s.height) <= 3840)?;
        Self::for_target(VideoTarget { size, fps: 144 })
    }
}

#[derive(Default)]
pub(super) struct VideoSettings {
    local: Option<DisplayInfo>,
    remote: Option<DisplayInfo>,
    pub(super) pending: Option<(VideoTarget, Instant)>,
}

impl Runtime {
    pub fn set_local_display(&self, display: DisplayInfo) {
        let mut s = self.status.lock().unwrap();
        s.video.local = Some(display);
        self.video_revision.fetch_add(1, Ordering::Release);
    }

    pub(super) fn local_display(&self) -> Option<DisplayInfo> {
        self.status.lock().unwrap().video.local
    }

    pub(super) fn set_peer_display(&self, display: DisplayInfo) {
        let mut s = self.status.lock().unwrap();
        if s.video.remote != Some(display) {
            s.video.remote = Some(display);
            self.video_revision.fetch_add(1, Ordering::Release);
        }
    }

    pub(super) fn clear_peer_display(&self) {
        let mut s = self.status.lock().unwrap();
        if s.video.remote.take().is_some() {
            s.video.pending = None;
            self.video_revision.fetch_add(1, Ordering::Release);
        }
    }

    pub fn video_selection(&self) -> Option<(DisplayInfo, VideoTarget, bool)> {
        let s = self.status.lock().unwrap();
        let display = s.video.local.or(s.video.remote)?;
        let target = s
            .video
            .pending
            .map_or_else(|| s.active_profile.0.target(), |p| p.0);
        Some((
            display,
            target,
            s.video.pending.is_some() && self.enabled.load(Ordering::Acquire),
        ))
    }

    pub fn request_video(&self, target: VideoTarget) -> bool {
        let mut s = self.status.lock().unwrap();
        let Some(display) = s.video.local.or(s.video.remote) else {
            return false;
        };
        let local = s.video.local.is_some();
        if (!local && self.active_session().is_none())
            || !resolutions(display).contains(&target.size)
            || !VideoTarget::RATES.contains(&target.fps)
        {
            return false;
        }
        let current = s.active_profile.0.target();
        if s.video.pending.map_or(current, |p| p.0) == target {
            return true;
        }
        s.video.pending = (current != target).then(|| (target, Instant::now()));
        drop(s);
        self.video_revision.fetch_add(1, Ordering::Release);
        if local {
            self.reconnect.fetch_add(1, Ordering::Release);
            self.notify_waiters();
        }
        true
    }

    /// Called only by the sending network thread between session IDs.
    pub(super) fn take_local_request(&self) -> Option<StreamProfile> {
        let mut s = self.status.lock().unwrap();
        s.video.local?;
        let (target, _) = s.video.pending.take()?;
        let profile = StreamProfile::for_target(target)?;
        s.active_profile.0 = profile.clone();
        drop(s);
        self.reset_profile_buffers();
        Some(profile)
    }

    pub(super) fn peer_request(&self) -> Option<VideoTarget> {
        let mut s = self.status.lock().unwrap();
        s.video.remote?;
        let (target, since) = s.video.pending?;
        if since.elapsed() < Duration::from_secs(3) {
            return Some(target);
        }
        s.video.pending = None;
        s.last_error = "切换视频档位超时，请重试".into();
        self.video_revision.fetch_add(1, Ordering::Release);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{receiver, sender, Sockets};
    use std::{net::UdpSocket, thread};

    const DESKTOP: Size = Size {
        width: 4608,
        height: 2592,
    };
    const NATIVE: Size = Size {
        width: 5120,
        height: 2880,
    };
    const DISPLAY: DisplayInfo = DisplayInfo {
        desktop: DESKTOP,
        native: Some(NATIVE),
    };

    #[test]
    fn display_presets_roundtrip_and_fit_slice_masks() {
        let sizes = resolutions(DISPLAY);
        assert_eq!(
            sizes.iter().map(|s| s.width).collect::<Vec<_>>(),
            [1280, 1920, 2560, 3200, 3840, 4608, 5120]
        );
        assert_eq!(
            StreamProfile::default_for_display(DISPLAY).unwrap(),
            StreamProfile::p4_4k144_12bpp()
        );
        for size in sizes {
            for fps in VideoTarget::RATES {
                let profile = StreamProfile::for_target(VideoTarget { size, fps }).unwrap();
                let mut hello = profile.to_hello();
                assert_eq!(StreamProfile::from_hello(hello).as_ref(), Some(&profile));
                assert_eq!(
                    profile.bytes_for_slice_mask(profile.full_slice_mask()),
                    profile.frame_bytes
                );
                assert_eq!(
                    profile.packets_for_slice_mask(profile.full_slice_mask()),
                    profile.total_packets
                );
                assert!(profile.packets_per_slice <= MAX_SLICE_PACKETS);
                hello.slice_height += 1;
                assert!(StreamProfile::from_hello(hello).is_none());
            }
        }
        let profile = StreamProfile::for_target(VideoTarget {
            size: NATIVE,
            fps: 90,
        })
        .unwrap();
        assert_eq!(
            (profile.frame_bytes, profile.packets_per_slice),
            (22_118_400, 44)
        );
    }

    #[test]
    fn display_limits_and_idle_changes() {
        let small = Size {
            width: 2560,
            height: 1664,
        };
        let display = DisplayInfo {
            desktop: small,
            native: None,
        };
        let sizes = resolutions(display);
        assert_eq!(sizes.last(), Some(&small));
        assert_eq!(
            sizes[0],
            Size {
                width: 1280,
                height: 832
            }
        );
        let default = StreamProfile::default_for_display(display).unwrap();
        assert_eq!(default.target().size, small);
        let rt = Runtime::new_with_profile(false, default);
        rt.set_local_display(display);
        assert!(!rt.request_video(VideoTarget {
            size: NATIVE,
            fps: 90
        }));
        assert!(!rt.request_video(VideoTarget {
            size: small,
            fps: 0
        }));
        let target = VideoTarget {
            size: sizes[0],
            fps: 120,
        };
        assert!(rt.request_video(target));
        assert!(rt.request_video(target));
        assert_eq!(rt.reconnect.load(Ordering::Acquire), 1);
        assert_eq!(rt.video_selection(), Some((display, target, false)));
        assert_eq!(rt.take_local_request().unwrap().target(), target);
        assert_eq!(rt.active_session(), None);
        for (width, height) in [(0, 0), (1921, 1080), (7680, 4320), (65535, 65535)] {
            assert!(StreamProfile::for_target(VideoTarget {
                size: Size { width, height },
                fps: 60
            })
            .is_none());
        }
    }

    fn sockets() -> (UdpSocket, UdpSocket) {
        let a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        a.connect(b.local_addr().unwrap()).unwrap();
        b.connect(a.local_addr().unwrap()).unwrap();
        (a, b)
    }

    #[test]
    fn loopback_negotiates_both_directions_and_changes_session() {
        let (tx_control, rx_control) = sockets();
        let (tx_video, rx_video) = sockets();
        let tx = Runtime::new_with_profile(true, StreamProfile::p4_1080p60_12bpp());
        tx.set_local_display(DISPLAY);
        let rx = Runtime::new(true);
        let t = tx.clone();
        let r = rx.clone();
        let sender_worker = thread::spawn(move || {
            sender(
                t,
                Sockets {
                    control: tx_control,
                    video: tx_video,
                },
            )
        });
        let receiver_worker = thread::spawn(move || {
            receiver(
                r,
                Sockets {
                    control: rx_control,
                    video: rx_video,
                },
                0,
            )
        });
        let wait = |target: VideoTarget| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(5) {
                if tx.active_session().is_some()
                    && tx.active_session() == rx.active_session()
                    && tx.active_profile().target() == target
                    && rx.active_profile().target() == target
                    && rx.video_selection() == Some((DISPLAY, target, false))
                {
                    return tx.active_session();
                }
                thread::sleep(Duration::from_millis(10));
            }
            None
        };
        let first = wait(StreamProfile::p4_1080p60_12bpp().target());
        let target = VideoTarget {
            size: NATIVE,
            fps: 90,
        };
        let second = rx.request_video(target).then(|| wait(target)).flatten();
        let target = VideoTarget {
            size: DESKTOP,
            fps: 120,
        };
        let third = tx.request_video(target).then(|| wait(target)).flatten();
        tx.request_quit();
        rx.request_quit();
        sender_worker.join().unwrap().unwrap();
        receiver_worker.join().unwrap().unwrap();
        assert!(
            first.is_some() && second.is_some() && third.is_some(),
            "{first:?} -> {second:?} -> {third:?}"
        );
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert_eq!(rx.video_selection(), None);
    }
}

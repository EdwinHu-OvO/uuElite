//! One network worker owns the transport from opening through cleanup.
use super::{Runtime, StreamProfile};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Bridge,
    UsbNcm,
}

#[must_use]
pub struct TransportGuard<'a> {
    runtime: &'a Runtime,
    pub started_from_ui: bool,
}

impl Drop for TransportGuard<'_> {
    fn drop(&mut self) {
        let rt = self.runtime;
        let mut status = rt.status.lock().unwrap();
        status.transport_open = false;
        status.link_detail.clear();
        drop(status);
        rt.video_revision.fetch_add(1, Ordering::Release);
        rt.notify_waiters();
    }
}

impl Runtime {
    pub fn is_usb(&self) -> bool {
        self.usb_ncm.load(Ordering::Acquire)
    }

    pub fn transport_open(&self) -> bool {
        self.status.lock().unwrap().transport_open
    }

    pub fn link_detail(&self) -> String {
        self.status.lock().unwrap().link_detail.clone()
    }

    pub fn set_link_detail(&self, detail: impl Into<String>) {
        self.status.lock().unwrap().link_detail = detail.into();
        self.video_revision.fetch_add(1, Ordering::Release);
    }

    pub fn select_transport(&self, choice: Transport) -> bool {
        let mut status = self.status.lock().unwrap();
        if status.transport_open || self.enabled.load(Ordering::Acquire) {
            return false;
        }
        let usb = choice == Transport::UsbNcm;
        if self.is_usb() == usb {
            return true;
        }
        // Restore the previous video profile when returning to a transport.
        let next = status
            .alternate_profile
            .take()
            .unwrap_or_else(StreamProfile::p4_4k60_12bpp);
        let old = std::mem::replace(&mut status.active_profile.0, next);
        status.alternate_profile = Some(old);
        status.video.pending = None;
        status.state = "Stopped".into();
        status.last_error.clear();
        status.link_detail.clear();
        self.usb_ncm.store(usb, Ordering::Release);
        drop(status);
        self.reset_profile_buffers();
        self.notify_waiters();
        true
    }

    /// Standalone UDP tests keep their own sockets across pauses. Desktop clients
    /// acquire this guard so their send/receive loops return on Stop instead.
    pub fn begin_transport(&self) -> Option<TransportGuard<'_>> {
        let mut status = self.status.lock().unwrap();
        if status.transport_open
            || !self.enabled.load(Ordering::Acquire)
            || self.quit.load(Ordering::Acquire)
        {
            return None;
        }
        status.transport_open = true;
        Some(TransportGuard {
            runtime: self,
            started_from_ui: std::mem::take(&mut status.user_start),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_is_locked_through_stop_and_restores_profile_and_side_channels() {
        let bridge = StreamProfile::p4_4k144_12bpp();
        let rt = Runtime::new_with_profile(false, bridge.clone());
        assert!(!rt.is_usb());
        assert!(rt.begin_transport().is_none());
        assert!(rt.select_transport(Transport::UsbNcm));
        assert_eq!(rt.active_profile(), StreamProfile::p4_4k60_12bpp());
        rt.set_enabled(true);
        let handle = rt.begin_transport().unwrap();
        assert!(rt.begin_transport().is_none());
        assert!(!rt.select_transport(Transport::Bridge));
        rt.session.store(1, Ordering::Release);
        rt.connected.store(true, Ordering::Release);
        assert!(rt.input_session().is_none());
        assert!(rt.audio_session().is_none());
        rt.set_enabled(false);
        assert!(!rt.select_transport(Transport::Bridge));
        rt.set_enabled(true);
        assert!(!rt.enabled.load(Ordering::Acquire));
        rt.clear();
        drop(handle);
        assert!(rt.select_transport(Transport::Bridge));
        assert_eq!(rt.active_profile(), bridge);
        rt.set_enabled(true);
        rt.session.store(2, Ordering::Release);
        rt.connected.store(true, Ordering::Release);
        assert_eq!(rt.input_session(), Some(2));
        assert_eq!(rt.audio_session().unwrap().0, 2);
    }
}

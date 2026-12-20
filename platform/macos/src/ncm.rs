//! Device-side NCM. The kernel owns the USB function; BPF carries Ethernet frames.
use poc_session::{ncm, ControlTransport, PacketSlice, Runtime, VideoTransport};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    fs::File,
    io::{self, Write},
    os::fd::BorrowedFd,
    process::Command,
    ptr,
    sync::Arc,
    time::Instant,
};

#[repr(C)]
struct Program {
    len: u32,
    insns: *mut c_void,
}
#[repr(C)]
struct Header {
    timestamp: libc::timeval,
    captured: u32,
    original: u32,
}
type Handle = *mut c_void;
#[link(name = "pcap")]
extern "C" {
    fn pcap_create(name: *const c_char, error: *mut c_char) -> Handle;
    fn pcap_set_snaplen(p: Handle, n: i32) -> i32;
    fn pcap_set_immediate_mode(p: Handle, enable: i32) -> i32;
    fn pcap_activate(p: Handle) -> i32;
    fn pcap_datalink(p: Handle) -> i32;
    fn pcap_setnonblock(p: Handle, enable: i32, error: *mut c_char) -> i32;
    fn pcap_compile(
        p: Handle,
        prog: *mut Program,
        filter: *const c_char,
        optimise: i32,
        mask: u32,
    ) -> i32;
    fn pcap_setfilter(p: Handle, prog: *mut Program) -> i32;
    fn pcap_freecode(prog: *mut Program);
    fn pcap_geterr(p: Handle) -> *const c_char;
    fn pcap_fileno(p: Handle) -> i32;
    fn pcap_next_ex(p: Handle, hdr: *mut *mut Header, buf: *mut *const u8) -> i32;
    fn pcap_close(p: Handle);
}

struct Capture(Handle);
impl Drop for Capture {
    fn drop(&mut self) {
        unsafe { pcap_close(self.0) }
    }
}

impl Capture {
    fn error(&self) -> io::Error {
        io::Error::other(
            unsafe { CStr::from_ptr(pcap_geterr(self.0)) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    fn open(name: &str) -> io::Result<(Self, File)> {
        let device = CString::new(name)?;
        let mut error = [0 as c_char; 256];
        // libpcap owns the BPF descriptor. Duplicate it only after installing
        // the reverse-control filter, otherwise every outbound packet is captured.
        unsafe {
            let p = pcap_create(device.as_ptr(), error.as_mut_ptr());
            if p.is_null() {
                return Err(io::Error::other(
                    CStr::from_ptr(error.as_ptr())
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
            let cap = Self(p);
            if pcap_set_snaplen(p, 256) < 0
                || pcap_set_immediate_mode(p, 1) < 0
                || pcap_activate(p) < 0
                || pcap_datalink(p) != 1
                || pcap_setnonblock(p, 1, error.as_mut_ptr()) < 0
            {
                return Err(cap.error());
            }
            let mut prog = Program {
                len: 0,
                insns: ptr::null_mut(),
            };
            if pcap_compile(
                p,
                &mut prog,
                c"ether proto 0x88b5 and ether[14:4] = 0x554e4d31 and ether[18] = 3".as_ptr(),
                1,
                u32::MAX,
            ) < 0
            {
                return Err(cap.error());
            }
            let ok = pcap_setfilter(p, &mut prog);
            pcap_freecode(&mut prog);
            if ok < 0 {
                return Err(cap.error());
            }
            let fd = pcap_fileno(p);
            if fd < 0 {
                return Err(cap.error());
            }
            let tx = BorrowedFd::borrow_raw(fd).try_clone_to_owned()?;
            Ok((cap, File::from(tx)))
        }
    }
}

fn write_frame(mut file: &File, frame: &[u8]) -> io::Result<()> {
    loop {
        match file.write(frame) {
            Ok(n) if n == frame.len() => return Ok(()),
            Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

struct Control {
    cap: Capture,
    file: File,
    addr: [u8; 6],
    rt: Arc<Runtime>,
}
impl ControlTransport for Control {
    fn send(&self, buf: &[u8]) -> io::Result<usize> {
        let f = ncm::control(
            self.addr,
            ncm::HOST,
            ncm::MAC_CONTROL,
            self.rt.micros(Instant::now()),
            buf,
        )?;
        write_frame(&self.file, &f)?;
        Ok(buf.len())
    }

    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut hdr = ptr::null_mut();
        let mut bytes = ptr::null();
        // Both pointers belong to pcap until the next read on this thread.
        let f = unsafe {
            match pcap_next_ex(self.cap.0, &mut hdr, &mut bytes) {
                1 => std::slice::from_raw_parts(bytes, (*hdr).captured as usize),
                0 => return Err(io::ErrorKind::WouldBlock.into()),
                _ => return Err(self.cap.error()),
            }
        };
        let now = Instant::now();
        if let Some((sent, packet)) = ncm::parse_control(f, ncm::HOST_CONTROL) {
            if f[6..12] == ncm::HOST && f[..6] == self.addr && packet.len() <= buf.len() {
                self.rt.trace("sync", sent, now);
                buf[..packet.len()].copy_from_slice(packet);
                return Ok(packet.len());
            }
        }
        Err(io::ErrorKind::WouldBlock.into())
    }
}

struct Video {
    file: File,
    addr: [u8; 6],
    mtu: ncm::VideoMtu,
    seq: u32,
    rt: Arc<Runtime>,
}
impl VideoTransport for Video {
    fn send_batch(&mut self, packets: &[PacketSlice<'_>]) -> io::Result<usize> {
        for &packet in packets {
            ncm::fragment(packet, self.addr, &mut self.seq, self.mtu, |frame| {
                write_frame(&self.file, frame)
            })?;
        }
        Ok(packets.len())
    }
    fn pacing_mbps(&self) -> Option<u64> {
        Some(850)
    }
}
impl Drop for Video {
    fn drop(&mut self) {
        self.rt
            .trace("tx_fragments", self.seq.into(), Instant::now());
    }
}

fn interface(name: &str) -> io::Result<([u8; 6], usize)> {
    let devices = Command::new("/usr/sbin/ioreg")
        .args(["-r", "-c", "AppleUSBDeviceNCM11Data", "-w0"])
        .output()?;
    if !name.starts_with("en")
        || !name[2..].bytes().all(|b| b.is_ascii_digit())
        || !String::from_utf8_lossy(&devices.stdout)
            .contains(&format!("+-o {name}  <class IOEthernetInterface,"))
    {
        return Err(io::Error::other(
            "select a Mac USB NCM device interface, e.g. en3",
        ));
    }
    let info = Command::new("/sbin/ifconfig").arg(name).output()?;
    let text = String::from_utf8_lossy(&info.stdout);
    let mtu = text
        .lines()
        .next()
        .and_then(|line| line.split_once(" mtu "))
        .and_then(|(_, tail)| tail.split_whitespace().next()?.parse::<usize>().ok())
        .ok_or_else(|| io::Error::other("missing USB NCM interface MTU"))?;
    let mac = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("ether "))
        .ok_or_else(|| io::Error::other("missing MAC address"))?;
    let addr = mac
        .trim()
        .split(':')
        .map(|v| u8::from_str_radix(v, 16).map_err(io::Error::other))
        .collect::<io::Result<Vec<_>>>()?
        .try_into()
        .map_err(|_| io::ErrorKind::InvalidData)?;
    Ok((addr, mtu))
}

pub fn run(rt: Arc<Runtime>, name: &str) -> io::Result<()> {
    let (addr, interface_mtu) = interface(name)?;
    let requested = std::env::var("UUELITE_NCM_MTU").ok();
    let mtu = ncm::VideoMtu::select(interface_mtu, requested.as_deref())?;
    rt.trace("interface_mtu", interface_mtu as u64, Instant::now());
    rt.trace("video_mtu", mtu as u64, Instant::now());
    let (cap, file) = Capture::open(name)?;
    let ctrl = Control {
        cap,
        file: file.try_clone()?,
        addr,
        rt: rt.clone(),
    };
    let video = Video {
        file,
        addr,
        mtu,
        seq: 0,
        rt: rt.clone(),
    };
    poc_session::sender_with_link(rt, ctrl, video)
}

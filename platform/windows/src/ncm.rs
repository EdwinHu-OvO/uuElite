//! USB NCM host for the dedicated test WinUSB binding. See docs/records/2026-12-19-usb-ncm-stream.md.
use poc_session::{ncm, ControlTransport, Runtime};
use std::{
    cell::{Cell, RefCell, UnsafeCell},
    collections::VecDeque,
    fs::{File, OpenOptions},
    io,
    mem::zeroed,
    ops::Range,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    ptr,
    sync::Arc,
    time::Instant,
};
use windows_sys::{
    core::GUID,
    Win32::{
        Devices::{DeviceAndDriverInstallation::CM_Get_Device_Interface_ListW, Usb::*},
        Foundation::{CloseHandle, ERROR_IO_PENDING, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Threading::{CreateEventW, ResetEvent, WaitForSingleObject},
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
    },
};

const GUID_NCM: GUID = GUID::from_u128(0x4fa0dd9a_072a_473a_9be3_ad32931ce6ed);
const IN: u8 = 0x81;
const OUT: u8 = 0x01;
// Keep roughly 4 MiB posted while the GPU window is created or the receive
// thread is descheduled. These are empty reads, not a playout delay.
const DEPTH: usize = 128;
fn check(ok: i32, what: &str) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::other(format!(
            "NCM {what}: {}",
            io::Error::last_os_error()
        )))
    } else {
        Ok(())
    }
}

struct Device {
    file: File,
    ctrl: WINUSB_INTERFACE_HANDLE,
    data: WINUSB_INTERFACE_HANDLE,
    active: bool,
    size: u32,
    divisor: usize,
    remainder: usize,
    alignment: usize,
}

impl Drop for Device {
    fn drop(&mut self) {
        // All queued reads borrow the device and have been drained first.
        unsafe {
            if self.active {
                WinUsb_SetCurrentAlternateSetting(self.data, 0);
            }
            if self.data != 0 {
                WinUsb_Free(self.data);
            }
            if self.ctrl != 0 {
                WinUsb_Free(self.ctrl);
            }
        }
    }
}

impl Device {
    fn request(&self, op: u8, value: u16, data: &mut [u8]) -> io::Result<()> {
        let mut count = 0;
        let setup = WINUSB_SETUP_PACKET {
            RequestType: if matches!(op, 0x80 | 0x87) {
                0xa1
            } else {
                0x21
            },
            Request: op,
            Value: value,
            Index: 0,
            Length: data.len() as u16,
        };
        let buf = if data.is_empty() {
            ptr::null_mut()
        } else {
            data.as_mut_ptr()
        };
        // Synchronous request. WinUSB has returned ownership of buf on return.
        check(
            unsafe {
                WinUsb_ControlTransfer(
                    self.ctrl,
                    setup,
                    buf,
                    data.len() as u32,
                    &mut count,
                    ptr::null(),
                )
            },
            "control",
        )?;
        if count as usize != data.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    fn path() -> io::Result<Option<String>> {
        let mut list = [0u16; 4096];
        let result = unsafe {
            CM_Get_Device_Interface_ListW(
                &GUID_NCM,
                ptr::null(),
                list.as_mut_ptr(),
                list.len() as u32,
                0,
            )
        };
        if result == 0 && list[0] == 0 {
            return Ok(None);
        }
        let mut paths = list.split(|w| *w == 0).take_while(|s| !s.is_empty());
        let path = String::from_utf16_lossy(paths.next().unwrap_or_default());
        if result != 0
            || paths.next().is_some()
            || !path
                .to_ascii_lowercase()
                .starts_with(r"\\?\usb#vid_05ac&pid_1905#")
        {
            return Err(io::Error::other(
                "需要一台已绑定实验 WinUSB 接口的 Mac (05AC:1905)",
            ));
        }
        Ok(Some(path))
    }
    fn open(jumbo: bool) -> io::Result<Self> {
        let path = Self::path()?
            .ok_or_else(|| io::Error::other("未找到 Mac 的 WinUSB 接口，请在设备页授权并接收"))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(0x40000000)
            .open(path)?; // FILE_FLAG_OVERLAPPED
        let mut d = Self {
            file,
            ctrl: 0,
            data: 0,
            active: false,
            size: 0,
            divisor: 0,
            remainder: 0,
            alignment: 0,
        };
        // SDK descriptors, interface handles and local policy arguments stay alive throughout each call.
        unsafe {
            check(WinUsb_Initialize(d.handle(), &mut d.ctrl), "initialize")?;
            check(
                WinUsb_GetAssociatedInterface(d.ctrl, 0, &mut d.data),
                "MI01",
            )?;
            let mut c: USB_INTERFACE_DESCRIPTOR = zeroed();
            let mut iface: USB_INTERFACE_DESCRIPTOR = zeroed();
            check(
                WinUsb_QueryInterfaceSettings(d.ctrl, 0, &mut c),
                "control descriptor",
            )?;
            check(
                WinUsb_QueryInterfaceSettings(d.data, 1, &mut iface),
                "data descriptor",
            )?;
            if (c.bInterfaceNumber, c.bInterfaceClass, c.bInterfaceSubClass) != (0, 2, 13)
                || (
                    iface.bInterfaceNumber,
                    iface.bInterfaceClass,
                    iface.bNumEndpoints,
                ) != (1, 10, 2)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut pipes = [0; 2];
            for (i, id) in pipes.iter_mut().enumerate() {
                let mut p: WINUSB_PIPE_INFORMATION = zeroed();
                check(
                    WinUsb_QueryPipe(d.data, 1, i as u8, &mut p),
                    "bulk descriptor",
                )?;
                if p.PipeType != UsbdPipeTypeBulk || p.MaximumPacketSize != 1024 {
                    return Err(io::Error::other("USB SuperSpeed bulk required"));
                }
                *id = p.PipeId;
            }
            if !pipes.contains(&IN) || !pipes.contains(&OUT) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut params = [0u8; 28];
            d.request(0x80, 0, &mut params)?;
            let word = |i| u16::from_le_bytes([params[i], params[i + 1]]) as usize;
            d.size = u32::from_le_bytes(params[4..8].try_into().unwrap()).min(61440) & !1023;
            d.divisor = word(20);
            d.remainder = word(22);
            d.alignment = word(24);
            if d.size < 2048 || word(2) & 1 == 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if word(2) & 2 != 0 {
                d.request(0x84, 0, &mut [])?
            }
            d.request(0x86, 0, &mut d.size.to_le_bytes())?;
            if jumbo {
                // The CDC maximum datagram includes the 14-byte Ethernet header.
                const DATAGRAM: u16 = ncm::VideoMtu::Jumbo as u16 + 14;
                if d.size < u32::from(DATAGRAM) + 32 {
                    return Err(io::Error::other(
                        "NCM receive block too small for jumbo frames",
                    ));
                }
                let mut current = [0u8; 2];
                d.request(0x87, 0, &mut current)?;
                println!("ncm_datagram_before={}", u16::from_le_bytes(current));
                if u16::from_le_bytes(current) != DATAGRAM {
                    d.request(0x88, 0, &mut DATAGRAM.to_le_bytes())?;
                    d.request(0x87, 0, &mut current)?;
                }
                println!("ncm_datagram_after={}", u16::from_le_bytes(current));
                if u16::from_le_bytes(current) != DATAGRAM {
                    return Err(io::Error::other("NCM datagram size negotiation failed"));
                }
            }
            check(WinUsb_SetCurrentAlternateSetting(d.data, 1), "alt1")?;
            d.active = true;
            d.request(0x43, 15, &mut [])?;
            let raw: u8 = 1;
            check(
                WinUsb_SetPipePolicy(d.data, IN, RAW_IO, 1, ptr::from_ref(&raw).cast()),
                "RAW_IO",
            )?;
            let timeout = 100u32;
            check(
                WinUsb_SetPipePolicy(
                    d.data,
                    OUT,
                    PIPE_TRANSFER_TIMEOUT,
                    4,
                    ptr::from_ref(&timeout).cast(),
                ),
                "OUT timeout",
            )?;
        }
        Ok(d)
    }
    fn handle(&self) -> HANDLE {
        self.file.as_raw_handle() as HANDLE
    }
}

// Each slot has stable storage. Never borrow a transfer buffer while the device owns it.
struct Slot<'a> {
    dev: &'a Device,
    event: HANDLE,
    ov: Box<UnsafeCell<OVERLAPPED>>,
    buf: Vec<u8>,
    pending: bool,
}
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.pending {
                CancelIoEx(self.dev.handle(), self.ov.get());
                let mut n = 0;
                GetOverlappedResult(self.dev.handle(), self.ov.get(), &mut n, 1);
            }
            CloseHandle(self.event);
        }
    }
}
impl<'a> Slot<'a> {
    fn new(dev: &'a Device) -> io::Result<Self> {
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut slot = Self {
            dev,
            event,
            ov: Box::new(UnsafeCell::new(unsafe { zeroed() })),
            buf: vec![0; dev.size as usize],
            pending: false,
        };
        slot.post()?;
        Ok(slot)
    }
    fn post(&mut self) -> io::Result<()> {
        debug_assert!(!self.pending);
        unsafe {
            *self.ov.get_mut() = zeroed();
            self.ov.get_mut().hEvent = self.event;
            check(ResetEvent(self.event), "reset")?;
            if WinUsb_ReadPipe(
                self.dev.data,
                IN,
                self.buf.as_mut_ptr(),
                self.dev.size,
                ptr::null_mut(),
                self.ov.get(),
            ) == 0
            {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(e);
                }
            }
        }
        self.pending = true;
        Ok(())
    }
    fn wait(&mut self) -> io::Result<Option<usize>> {
        let mut n = 0;
        unsafe {
            match WaitForSingleObject(self.event, 1) {
                WAIT_TIMEOUT => return Ok(None),
                WAIT_OBJECT_0 => {}
                _ => return Err(io::Error::last_os_error()),
            }
            check(
                WinUsb_GetOverlappedResult(self.dev.data, self.ov.get(), &mut n, 1),
                "read",
            )?;
        }
        self.pending = false;
        if n > self.dev.size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(n as usize))
    }
}

struct Link<'a> {
    dev: &'a Device,
    rt: &'a Runtime,
    peer: Cell<[u8; 6]>,
    seq: Cell<u16>,
    controls: RefCell<VecDeque<Vec<u8>>>,
}
impl ControlTransport for &Link<'_> {
    fn send(&self, bytes: &[u8]) -> io::Result<usize> {
        let f = ncm::control(
            ncm::HOST,
            self.peer.get(),
            ncm::HOST_CONTROL,
            self.rt.micros(Instant::now()),
            bytes,
        )?;
        let d = self.dev;
        let block = ncm::control_ntb(&f, self.seq.get(), d.divisor, d.remainder, d.alignment)?;
        self.seq.set(self.seq.get().wrapping_add(1));
        let mut written = 0;
        // Synchronous, time-bounded Bulk OUT. The return traffic is control only.
        check(
            unsafe {
                WinUsb_WritePipe(
                    d.data,
                    OUT,
                    block.as_ptr(),
                    block.len() as u32,
                    &mut written,
                    ptr::null(),
                )
            },
            "control OUT",
        )?;
        if written as usize != block.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(bytes.len())
    }
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let packet = self
            .controls
            .borrow_mut()
            .pop_front()
            .ok_or(io::ErrorKind::WouldBlock)?;
        if packet.len() > buf.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        buf[..packet.len()].copy_from_slice(&packet);
        Ok(packet.len())
    }
}

struct Reader<'a> {
    slots: Vec<Slot<'a>>,
    head: usize,
    table: Range<usize>,
    assembly: ncm::Assembly,
    bad_ntbs: u64,
}
impl Reader<'_> {
    fn receive(&mut self, link: &Link<'_>, buf: &mut [u8]) -> io::Result<usize> {
        // Keep the completed slot until its final datagram has been consumed.
        // Poll control/quit even if a peer sends unrelated Ethernet traffic.
        for _ in 0..128 {
            let slot = &mut self.slots[self.head];
            if slot.pending {
                let Some(len) = slot.wait()? else {
                    return Ok(0);
                };
                self.table = if len == 0 {
                    0..0
                } else {
                    ncm::ntb_table(&slot.buf[..len]).unwrap_or_else(|| {
                        self.bad_ntbs += 1;
                        0..0
                    })
                };
            }
            if self.table.is_empty() {
                slot.post()?;
                self.head = (self.head + 1) % DEPTH;
                continue;
            }
            let i = self.table.start;
            self.table.start += 4;
            let b = &slot.buf;
            let le = |pos| u16::from_le_bytes([b[pos], b[pos + 1]]) as usize;
            let off = le(i);
            let f = &b[off..off + le(i + 2)];
            if f[..6] != ncm::HOST {
                continue;
            }
            if let Some((sent, packet)) = ncm::parse_control(f, ncm::MAC_CONTROL) {
                link.rt.trace("sync", sent, Instant::now());
                link.peer.set(f[6..12].try_into().unwrap());
                let mut q = link.controls.borrow_mut();
                if q.len() < 32 {
                    q.push_back(packet.to_vec())
                }
                return Ok(0);
            }
            let lost = self.assembly.lost;
            if let Some(packet) = self.assembly.push(f) {
                buf[..packet.len()].copy_from_slice(packet);
                let n = packet.len();
                if lost != self.assembly.lost {
                    link.rt
                        .trace("gap", self.assembly.lost - lost, Instant::now());
                }
                return Ok(n);
            }
            if lost != self.assembly.lost {
                link.rt
                    .trace("gap", self.assembly.lost - lost, Instant::now());
            }
        }
        Ok(0)
    }
}

pub fn run(rt: Arc<Runtime>, drop_permille: u64, from_ui: bool) -> io::Result<()> {
    let requested = std::env::var("UUELITE_NCM_MTU").ok();
    let jumbo = match requested.as_deref() {
        None => from_ui,
        Some("16000") => true,
        Some("1500") => false,
        _ => return Err(io::Error::other("UUELITE_NCM_MTU 必须为 1500 或 16000")),
    };
    let stream = || receive(rt.clone(), drop_permille, jumbo);
    if from_ui && Device::path()?.is_none() {
        return super::ncm_binding::with_binding(&rt, stream);
    }
    stream()
}

fn receive(rt: Arc<Runtime>, drop_permille: u64, jumbo: bool) -> io::Result<()> {
    let dev = Device::open(jumbo)?;
    rt.set_link_detail(if jumbo {
        "WinUSB  ·  MTU 16000"
    } else {
        "WinUSB  ·  CDC-NCM"
    });
    let link = Link {
        dev: &dev,
        rt: &rt,
        peer: Cell::new([0; 6]),
        seq: Cell::new(0),
        controls: RefCell::default(),
    };
    let slots = (0..DEPTH)
        .map(|_| Slot::new(&dev))
        .collect::<io::Result<Vec<_>>>()?;
    let mut reader = Reader {
        slots,
        head: 0,
        table: 0..0,
        assembly: ncm::Assembly::default(),
        bad_ntbs: 0,
    };
    let result = poc_session::receiver_with_link(
        rt.clone(),
        &link,
        |buf| reader.receive(&link, buf),
        drop_permille,
    );
    for (name, count) in [
        ("rx_fragments", reader.assembly.fragments),
        ("max_frame_bytes", reader.assembly.max_frame_bytes as u64),
        ("lost", reader.assembly.lost),
        ("invalid", reader.assembly.invalid),
        ("bad_ntbs", reader.bad_ntbs),
    ] {
        rt.trace(name, count, Instant::now());
    }
    result
}

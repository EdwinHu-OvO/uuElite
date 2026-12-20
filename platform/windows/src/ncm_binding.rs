//! Scoped, elevated WinUSB binding for one Mac. The helper never starts GPUI.
//! Only the two fixed Windows inbox models are selectable. No custom INF or service.
use poc_session::Runtime;
use std::{
    io,
    mem::{size_of, size_of_val, zeroed},
    ptr::{null, null_mut},
    sync::atomic::Ordering,
    thread,
    time::Duration,
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::{
            Shell::{
                ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            },
            WindowsAndMessaging::SW_HIDE,
        },
    },
};
use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::*,
    Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{Registry::*, SystemInformation::GetWindowsDirectoryW, Threading::*},
};

const COMMAND: &str = "--usb-ncm-binding";
const GUID: &str = "{4FA0DD9A-072A-473A-9BE3-AD32931CE6ED}\0";
const VALUE: &str = "DeviceInterfaceGUIDs";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn string(w: &[u16]) -> String {
    String::from_utf16_lossy(w.split(|c| *c == 0).next().unwrap_or_default())
}
fn ok(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn unique_mac(ids: &[u16]) -> io::Result<Vec<u16>> {
    let mut found = ids.split(|v| *v == 0).filter(|id| {
        string(id)
            .to_ascii_uppercase()
            .starts_with("USB\\VID_05AC&PID_1905\\")
    });
    let id = found
        .next()
        .ok_or_else(|| io::Error::other("未发现 Mac USB 设备，请检查线缆和接口"))?;
    if found.next().is_some() {
        return Err(io::Error::other("请只连接一台 Mac USB 设备"));
    }
    Ok(id.iter().copied().chain([0]).collect())
}

fn mac() -> io::Result<Vec<u16>> {
    let mut n = 0;
    let filter = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let usb = wide("USB");
    // The size returned by CM is in UTF-16 code units, including the terminator.
    unsafe {
        if CM_Get_Device_ID_List_SizeW(&mut n, usb.as_ptr(), filter) != CR_SUCCESS {
            return Err(io::Error::other("无法查询 USB 设备"));
        }
        let mut ids = vec![0u16; n as usize];
        if CM_Get_Device_ID_ListW(usb.as_ptr(), ids.as_mut_ptr(), n, filter) != CR_SUCCESS {
            return Err(io::Error::other("USB 设备已变化，请重试"));
        }
        unique_mac(&ids)
    }
}

struct Driver {
    set: HDEVINFO,
    dev: SP_DEVINFO_DATA,
    model: SP_DRVINFO_DATA_V2_W,
}
impl Drop for Driver {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.set);
        }
    }
}
impl Driver {
    fn load(id: &[u16], winusb: bool) -> io::Result<Self> {
        let (inf, hardware, section) = if winusb {
            (r"\INF\winusb.inf", r"USB\MS_COMP_WINUSB", "WINUSB")
        } else {
            (r"\INF\usb.inf", r"USB\COMPOSITE", "Composite.Dev")
        };
        // All SetupAPI objects belong to this device-info set. A global list scoped
        // to one inbox INF allows matching even when the compatible ID is missing.
        unsafe {
            let set = SetupDiCreateDeviceInfoList(null(), 0);
            if set == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let mut d = Driver {
                set,
                dev: zeroed(),
                model: zeroed(),
            };
            d.dev.cbSize = size_of_val(&d.dev) as u32;
            d.model.cbSize = size_of_val(&d.model) as u32;
            let mut params: SP_DEVINSTALL_PARAMS_W = zeroed();
            params.cbSize = size_of_val(&params) as u32;
            ok(SetupDiGetDeviceInstallParamsW(set, null(), &mut params))?;
            params.Flags |= (DI_ENUMSINGLEINF | DI_QUIETINSTALL) as u32;
            params.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS as u32;
            let path = &mut params.DriverPath;
            let n = GetWindowsDirectoryW(path.as_mut_ptr(), path.len() as u32) as usize;
            let suffix = wide(inf);
            if n == 0 || n + suffix.len() > path.len() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            path[n..n + suffix.len()].copy_from_slice(&suffix);
            ok(SetupDiSetDeviceInstallParamsW(set, null(), &params))?;
            ok(SetupDiBuildDriverInfoList(
                set,
                null_mut(),
                SPDIT_CLASSDRIVER,
            ))?;
            ok(SetupDiOpenDeviceInfoW(
                set,
                id.as_ptr(),
                0,
                DIOD_INHERIT_CLASSDRVS,
                &mut d.dev,
            ))?;
            for i in 0.. {
                ok(SetupDiEnumDriverInfoW(
                    set,
                    &d.dev,
                    SPDIT_CLASSDRIVER,
                    i,
                    &mut d.model,
                ))?;
                // The variable-length HardwareID is inline, followed by a MULTI_SZ.
                // Use aligned storage and bound every read to the available buffer.
                let mut storage = [0u64; 2048];
                let detail = storage.as_mut_ptr().cast::<SP_DRVINFO_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
                ok(SetupDiGetDriverInfoDetailW(
                    set,
                    &d.dev,
                    &d.model,
                    detail,
                    size_of_val(&storage) as u32,
                    null_mut(),
                ))?;
                let offset = std::mem::offset_of!(SP_DRVINFO_DETAIL_DATA_W, HardwareID);
                let ids = std::slice::from_raw_parts(
                    storage.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
                    (size_of_val(&storage) - offset) / 2,
                );
                if string(ids).eq_ignore_ascii_case(hardware)
                    && string(&(*detail).SectionName).eq_ignore_ascii_case(section)
                {
                    return Ok(d);
                }
            }
            unreachable!()
        }
    }

    fn service(&self, name: &str) -> bool {
        let mut value = [0u16; 128];
        let mut ty = 0;
        unsafe {
            SetupDiGetDeviceRegistryPropertyW(
                self.set,
                &self.dev,
                SPDRP_SERVICE,
                &mut ty,
                value.as_mut_ptr().cast(),
                size_of_val(&value) as u32,
                null_mut(),
            ) != 0
                && ty == REG_SZ
                && string(&value).eq_ignore_ascii_case(name)
        }
    }

    fn install(&self) -> io::Result<()> {
        let mut reboot = 0;
        unsafe {
            ok(DiInstallDevice(
                0,
                self.set,
                &self.dev,
                &self.model,
                DIIDFLAG_NOFINISHINSTALLUI,
                &mut reboot,
            ))?;
        }
        if reboot != 0 {
            return Err(io::Error::other("驱动更改需要重启"));
        }
        Ok(())
    }
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
impl Key {
    fn register(driver: &Driver) -> io::Result<Self> {
        let value = wide(VALUE);
        let guid = wide(GUID);
        // Only the matched device's hardware key. Never replace existing GUIDs.
        unsafe {
            let key = SetupDiOpenDevRegKey(
                driver.set,
                &driver.dev,
                DICS_FLAG_GLOBAL,
                0,
                DIREG_DEV,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
            );
            if key == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let key = Self(key);
            if RegQueryValueExW(
                key.0,
                value.as_ptr(),
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            ) != ERROR_FILE_NOT_FOUND
            {
                return Err(io::Error::other("设备已配置其他接口"));
            }
            let err = RegSetValueExW(
                key.0,
                value.as_ptr(),
                0,
                REG_MULTI_SZ,
                guid.as_ptr().cast(),
                size_of_val(guid.as_slice()) as u32,
            );
            if err != 0 {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            Ok(key)
        }
    }

    fn remove(&self) -> bool {
        let value = wide(VALUE);
        let guid = wide(GUID);
        let mut buf = vec![0u16; guid.len()];
        let mut n = size_of_val(buf.as_slice()) as u32;
        let mut ty = 0;
        unsafe {
            RegQueryValueExW(
                self.0,
                value.as_ptr(),
                null(),
                &mut ty,
                buf.as_mut_ptr().cast(),
                &mut n,
            ) == 0
                && ty == REG_MULTI_SZ
                && n as usize == size_of_val(guid.as_slice())
                && buf == guid
                && RegDeleteValueW(self.0, value.as_ptr()) == 0
        }
    }
}

struct Handle(HANDLE);
impl Handle {
    fn new(h: HANDLE) -> io::Result<Self> {
        if h == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(h))
        }
    }
    fn event(pid: u32, kind: &str, create: bool) -> io::Result<Self> {
        let name = wide(&format!(r"Local\uuElite.Ncm.{pid}.{kind}"));
        unsafe {
            if create {
                let event = Self::new(CreateEventW(null(), 1, 0, name.as_ptr()))?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                Ok(event)
            } else {
                Self::new(OpenEventW(
                    SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE,
                    0,
                    name.as_ptr(),
                ))
            }
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

const RESTORE_FAILED: u32 = 3;

fn serve(pid: u32) -> io::Result<u32> {
    let parent = Handle::new(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) })?;
    let stop = Handle::event(pid, "stop", false)?;
    let ready = Handle::event(pid, "ready", false)?;
    let end = [parent.0, stop.0];
    let id = mac()?;
    let original = Driver::load(&id, false)?;
    let target = Driver::load(&id, true)?;
    if !original.service("usbccgp") {
        return Ok(2);
    }
    if unsafe { WaitForMultipleObjects(2, end.as_ptr(), 0, 0) } != WAIT_TIMEOUT {
        return Ok(0);
    }
    let key = Key::register(&original)?;
    // After registering the temporary GUID, every path must attempt restoration.
    let result = (|| -> io::Result<()> {
        target.install()?;
        thread::sleep(Duration::from_millis(1500));
        if !target.service("WinUSB") {
            return Err(io::ErrorKind::NotConnected.into());
        }
        unsafe {
            ok(SetEvent(ready.0))?;
            WaitForMultipleObjects(2, end.as_ptr(), 0, INFINITE);
        }
        Ok(())
    })();
    let removed = key.remove();
    drop(key);
    for _ in 0..3 {
        if let Ok(driver) = Driver::load(&id, false) {
            if !driver.service("usbccgp") {
                let _ = driver.install();
                thread::sleep(Duration::from_secs(1));
            }
            if driver.service("usbccgp") && removed {
                return result.map(|_| 0);
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
    Ok(RESTORE_FAILED)
}

pub fn handle_command() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(COMMAND) {
        return;
    }
    let code = match (args.next().and_then(|p| p.parse::<u32>().ok()), args.next()) {
        (Some(pid), None) => serve(pid).unwrap_or(1),
        _ => 1,
    };
    std::process::exit(code as i32)
}

struct Binding {
    process: Handle,
    stop: Handle,
}

impl Binding {
    fn launch() -> io::Result<(Self, Handle)> {
        let id = mac()?;
        if !Driver::load(&id, false)?.service("usbccgp") {
            return Err(io::Error::other(
                "Mac 当前驱动不是 USB 复合设备，未更改绑定",
            ));
        }
        let pid = std::process::id();
        let stop = Handle::event(pid, "stop", true)?;
        let ready = Handle::event(pid, "ready", true)?;
        let exe = std::env::current_exe()?;
        let path = exe.to_str().ok_or(io::ErrorKind::InvalidData)?;
        let path = HSTRING::from(path.strip_prefix(r"\\?\").unwrap_or(path));
        let args = HSTRING::from(format!("{COMMAND} {pid}"));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(path.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // Only launch this executable with our PID. No user-supplied command or paths.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(io::Error::other)?;
            let launched = ShellExecuteExW(&mut info);
            CoUninitialize();
            launched.map_err(|e| io::Error::other(format!("未获得 WinUSB 临时授权 · {e}")))?;
        }
        let process = Handle::new(info.hProcess.0 as isize)?;
        Ok((Self { process, stop }, ready))
    }
    fn restore(&self) -> io::Result<()> {
        unsafe {
            ok(SetEvent(self.stop.0))?;
            let mut code = 0;
            if WaitForSingleObject(self.process.0, 30000) != WAIT_OBJECT_0
                || GetExitCodeProcess(self.process.0, &mut code) == 0
                || code == RESTORE_FAILED
            {
                return Err(io::Error::other(
                    "未能确认恢复原驱动，请在设备管理器中检查 Mac 的 USB 复合设备驱动",
                ));
            }
            if code != 0 {
                return Err(io::Error::other(
                    "无法临时绑定 WinUSB，请检查 Mac 连接和原驱动",
                ));
            }
        }
        Ok(())
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        // Also release the helper on panic. It observes the parent process on crash.
        unsafe {
            SetEvent(self.stop.0);
        }
    }
}

pub fn with_binding(rt: &Runtime, stream: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    rt.set_link_detail("等待 WinUSB 授权");
    let (binding, ready) = Binding::launch()?;
    let handles = [ready.0, binding.process.0];
    let mut result = Err(io::Error::other("等待 WinUSB 设备超时"));
    for _ in 0..300 {
        if !rt.enabled.load(Ordering::Acquire) || rt.quit.load(Ordering::Acquire) {
            result = Ok(());
            break;
        }
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 100) } {
            WAIT_OBJECT_0 => {
                result = stream();
                break;
            }
            WAIT_TIMEOUT => continue,
            _ => {
                result = Err(io::Error::other("WinUSB 授权进程已退出"));
                break;
            }
        }
    }
    rt.set_link_detail("正在恢复 USB 复合设备驱动");
    binding.restore()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_single_matching_composite_parent_is_eligible() {
        let id = "USB\\VID_05AC&PID_1905\\TEST";
        let child = "USB\\VID_05AC&PID_1905&MI_00\\TEST";
        assert!(unique_mac(&wide(child)).is_err());
        assert_eq!(
            unique_mac(&wide(&format!("{child}\0{id}\0"))).unwrap(),
            wide(id)
        );
        assert!(unique_mac(&wide(&format!("{id}\0{id}2\0"))).is_err());
    }
    #[test]
    #[ignore = "read-only test requiring one connected Mac with inbox composite driver"]
    fn preflight() {
        let id = mac().unwrap();
        assert!(Driver::load(&id, false).unwrap().service("usbccgp"));
        Driver::load(&id, true).unwrap();
    }
}

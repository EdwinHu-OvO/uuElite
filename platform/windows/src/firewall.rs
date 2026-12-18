//! Grant inbound PCM only for this executable and this bridge address pair.
//! The elevated entry point never starts the GUI, video or input service.
use poc_session::audio::AUDIO_PORT;
use std::{mem::size_of, net::Ipv4Addr};
use windows::{
    core::{w, Error, Result, BSTR, HRESULT, HSTRING, PCWSTR},
    Win32::{
        Foundation::{
            CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, E_FAIL, E_INVALIDARG, VARIANT_TRUE,
            WAIT_OBJECT_0,
        },
        NetworkManagement::WindowsFirewall::*,
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            },
            Threading::{GetExitCodeProcess, WaitForSingleObject},
        },
        UI::{
            Shell::{
                ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            },
            WindowsAndMessaging::SW_HIDE,
        },
    },
};

const GRANT: &str = "--grant-audio-firewall";
const REQUEST: &str = "--request-audio-firewall";
const PROFILES: i32 = NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0;

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct Scope {
    local: Ipv4Addr,
    peer: Ipv4Addr,
    exe: String,
}

fn endpoint(text: &str) -> Result<Ipv4Addr> {
    text.parse::<Ipv4Addr>()
        .ok()
        .filter(|ip| ip.octets()[0] != 0 && ip.octets()[0] < 224 && !ip.is_loopback())
        .ok_or_else(|| Error::new(E_INVALIDARG, "需要明确的网桥 IPv4 地址"))
}

// The firewall service can read a single address back as a one-address range.
fn single_host(value: &str, ip: Ipv4Addr) -> bool {
    value == ip.to_string()
        || value == format!("{ip}-{ip}")
        || value == format!("{ip}/32")
        || value == format!("{ip}/255.255.255.255")
}

impl Scope {
    fn new(local: &str, peer: &str) -> Result<Self> {
        let local = endpoint(local)?;
        let peer = endpoint(peer)?;
        if local == peer {
            return Err(Error::new(E_INVALIDARG, "本机与对端地址不能相同"));
        }
        let path = std::env::current_exe().map_err(|_| Error::from_thread())?;
        let path = path
            .to_str()
            .ok_or_else(|| Error::new(E_INVALIDARG, "无法读取程序路径"))?;
        Ok(Self {
            local,
            peer,
            exe: path.strip_prefix(r"\\?\").unwrap_or(path).to_owned(),
        })
    }

    fn name(&self) -> BSTR {
        BSTR::from(
            format!(
                "uuElite Audio UDP {AUDIO_PORT} ({} to {})",
                self.peer, self.local
            )
            .as_str(),
        )
    }

    fn installed(&self, rules: &INetFwRules) -> Result<bool> {
        let rule = match unsafe { rules.Item(&self.name()) } {
            Ok(rule) => rule,
            Err(e) if e.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) => return Ok(false),
            Err(e) => return Err(e),
        };
        let port = AUDIO_PORT.to_string();
        let matches = unsafe {
            rule.Enabled()?.as_bool()
                && rule.Action()? == NET_FW_ACTION_ALLOW
                && rule.Direction()? == NET_FW_RULE_DIR_IN
                && rule.Profiles()? == PROFILES
                && rule.Protocol()? == NET_FW_IP_PROTOCOL_UDP.0
                && rule
                    .ApplicationName()?
                    .to_string()
                    .eq_ignore_ascii_case(&self.exe)
                && rule.LocalPorts()? == port
                && rule.RemotePorts()? == port
                && single_host(&rule.LocalAddresses()?.to_string(), self.local)
                && single_host(&rule.RemoteAddresses()?.to_string(), self.peer)
        };
        if !matches {
            return Err(Error::new(E_FAIL, "同名音频规则已禁用或范围不符，未覆盖"));
        }
        Ok(true)
    }

    fn add(&self, rules: &INetFwRules) -> Result<()> {
        let port = BSTR::from(AUDIO_PORT.to_string().as_str());
        unsafe {
            let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
            rule.SetName(&self.name())?;
            rule.SetApplicationName(&BSTR::from(self.exe.as_str()))?;
            rule.SetDirection(NET_FW_RULE_DIR_IN)?;
            rule.SetProtocol(NET_FW_IP_PROTOCOL_UDP.0)?;
            rule.SetLocalPorts(&port)?;
            rule.SetRemotePorts(&port)?;
            rule.SetLocalAddresses(&BSTR::from(self.local.to_string().as_str()))?;
            rule.SetRemoteAddresses(&BSTR::from(self.peer.to_string().as_str()))?;
            rule.SetProfiles(PROFILES)?;
            rule.SetAction(NET_FW_ACTION_ALLOW)?;
            rule.SetEnabled(VARIANT_TRUE)?;
            rules.Add(&rule)
        }
    }

    fn elevate(&self) -> Result<()> {
        let path = HSTRING::from(self.exe.as_str());
        let args = HSTRING::from(format!("{GRANT} {} {}", self.local, self.peer));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(path.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        unsafe {
            ShellExecuteExW(&mut info)?;
            let mut code = 0;
            let result = if WaitForSingleObject(info.hProcess, 30_000) == WAIT_OBJECT_0 {
                GetExitCodeProcess(info.hProcess, &mut code)
            } else {
                Err(Error::new(E_FAIL, "等待防火墙授权结果超时"))
            };
            let _ = CloseHandle(info.hProcess);
            result?;
            if code != 0 {
                return Err(Error::from_hresult(HRESULT(code as i32)));
            }
        }
        Ok(())
    }
}

fn configure(local: &str, peer: &str, grant: bool) -> Result<()> {
    let scope = Scope::new(local, peer)?;
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()? };
    let _apartment = Apartment;
    let policy: INetFwPolicy2 =
        unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)? };
    let rules = unsafe { policy.Rules()? };
    if scope.installed(&rules)? {
        return Ok(());
    }
    if grant {
        scope.add(&rules)?;
    } else {
        scope.elevate()?;
    }
    if !scope.installed(&unsafe { policy.Rules()? })? {
        return Err(Error::new(E_FAIL, "未找到新建的音频规则"));
    }
    Ok(())
}

pub fn request(local: &str, peer: &str) -> std::result::Result<(), String> {
    configure(local, peer, false).map_err(|e| {
        if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
            "已取消授权".to_owned()
        } else {
            format!("授权失败 · {e}")
        }
    })
}

pub fn handle_command() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if !matches!(args.first().map(String::as_str), Some(GRANT | REQUEST)) {
        return;
    }
    let [action, local, peer] = args.as_slice() else {
        std::process::exit(E_INVALIDARG.0);
    };
    if let Err(e) = configure(local, peer, action == GRANT) {
        eprintln!("{e}");
        std::process::exit(e.code().0);
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_requires_two_specific_ipv4_hosts() {
        for bad in [
            "0.0.0.0",
            "*",
            "127.0.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "192.168.1.2/24",
            "192.168.1.2 --stream",
        ] {
            assert!(endpoint(bad).is_err());
        }
        assert!(Scope::new("169.254.1.2", "169.254.1.2").is_err());
        let scope = Scope::new("169.254.1.2", "169.254.1.3").unwrap();
        assert!(single_host("169.254.1.3-169.254.1.3", scope.peer));
        assert!(single_host("169.254.1.3/255.255.255.255", scope.peer));
        assert!(!single_host("169.254.1.2-169.254.1.3", scope.peer));
        assert!(!single_host("169.254.1.3/24", scope.peer));
        assert!(!single_host("*", scope.peer));
    }
}

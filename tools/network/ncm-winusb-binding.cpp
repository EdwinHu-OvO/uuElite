// Transient per-instance test on Windows x64. Only match one Mac 05ac:1905.
// Use native SetupAPI structures, UTF-16LE driver IDs, DWORD byte lengths.
// Require the existing inbox composite binding, check both Windows INF lists
// before changes, and restore the same device in a finally-style cleanup.
// No driver installation package, global class changes or additional service.
#define UNICODE
#define _UNICODE
#include <windows.h>
#include <setupapi.h>
#include <newdev.h>
#include <cfgmgr32.h>
#include <cstdio>
#include <string>
#include <stdexcept>
#pragma comment(lib, "setupapi.lib")
#pragma comment(lib, "newdev.lib")
#pragma comment(lib, "cfgmgr32.lib")
#pragma comment(lib, "advapi32.lib")
const wchar_t testGuid[] = L"{4FA0DD9A-072A-473A-9BE3-AD32931CE6ED}\0";
const wchar_t val[] = L"DeviceInterfaceGUIDs";
const wchar_t prefix[] = L"USB\\VID_05AC&PID_1905\\";
void require(bool ok, const char *name) {
    if (!ok) {
        auto e = GetLastError();
        printf("%s failed %08lx\n", name, e);
        throw std::runtime_error(name);
    }
}
std::wstring findMac() {
    ULONG size = 0;
    auto f = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    require(CM_Get_Device_ID_List_Size(&size, L"USB", f) == CR_SUCCESS, "list size");
    std::wstring ids(size, 0), mac;
    require(CM_Get_Device_ID_List(L"USB", ids.data(), size, f) == CR_SUCCESS, "list");
    for (auto p = ids.c_str(); *p; p += wcslen(p) + 1) {
        if (!_wcsnicmp(p, prefix, wcslen(prefix))) {
            require(mac.empty(), "multiple Macs");
            mac = p;
        }
    }
    require(!mac.empty(), "Mac absent");
    return mac;
}
struct Driver {
    HDEVINFO set = SetupDiCreateDeviceInfoList(nullptr, nullptr);
    SP_DEVINFO_DATA dev = {sizeof(dev)};
    SP_DRVINFO_DATA drv = {sizeof(drv)};
    Driver(const std::wstring &id, bool win) {
        require(set != INVALID_HANDLE_VALUE, "device list");
        SP_DEVINSTALL_PARAMS par = {sizeof(par)};
        require(SetupDiGetDeviceInstallParams(set, nullptr, &par), "get list params");
        par.Flags |= DI_ENUMSINGLEINF | DI_QUIETINSTALL;
        par.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
        require(GetWindowsDirectory(par.DriverPath, MAX_PATH) > 0, "windows directory");
        wcscat_s(par.DriverPath, win ? L"\\INF\\winusb.inf" : L"\\INF\\usb.inf");
        require(SetupDiSetDeviceInstallParams(set, nullptr, &par), "set list params");
        require(SetupDiBuildDriverInfoList(set, nullptr, SPDIT_CLASSDRIVER), "class list");
        require(SetupDiOpenDeviceInfo(set, id.c_str(), nullptr, DIOD_INHERIT_CLASSDRVS, &dev),
                "open device");
        bool match = false;
        for (DWORD i = 0; SetupDiEnumDriverInfo(set, &dev, SPDIT_CLASSDRIVER, i, &drv); ++i) {
            alignas(SP_DRVINFO_DETAIL_DATA) BYTE buf[16384] = {};
            auto d = (SP_DRVINFO_DETAIL_DATA *)buf;
            d->cbSize = sizeof(*d);
            require(SetupDiGetDriverInfoDetail(set, &dev, &drv, d, sizeof(buf), nullptr),
                    "driver details");
            if (!_wcsicmp(d->HardwareID, win ? L"USB\\MS_COMP_WINUSB" : L"USB\\COMPOSITE") &&
                !_wcsicmp(d->SectionName, win ? L"WINUSB" : L"Composite.Dev")) {
                printf("found %ls / %ls\n", d->HardwareID, d->SectionName);
                match = true;
                break;
            }
        }
        require(match, "driver model not found");
    }
    bool service(const wchar_t *expected) {
        wchar_t str[128] = {};
        DWORD kind = 0;
        return SetupDiGetDeviceRegistryProperty(set, &dev, SPDRP_SERVICE, &kind, (BYTE *)str,
                                                sizeof(str), nullptr) &&
               kind == REG_SZ && !_wcsicmp(str, expected);
    }
    void install() {
        BOOL reboot = FALSE;
        require(DiInstallDevice(nullptr, set, &dev, &drv, DIIDFLAG_NOFINISHINSTALLUI, &reboot),
                "DiInstallDevice");
        printf("driver selected reboot=%d\n", reboot);
        require(!reboot, "requires reboot");
    }
    ~Driver() { SetupDiDestroyDeviceInfoList(set); }
};
int main(int argc, char **argv) try {
    bool apply = argc == 2 && !strcmp(argv[1], "measure");
    if (argc != 1 && !apply) {
        puts("usage: ncm-winusb-binding.exe [measure]");
        return 4;
    }
    if (apply) {
        FILE *fp = nullptr;
        if (freopen_s(&fp, "binding.log", "wx", stdout))
            return 4;
    }
    setvbuf(stdout, nullptr, _IONBF, 0);
    auto id = findMac();
    Driver orig(id, false), target(id, true);
    require(orig.service(L"usbccgp"), "existing composite service");
    auto key = SetupDiOpenDevRegKey(orig.set, &orig.dev, DICS_FLAG_GLOBAL, 0, DIREG_DEV,
                                    apply ? KEY_QUERY_VALUE | KEY_SET_VALUE : KEY_QUERY_VALUE);
    require(key != INVALID_HANDLE_VALUE, "device key");
    require(RegQueryValueEx(key, val, nullptr, nullptr, nullptr, nullptr) == ERROR_FILE_NOT_FOUND,
            "preexisting GUIDs");
    puts("preflight OK");
    if (!apply) {
        RegCloseKey(key);
        return 0;
    }
    require(RegSetValueEx(key, val, 0, REG_MULTI_SZ, (BYTE *)testGuid, sizeof(testGuid)) ==
                ERROR_SUCCESS,
            "temporary interface GUID");
    bool success = false;
    try {
        target.install();
        Sleep(1500);
        require(target.service(L"WinUSB"), "WinUSB active");
        puts("WinUSB test window");
        for (int i = 0; i < 1200; ++i) {
            if (GetFileAttributesW(L"finish.flag") != INVALID_FILE_ATTRIBUTES)
                break;
            Sleep(250);
        }
        success = true;
    } catch (...) {
        puts("ending test");
    }
    wchar_t current[sizeof(testGuid) / sizeof(wchar_t)] = {};
    DWORD bytes = sizeof(current), type = 0;
    auto remove = RegQueryValueEx(key, val, nullptr, &type, (BYTE *)current, &bytes);
    if (remove == ERROR_SUCCESS) {
        if (type == REG_MULTI_SZ && bytes == sizeof(testGuid) && !memcmp(current, testGuid, bytes))
            remove = RegDeleteValue(key, val);
        else
            remove = ERROR_INVALID_DATA;
    }
    printf("remove temporary interface GUID=%ld\n", remove);
    RegCloseKey(key);
    for (int tries = 0; tries < 3; ++tries)
        try {
            Driver restore(id, false);
            if (!restore.service(L"usbccgp"))
                restore.install();
            Sleep(1000);
            require(restore.service(L"usbccgp"), "restore check");
            puts("restored usbccgp");
            return success && remove == ERROR_SUCCESS ? 0 : 2;
        } catch (...) {
            Sleep(1200);
        }
    puts("RESTORE FAILED");
    return 3;
} catch (...) {
    return 1;
}

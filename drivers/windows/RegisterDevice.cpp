#include <windows.h>
#include <devguid.h>
#include <newdev.h>
#include <setupapi.h>
#include <cstdio>
#include <cwchar>
#include <vector>

static constexpr wchar_t HardwareId[] = L"ROOT\\PhoneMic\0";

static bool HasPhoneMic(HDEVINFO devices)
{
    for (DWORD index = 0; ; ++index)
    {
        SP_DEVINFO_DATA entry{sizeof(entry)};
        if (!SetupDiEnumDeviceInfo(devices, index, &entry)) return false;
        DWORD type = 0, bytes = 0;
        SetupDiGetDeviceRegistryPropertyW(devices, &entry, SPDRP_HARDWAREID, &type, nullptr, 0, &bytes);
        if (GetLastError() != ERROR_INSUFFICIENT_BUFFER || bytes < 2 * sizeof(wchar_t)) continue;
        std::vector<wchar_t> ids(bytes / sizeof(wchar_t) + 2);
        if (SetupDiGetDeviceRegistryPropertyW(devices, &entry, SPDRP_HARDWAREID, &type,
                reinterpret_cast<BYTE*>(ids.data()), bytes, nullptr) && type == REG_MULTI_SZ)
        {
            for (const wchar_t* id = ids.data(); *id; id += std::wcslen(id) + 1)
                if (_wcsicmp(id, HardwareId) == 0) return true;
        }
    }
}

int wmain(int argc, wchar_t** argv)
{
    if (argc != 2) return ERROR_INVALID_PARAMETER;
    wchar_t inf[MAX_PATH];
    DWORD length = GetFullPathNameW(argv[1], MAX_PATH, inf, nullptr);
    if (length == 0 || length >= MAX_PATH || GetFileAttributesW(inf) == INVALID_FILE_ATTRIBUTES)
        return ERROR_FILE_NOT_FOUND;

    HDEVINFO devices = SetupDiGetClassDevsW(&GUID_DEVCLASS_MEDIA, nullptr, nullptr, DIGCF_PRESENT);
    if (devices == INVALID_HANDLE_VALUE) return static_cast<int>(GetLastError());

    SP_DEVINFO_DATA entry{sizeof(entry)};
    bool created = false;
    DWORD result = ERROR_SUCCESS;
    if (!HasPhoneMic(devices))
    {
        created = SetupDiCreateDeviceInfoW(devices, L"PhoneMic", &GUID_DEVCLASS_MEDIA,
                      nullptr, nullptr, DICD_GENERATE_ID, &entry)
            && SetupDiSetDeviceRegistryPropertyW(devices, &entry, SPDRP_HARDWAREID,
                      reinterpret_cast<const BYTE*>(HardwareId), sizeof(HardwareId))
            && SetupDiCallClassInstaller(DIF_REGISTERDEVICE, devices, &entry);
        if (!created) result = GetLastError();
    }

    BOOL reboot = FALSE;
    if (result == ERROR_SUCCESS && !UpdateDriverForPlugAndPlayDevicesW(nullptr, HardwareId, inf, 0, &reboot))
    {
        result = GetLastError();
        if (created) SetupDiCallClassInstaller(DIF_REMOVE, devices, &entry);
    }
    SetupDiDestroyDeviceInfoList(devices);
    if (result != ERROR_SUCCESS)
        std::fwprintf(stderr, L"Could not install the signed PhoneMic driver (%lu).\n", result);
    return result == ERROR_SUCCESS && reboot ? ERROR_SUCCESS_REBOOT_REQUIRED : static_cast<int>(result);
}

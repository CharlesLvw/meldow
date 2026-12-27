#pragma once
#include "CloudFilesCleanup.h"
#include "CleanupPrivileges.h"
#include <shlobj.h>

namespace user_cleanup {
inline HRESULT WINAPI no_sync_root(LPCWSTR) { return HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_SYNC_ROOT); }
inline bool tree(const std::wstring& path, const cloud_cleanup::Report& report = {}) {
    // All reads are metadata-only handles. Cloud Files must be unregistered by
    // profile() first. The existing pinned walker never follows reparse points
    // or reads placeholder contents, so deletion cannot trigger a download.
    return cloud_cleanup::root(path, no_sync_root, false, report);
}
inline bool profile(const std::wstring& home, const wchar_t* directory,
                    cloud_cleanup::Unregister unregister = cloud_cleanup::unregister_root,
                    const cloud_cleanup::Report& report = {}) {
    const auto local = home + L"\\AppData\\Local\\" + directory;
    // CloudFiles is the sole active root; tolerate an installed build 48's
    // abandoned CloudLinkedFiles registration during explicit uninstall only.
    // Explicit uninstall owns both; unregister each before deleting its files,
    // then remove the enclosing store only after both roots were cleaned.
    bool ok = true;
    for (const auto root : {L"CloudLinkedFiles", L"CloudFiles"})
        ok = cloud_cleanup::root(local + L"\\Cache\\" + root, unregister, true, report) && ok;
    if (!ok) return false;
    for (const auto& path : {local, home + L"\\AppData\\Roaming\\" + directory})
        ok = tree(path, report) && ok;
    return ok;
}
#ifdef HAS_DISPLAY_DRIVER
// If Windows could not remove a driver, keep only its protected ownership
// receipt for a later repair. Never carry login consent into a new install.
inline LSTATUS clear_except_display_receipt(HKEY product) {
    std::vector<wchar_t> buffer(16384);
    for (const bool subkeys : {true, false}) {
        std::vector<std::wstring> names;
        for (DWORD index = 0;; ++index) {
            DWORD length = static_cast<DWORD>(buffer.size());
            auto status = subkeys
                ? RegEnumKeyExW(product, index, buffer.data(), &length, nullptr, nullptr, nullptr, nullptr)
                : RegEnumValueW(product, index, buffer.data(), &length, nullptr, nullptr, nullptr, nullptr);
            if (status == ERROR_NO_MORE_ITEMS) break;
            if (status != ERROR_SUCCESS) return status;
            if (!subkeys || _wcsicmp(buffer.data(), L"DisplayDriver")) names.emplace_back(buffer.data(), length);
        }
        for (const auto& name : names) {
            const auto status = subkeys ? RegDeleteTreeW(product, name.c_str()) : RegDeleteValueW(product, name.c_str());
            if (status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND) return status;
        }
    }
    return ERROR_SUCCESS;
}
#endif
inline LSTATUS machine_state(HKEY software, const wchar_t* registry_leaf) {
#ifdef HAS_DISPLAY_DRIVER
    HKEY marker = nullptr;
    const auto path = std::wstring(registry_leaf) + L"\\DisplayDriver";
    const auto receipt = RegOpenKeyExW(software, path.c_str(), 0, KEY_READ | KEY_WOW64_64KEY, &marker);
    if (receipt == ERROR_SUCCESS) {
        RegCloseKey(marker);
        HKEY product = nullptr;
        const auto opened = RegOpenKeyExW(software, registry_leaf, 0, DELETE | KEY_READ | KEY_WRITE | KEY_WOW64_64KEY, &product);
        if (opened != ERROR_SUCCESS) return opened;
        const auto result = clear_except_display_receipt(product);
        RegCloseKey(product);
        // Let the MSI log distinguish an incomplete driver removal.
        return result == ERROR_SUCCESS ? ERROR_BUSY : result;
    }
    if (receipt != ERROR_FILE_NOT_FOUND && receipt != ERROR_PATH_NOT_FOUND) return receipt;
#endif
    return RegDeleteTreeW(software, registry_leaf);
}
inline bool profiles(const wchar_t* directory, const wchar_t* registry_leaf, const cloud_cleanup::Report& report = {}) {
    // This is a per-machine uninstall: clean fixed default stores for local,
    // domain and cloud user profiles, including signed-out users. Do not load
    // their registry hives, follow redirected roots or touch developer overrides.
    Privileges privileges;
    if (!privileges.active()) return cloud_cleanup::failed(report, directory, L"backup/restore privileges", privileges.error());
    bool ok = cloud_cleanup::profiles([&](const std::wstring& home) { return profile(home, directory, cloud_cleanup::unregister_root, report); }, report);
    PWSTR common = nullptr;
    const auto folder = SHGetKnownFolderPath(FOLDERID_ProgramData, 0, nullptr, &common);
    if (FAILED(folder)) return cloud_cleanup::failed(report, directory, L"ProgramData HRESULT", static_cast<DWORD>(folder));
    ok = tree(std::wstring(common) + L"\\" + directory, report) && ok;
    CoTaskMemFree(common);
    // MeldowTestInput normally stores machine state only under its protected install
    // maintenance directory (cleaned separately). Remove its default SYSTEM
    // user store too if present; no Windows/service root itself is removed.
    wchar_t windows[32768];
    const auto length = GetWindowsDirectoryW(windows, static_cast<UINT>(std::size(windows)));
    if (!length || length >= std::size(windows)) return cloud_cleanup::failed(report, directory, L"GetWindowsDirectory", GetLastError());
    ok = profile(std::wstring(windows) + L"\\System32\\config\\systemprofile", directory, cloud_cleanup::unregister_root, report) && ok;
    HKEY software = nullptr;
    const auto opened = RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"Software", 0, DELETE | KEY_READ | KEY_WRITE | KEY_WOW64_64KEY, &software);
    if (opened != ERROR_SUCCESS) return cloud_cleanup::failed(report, L"HKLM/Software", L"RegOpenKeyEx", opened);
    const auto result = machine_state(software, registry_leaf);
    RegCloseKey(software);
    if (result != ERROR_SUCCESS && result != ERROR_FILE_NOT_FOUND) ok = cloud_cleanup::failed(report, registry_leaf, L"RegDeleteTree", result);
    return ok;
}
}

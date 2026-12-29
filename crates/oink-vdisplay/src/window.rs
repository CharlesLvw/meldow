//! Facts about the windows of other programs, for the extended display and for
//! the capture of a single window. Nothing here waits for one of the programs.
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, LPARAM},
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Security::{
            GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
            TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser,
        },
        System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::WindowsAndMessaging::*,
    },
    core::BOOL,
};

/// User and integrity band must match even when the broker started the
/// backend with UIAccess. Medium and medium-plus share one band.
pub fn identity(pid: u32) -> Option<(Vec<u8>, u32)> {
    let mut token = HANDLE::default();
    // SAFETY: query-only handles, released immediately after their last use.
    // Both variable-sized token records and their SIDs fit this aligned buffer.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        opened.ok()?;
        let mut user = [0usize; 32];
        let mut label = [0usize; 32];
        let mut n = 0;
        let read = |kind, buffer: &mut [usize; 32], length| {
            GetTokenInformation(
                token,
                kind,
                Some(buffer.as_mut_ptr().cast()),
                size_of_val(buffer) as u32,
                length,
            )
        };
        let ok = read(TokenUser, &mut user, &mut n).is_ok() && read(TokenIntegrityLevel, &mut label, &mut n).is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let level = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let last = GetSidSubAuthorityCount(level).read().checked_sub(1)?;
        let band = GetSidSubAuthority(level, u32::from(last)).read() >> 12;
        Some((
            std::slice::from_raw_parts(sid.0.cast(), GetLengthSid(sid) as usize).to_vec(),
            band,
        ))
    }
}

/// Whether the window takes input. Its own modal dialog disables it.
pub fn enabled(hwnd: HWND) -> bool {
    // SAFETY: a read-only query.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    style & WS_DISABLED.0 == 0
}

/// As [`switchable`], but only a window that takes input and has a title bar or
/// asks for a taskbar button. The return of windows leaves the rest to Windows.
pub fn application(hwnd: HWND) -> Option<(u32, u32)> {
    // SAFETY: read-only queries.
    let (style, ex) = unsafe {
        (
            GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
        )
    };
    let ordinary = style & WS_CAPTION.0 == WS_CAPTION.0 || ex & WS_EX_APPWINDOW.0 != 0;
    switchable(hwnd).filter(|_| ordinary && enabled(hwnd))
}

/// The process and thread of a window that Alt+Tab shows. That does not ask for
/// a title bar, many programs draw their own. The window's own modal dialog may
/// disable it.
pub fn switchable(hwnd: HWND) -> Option<(u32, u32)> {
    // SAFETY: read-only queries. No request for title text or application messages.
    unsafe {
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if pid == 0
            || thread == 0
            || !IsWindowVisible(hwnd).as_bool()
            || hwnd == GetShellWindow()
            || hwnd == GetDesktopWindow()
            || style & WS_CHILD.0 != 0
            || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) != 0
            || GetWindow(hwnd, GW_OWNER).is_ok()
        {
            return None;
        }
        let mut class = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut class) as usize;
        if len == 0
            || matches!(
                String::from_utf16_lossy(&class[..len]).as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            )
        {
            return None;
        }
        (!cloaked(hwnd)).then_some((pid, thread))
    }
}

/// Hidden by its program or the shell, or on another virtual desktop. A
/// window whose state cannot be read counts as cloaked.
pub fn cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: the attribute is one u32, the size of the output buffer.
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            std::ptr::from_mut(&mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_err() || cloaked != 0
}

/// Every top-level window, front to back.
pub fn top_level() -> windows::core::Result<Vec<HWND>> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: synchronous enumeration borrows the vector in top_level().
        unsafe { (&mut *(data.0 as *mut Vec<HWND>)).push(hwnd) };
        BOOL(1)
    }
    let mut windows = Vec::new();
    // SAFETY: the vector lives until the last synchronous callback returns.
    unsafe { EnumWindows(Some(collect), LPARAM(std::ptr::from_mut(&mut windows) as isize))? };
    Ok(windows)
}

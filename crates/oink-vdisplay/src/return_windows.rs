//! Windows can leave a window offscreen or minimized after unplugging a
//! software display. Return ordinary application windows while the display
//! still has its verified place on the desktop.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Rect {
    fn valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && self.x.checked_add(self.width).is_some()
            && self.y.checked_add(self.height).is_some()
    }

    fn overlap(self, other: Self) -> i64 {
        let axis = |x: i32, w: i32, y: i32, h: i32| i64::from((x + w).min(y + h)) - i64::from(x.max(y));
        axis(self.x, self.width, other.x, other.width).max(0) * axis(self.y, self.height, other.y, other.height).max(0)
    }

    fn mostly_on(self, display: Self) -> bool {
        self.valid() && display.valid() && self.overlap(display) > i64::from(self.width) * i64::from(self.height) / 2
    }
}

/// Preserve size and relative alignment where possible. A window split
/// evenly between two screens has no clear destination and is left alone.
fn destination(window: Rect, source: Rect, work: Rect, maximized: bool) -> Option<Rect> {
    if !window.mostly_on(source) || !work.valid() || source.overlap(work) != 0 {
        return None;
    }
    if maximized {
        return Some(work);
    }
    let axis = |start: i32, length: i32, from: i32, old: i32, to: i32, new: i32| {
        let size = length.min(new);
        let available = i64::from(new - size);
        let span = i64::from(old - length);
        let offset = if span > 0 {
            let pos = (i64::from(start) - i64::from(from)).clamp(0, span);
            (pos * available + span / 2) / span
        } else {
            available / 2
        };
        (to + offset as i32, size)
    };
    let (x, width) = axis(window.x, window.width, source.x, source.width, work.x, work.width);
    let (y, height) = axis(window.y, window.height, source.y, source.height, work.y, work.height);
    Some(Rect { x, y, width, height })
}

#[cfg(windows)]
pub use native::return_windows;

#[cfg(windows)]
mod native {
    use super::{Rect, destination};
    use crate::topology::{Baseline, Target};
    use anyhow::{Context, Result, ensure};
    use std::time::{Duration, Instant};
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT},
            Graphics::{
                Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
                Gdi::{
                    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFOEXW, MonitorFromPoint,
                    MonitorFromWindow,
                },
            },
            Security::{
                GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
                TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser,
            },
            System::Threading::{
                GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            },
            UI::{
                HiDpi::{
                    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
                },
                WindowsAndMessaging::*,
            },
        },
        core::BOOL,
    };

    struct Dpi(DPI_AWARENESS_CONTEXT);
    impl Drop for Dpi {
        fn drop(&mut self) {
            // SAFETY: this context came from the same worker thread.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }

    /// User and integrity band must match even when the broker started the
    /// backend with UIAccess. Medium and medium-plus share one band.
    fn identity(pid: u32) -> Option<(Vec<u8>, u32)> {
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
            let ok =
                read(TokenUser, &mut user, &mut n).is_ok() && read(TokenIntegrityLevel, &mut label, &mut n).is_ok();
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

    fn rect(r: RECT) -> Option<Rect> {
        let area = Rect {
            x: r.left,
            y: r.top,
            width: r.right.checked_sub(r.left)?,
            height: r.bottom.checked_sub(r.top)?,
        };
        area.valid().then_some(area)
    }

    struct Monitor {
        handle: HMONITOR,
        bounds: Rect,
        work: Rect,
    }

    impl Monitor {
        fn at(x: i32, y: i32, target: Option<&Target>) -> Option<Self> {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: the first field of MONITORINFOEXW is MONITORINFO, and
            // its size field covers the whole owned output buffer.
            let handle = unsafe {
                let handle = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
                GetMonitorInfoW(handle, &mut info.monitorInfo).ok().ok()?;
                handle
            };
            let bounds = rect(info.monitorInfo.rcMonitor)?;
            let work = rect(info.monitorInfo.rcWork)?;
            let primary = info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0;
            if let Some(t) = target {
                let end = info.szDevice.iter().position(|&c| c == 0)?;
                if primary
                    || !String::from_utf16_lossy(&info.szDevice[..end]).eq_ignore_ascii_case(&t.gdi_name)
                    || bounds.x != t.x
                    || bounds.y != t.y
                    || bounds.width as u32 != t.width
                    || bounds.height as u32 != t.height
                {
                    return None;
                }
            } else if !primary {
                return None;
            }
            Some(Self { handle, bounds, work })
        }

        /// WINDOWPLACEMENT uses workspace coordinates for non-tool windows.
        /// Translate only the work-area inset, preserving the monitor origin.
        fn inset(&self) -> (i32, i32) {
            (self.work.x - self.bounds.x, self.work.y - self.bounds.y)
        }
    }

    fn application(hwnd: HWND) -> Option<(u32, u32)> {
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
                || style & (WS_CHILD.0 | WS_DISABLED.0) != 0
                || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) != 0
                || (style & WS_CAPTION.0 != WS_CAPTION.0 && ex & WS_EX_APPWINDOW.0 == 0)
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
            let mut cloaked = 0u32;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                std::ptr::from_mut(&mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
            .ok()?;
            (cloaked == 0).then_some((pid, thread))
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    struct Position {
        area: Rect,
        minimized: Option<WINDOWPLACEMENT>,
        maximized: bool,
    }

    fn position(hwnd: HWND, display: &Monitor) -> Option<Position> {
        // SAFETY: all values are queried from a top-level HWND. A vanished
        // window or an inaccessible placement produces no candidate.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let mut placement = WINDOWPLACEMENT {
                    length: size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                GetWindowPlacement(hwnd, &mut placement).ok()?;
                let mut area = rect(placement.rcNormalPosition)?;
                let (dx, dy) = display.inset();
                area.x = area.x.checked_add(dx)?;
                area.y = area.y.checked_add(dy)?;
                return Some(Position {
                    area,
                    minimized: Some(placement),
                    maximized: false,
                });
            }
            let mut bounds = RECT::default();
            GetWindowRect(hwnd, &mut bounds).ok()?;
            Some(Position {
                area: rect(bounds)?,
                minimized: None,
                maximized: IsZoomed(hwnd).as_bool(),
            })
        }
    }

    fn move_to(hwnd: HWND, position: Position, area: Rect, primary: &Monitor) -> bool {
        // SAFETY: only local value structs are submitted. Both operations
        // post asynchronously across queues and preserve keyboard focus.
        unsafe {
            if let Some(mut placement) = position.minimized {
                let (dx, dy) = primary.inset();
                let (left, top) = (area.x - dx, area.y - dy);
                placement.rcNormalPosition = RECT {
                    left,
                    top,
                    right: left + area.width,
                    bottom: top + area.height,
                };
                placement.flags |= WPF_ASYNCWINDOWPLACEMENT;
                placement.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
                SetWindowPlacement(hwnd, &placement).is_ok()
            } else {
                SetWindowPos(
                    hwnd,
                    None,
                    area.x,
                    area.y,
                    area.width,
                    area.height,
                    SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
                )
                .is_ok()
            }
        }
    }

    fn windows() -> Result<Vec<HWND>> {
        unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
            // SAFETY: synchronous enumeration borrows the vector in windows().
            unsafe { (&mut *(data.0 as *mut Vec<HWND>)).push(hwnd) };
            BOOL(1)
        }
        let mut windows = Vec::new();
        // SAFETY: the vector lives until the last synchronous callback returns.
        unsafe { EnumWindows(Some(collect), LPARAM(std::ptr::from_mut(&mut windows) as isize))? };
        Ok(windows)
    }

    fn on_monitor(hwnd: HWND, monitor: &Monitor) -> bool {
        // SAFETY: MonitorFromWindow also handles a minimized window's previous rectangle.
        unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) == monitor.handle }
    }

    pub fn return_windows(baseline: &Baseline, instance: &str) -> Result<(u32, u32)> {
        // SAFETY: Save and restore only the calling worker's DPI context.
        let dpi = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        ensure!(!dpi.0.is_null(), "cannot read physical window coordinates");
        let _dpi = Dpi(dpi);
        let target = baseline.check(instance)?;
        let source = Monitor::at(target.x, target.y, Some(&target)).context("extension monitor mismatch")?;
        let primary = Monitor::at(0, 0, None).context("no primary monitor")?;
        // SAFETY: read-only query of the interactive process ID.
        let me = identity(unsafe { GetCurrentProcessId() }).context("cannot verify local token")?;
        let mut pending = Vec::new();
        let mut left = 0;
        let start = Instant::now();
        for hwnd in windows()? {
            if !on_monitor(hwnd, &source) {
                continue;
            }
            let Some(owner) = application(hwnd) else { continue };
            let Some(pos) = position(hwnd, &source) else { continue };
            let Some(area) = destination(pos.area, source.bounds, primary.work, pos.maximized) else {
                continue;
            };
            if start.elapsed() >= Duration::from_millis(1500) || identity(owner.0).as_ref() != Some(&me) {
                left += 1;
                continue;
            }
            // Guard against a reused DISPLAYn, a replaced HWND or a drag to
            // another screen since enumeration. Never retry a stale move.
            ensure!(
                baseline.check(instance)? == target,
                "extension changed during window return"
            );
            if application(hwnd) != Some(owner) || !on_monitor(hwnd, &source) || position(hwnd, &source) != Some(pos) {
                continue;
            }
            if move_to(hwnd, pos, area, &primary) {
                pending.push((hwnd, owner));
            } else {
                left += 1;
            }
        }
        let sent = pending.len();
        let deadline = Instant::now() + Duration::from_millis(350);
        loop {
            pending.retain(|&(hwnd, owner)| {
                application(hwnd) != Some(owner)
                    || !position(hwnd, &primary).is_some_and(|p| {
                        p.area.mostly_on(primary.bounds) && (p.minimized.is_some() || on_monitor(hwnd, &primary))
                    })
            });
            if pending.is_empty() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(((sent - pending.len()) as u32, left + pending.len() as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: Rect = Rect {
        x: 0,
        y: 40,
        width: 1200,
        height: 760,
    };
    const EXT: Rect = Rect {
        x: -1600,
        y: -100,
        width: 1600,
        height: 900,
    };

    #[test]
    fn keeps_other_screens_mirrors_and_even_splits_untouched() {
        let window = Rect {
            x: -200,
            y: 90,
            width: 400,
            height: 200,
        };
        assert_eq!(destination(window, EXT, PRIMARY, false), None);
        assert_eq!(destination(Rect { x: -199, ..window }, EXT, PRIMARY, false), None);
        assert_eq!(destination(Rect { x: 500, ..window }, EXT, PRIMARY, false), None);
        assert_eq!(destination(Rect { x: 100, ..window }, PRIMARY, PRIMARY, false), None);
        assert_eq!(
            destination(Rect { x: -201, ..window }, EXT, PRIMARY, false).unwrap().x,
            800
        );
        assert_eq!(destination(Rect { x: 0, ..window }, EXT, PRIMARY, false), None);
        assert_eq!(destination(Rect { x: i32::MAX, ..window }, EXT, PRIMARY, false), None);
    }

    #[test]
    fn maps_negative_origins_into_the_primary_work_area_and_preserves_alignment() {
        let window = Rect {
            x: -1000,
            y: 250,
            width: 400,
            height: 200,
        };
        assert_eq!(
            destination(window, EXT, PRIMARY, false),
            Some(Rect {
                x: 400,
                y: 320,
                ..window
            })
        );
        assert_eq!(
            destination(
                Rect {
                    x: -1600,
                    y: -100,
                    ..window
                },
                EXT,
                PRIMARY,
                false
            ),
            Some(Rect { x: 0, y: 40, ..window })
        );
        assert_eq!(
            destination(
                Rect {
                    x: -400,
                    y: 600,
                    ..window
                },
                EXT,
                PRIMARY,
                false
            ),
            Some(Rect {
                x: 800,
                y: 600,
                ..window
            })
        );
        assert_eq!(destination(window, EXT, PRIMARY, true), Some(PRIMARY));
    }

    #[test]
    fn large_windows_fit_and_a_barely_touching_corner_does_not_move() {
        assert_eq!(destination(EXT, EXT, PRIMARY, false), Some(PRIMARY));
        let window = Rect {
            x: -360,
            y: 760,
            width: 400,
            height: 200,
        };
        assert_eq!(destination(window, EXT, PRIMARY, false), None);
        assert_eq!(destination(Rect { width: 0, ..window }, EXT, PRIMARY, false), None);
        assert_eq!(destination(EXT, EXT, Rect { width: 0, ..PRIMARY }, true), None);
    }
}

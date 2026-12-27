//! A local, time-limited safety check. The caller validates the physical
//! primary display and independently enforces the same deadline.

use std::time::Instant;

const KEEP: usize = 1001;
const CANCEL: usize = 1002;

fn seconds_left(deadline: Instant, now: Instant, cancelled: bool) -> Option<u64> {
    let remaining = deadline.saturating_duration_since(now);
    (!cancelled && !remaining.is_zero()).then_some(
        remaining
            .as_secs()
            .saturating_add(u64::from(remaining.subsec_nanos() != 0)),
    )
}

/// For a BN_CLICKED notification the high word is zero and the low word
/// is the control ID. Menus, accelerators and unrelated controls cannot
/// confirm the check.
fn button_choice(command: usize, sender: isize, keep: isize, cancel: isize) -> Option<bool> {
    match (command, sender) {
        (_, 0) => None,
        (KEEP, hwnd) if hwnd == keep => Some(true),
        (CANCEL, hwnd) if hwnd == cancel => Some(false),
        _ => None,
    }
}

fn countdown(chinese: bool, seconds: u64) -> String {
    if chinese {
        format!("如果不点“保留”，Meldow 将在 {seconds} 秒后关闭扩展屏，并恢复原来的屏幕排列。")
    } else {
        let unit = if seconds == 1 { "second" } else { "seconds" };
        format!(
            "Unless you choose Keep, Meldow will turn off the extended display and restore your layout in {seconds} {unit}."
        )
    }
}

#[cfg(windows)]
pub use native::confirm;

#[cfg(windows)]
mod native {
    use super::*;
    use anyhow::{Result, ensure};
    use std::sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    };
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
            Graphics::Gdi::{COLOR_BTNFACE, CreateFontIndirectW, DeleteObject, GetSysColorBrush, HFONT},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                HiDpi::{
                    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                    GetDpiForWindow, SetThreadDpiAwarenessContext, SystemParametersInfoForDpi,
                },
                WindowsAndMessaging::*,
            },
        },
        core::{HSTRING, PCWSTR, w},
    };

    const CLASS: PCWSTR = w!("MeldowDisplayConfirmation");
    const COUNTDOWN: usize = 1003;
    const QUESTION: usize = 1004;
    const ACCEPTED: isize = 1;
    const REJECTED: isize = -1;

    extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: this procedure operates only on its own window. User data
        // contains a decision code, never an externally supplied pointer.
        unsafe {
            let decision = match message {
                WM_COMMAND => {
                    let child = |id| GetDlgItem(Some(hwnd), id).map_or(0, |control| control.0 as isize);
                    button_choice(wp.0, lp.0, child(KEEP as i32), child(CANCEL as i32))
                }
                // WM_DISPLAYCHANGE can be the delayed announcement of our own
                // monitor. The lease checks the actual paths while we wait.
                WM_CLOSE | WM_ENDSESSION | WM_DPICHANGED => Some(false),
                // The primary screen must remain the only place to confirm.
                WM_SYSCOMMAND if wp.0 & 0xfff0 != SC_CLOSE as usize => return LRESULT(0),
                WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
                _ => return DefWindowProcW(hwnd, message, wp, lp),
            };
            if let Some(keep) = decision {
                let result = if keep && IsWindowVisible(hwnd).as_bool() {
                    ACCEPTED
                } else {
                    REJECTED
                };
                if GetWindowLongPtrW(hwnd, GWLP_USERDATA) == 0 || result == REJECTED {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, result);
                }
            }
            LRESULT(0)
        }
    }

    struct Dpi(DPI_AWARENESS_CONTEXT);
    impl Drop for Dpi {
        fn drop(&mut self) {
            // SAFETY: restore the previous context of this same worker.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }

    struct Prompt {
        hwnd: HWND,
        font: HFONT,
    }

    impl Drop for Prompt {
        fn drop(&mut self) {
            // SAFETY: destroy the owned window, including its children and
            // timer, before releasing the font selected by those controls.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
                if !self.font.is_invalid() {
                    let _ = DeleteObject(self.font.into());
                }
            }
        }
    }

    /// Run on a dedicated interactive thread. No default button, keyboard
    /// focus, global input hook or desktop capture is needed.
    pub fn confirm(chinese: bool, deadline: Instant, cancelled: Arc<AtomicBool>) -> Result<bool> {
        let left = || seconds_left(deadline, Instant::now(), cancelled.load(Ordering::Acquire));
        let Some(initial) = left() else { return Ok(false) };
        // SAFETY: these queries use a predefined DPI context and a live,
        // correctly sized RECT. SPI_GETWORKAREA selects the primary screen.
        let (_dpi, instance, work) = unsafe {
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            // A previous context of DPI_AWARENESS_CONTEXT_UNAWARE (-1) is valid.
            ensure!(!previous.0.is_null(), "cannot use the primary display DPI");
            let guard = Dpi(previous);
            let mut work = RECT::default();
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(std::ptr::from_mut(&mut work).cast()),
                Default::default(),
            )?;
            (guard, HINSTANCE(GetModuleHandleW(None)?.0), work)
        };

        static REGISTERED: OnceLock<bool> = OnceLock::new();
        // SAFETY: the class name and procedure last for this process's lifetime.
        let registered = REGISTERED.get_or_init(|| unsafe {
            RegisterClassW(&WNDCLASSW {
                hInstance: instance,
                lpszClassName: CLASS,
                lpfnWndProc: Some(procedure),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
                ..Default::default()
            }) != 0
        });
        ensure!(*registered, "cannot register the display confirmation window");

        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let title = if chinese {
            w!("检查扩展屏 — Meldow Test")
        } else {
            w!("Check displays — Meldow Test")
        };
        // SAFETY: this thread creates and owns the hidden window. Obtain its
        // actual per-monitor DPI before sizing or showing any controls.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                CLASS,
                title,
                style,
                work.left,
                work.top,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        let mut prompt = Prompt {
            hwnd,
            font: HFONT::default(),
        };
        // SAFETY: all native handles belong to the live prompt. Each system
        // query writes only to a local value of the expected type and size.
        let (dpi, bounds) = unsafe {
            let dpi = GetDpiForWindow(hwnd);
            ensure!(dpi != 0, "display confirmation window has no DPI");
            let mut metrics = NONCLIENTMETRICSW {
                cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
                ..Default::default()
            };
            SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some(std::ptr::from_mut(&mut metrics).cast()),
                0,
                dpi,
            )?;
            prompt.font = CreateFontIndirectW(&metrics.lfMessageFont);
            ensure!(!prompt.font.is_invalid(), "cannot create the display confirmation font");
            let mut rect = RECT {
                right: 448 * dpi as i32 / 96,
                bottom: 170 * dpi as i32 / 96,
                ..Default::default()
            };
            AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi)?;
            (dpi, rect)
        };

        let px = |dip: i32| (dip * dpi as i32 + 48) / 96;
        let child = |class: PCWSTR, id: usize, label: &str, (x, y, w, h)| -> Result<HWND> {
            // SAFETY: the child ID occupies the documented hMenu slot.
            // CreateWindowExW copies the caption, and the font outlives the child.
            unsafe {
                let control = CreateWindowExW(
                    Default::default(),
                    class,
                    &HSTRING::from(label),
                    WS_CHILD | WS_VISIBLE,
                    px(x),
                    px(y),
                    px(w),
                    px(h),
                    Some(hwnd),
                    Some(HMENU(id as _)),
                    Some(instance),
                    None,
                )?;
                SendMessageW(control, WM_SETFONT, Some(WPARAM(prompt.font.0 as usize)), None);
                Ok(control)
            }
        };
        let question = if chinese {
            "请确认主屏和其他屏幕都能正常显示。"
        } else {
            "Are all your screens working normally?"
        };
        child(w!("STATIC"), QUESTION, question, (22, 20, 404, 26))?;
        let counter = child(w!("STATIC"), COUNTDOWN, &countdown(chinese, initial), (22, 48, 404, 62))?;
        child(
            w!("BUTTON"),
            CANCEL,
            if chinese { "取消" } else { "Cancel" },
            (222, 118, 96, 32),
        )?;
        child(
            w!("BUTTON"),
            KEEP,
            if chinese { "保留" } else { "Keep" },
            (330, 118, 96, 32),
        )?;

        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        ensure!(
            width <= work.right - work.left && height <= work.bottom - work.top,
            "display confirmation cannot fit the primary screen"
        );
        let x = work.left + (work.right - work.left - width) / 2;
        let y = work.top + (work.bottom - work.top - height) / 2;
        if left().is_none() {
            return Ok(false);
        }
        // SAFETY: the prompt owns this timer and its children. Only messages
        // for this window or its descendants are dispatched. The timer wakes
        // the worker to check cancellation; it does not measure elapsed time.
        unsafe {
            ensure!(
                SetTimer(Some(hwnd), 1, 80, None) != 0,
                "cannot start the display confirmation timer"
            );
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            let mut previous = initial;
            let mut message = MSG::default();
            while let Some(seconds) = left() {
                let decision = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                if decision != 0 {
                    return Ok(decision == ACCEPTED && left().is_some());
                }
                if previous != seconds {
                    SetWindowTextW(counter, &HSTRING::from(countdown(chinese, seconds)))?;
                    previous = seconds;
                }
                if GetMessageW(&mut message, Some(hwnd), 0, 0).0 <= 0 {
                    return Ok(false);
                }
                if !(WM_KEYFIRST..=WM_KEYLAST).contains(&message.message) {
                    DispatchMessageW(&message);
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_monotonic_deadline_and_cancellation_override_any_pending_click() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(15);
        assert_eq!(seconds_left(deadline, start, false), Some(15));
        assert_eq!(
            seconds_left(deadline, start + Duration::from_millis(999), false),
            Some(15)
        );
        assert_eq!(seconds_left(deadline, start + Duration::from_secs(1), false), Some(14));
        assert_eq!(
            seconds_left(deadline, deadline - Duration::from_nanos(1), false),
            Some(1)
        );
        assert_eq!(seconds_left(deadline, deadline, false), None);
        assert_eq!(seconds_left(deadline, deadline + Duration::from_secs(1), false), None);
        assert_eq!(seconds_left(deadline, start, true), None);
    }

    #[test]
    fn only_matching_button_clicks_can_decide() {
        assert_eq!(button_choice(KEEP, 123, 123, 456), Some(true));
        assert_eq!(button_choice(CANCEL, 456, 123, 456), Some(false));
        assert_eq!(button_choice(KEEP, 0, 0, 456), None);
        assert_eq!(button_choice(KEEP, 456, 123, 456), None);
        assert_eq!(button_choice(KEEP | 1 << 16, 123, 123, 456), None);
        assert_eq!(button_choice(999, 123, 123, 456), None);
    }

    #[test]
    fn both_languages_explain_automatic_restoration() {
        assert!(countdown(true, 15).contains("15 秒后关闭扩展屏"));
        assert!(countdown(false, 15).contains("15 seconds"));
        assert!(countdown(false, 1).contains("1 second."));
    }
}

//! A window that the person drags over from another computer hangs on the
//! pointer here until they let go. The button is pressed over there, so there
//! is nothing to drag on this side: the window follows the pointer.
#[cfg(target_os = "macos")]
use super::macos as native;
use super::{Entry, Viewers};
use oink_foundation::window_share::WindowSession;
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// Short against a picture of a 144 Hz monitor.
const STEP: Duration = Duration::from_millis(4);

/// Follows from before the window exists until the person lets go. The thread
/// of the windows cannot do it: it is busy while it creates a web view, and
/// Windows shows the window before that is done. Someone who has let go before
/// this program heard of the window finds it in that place.
pub(crate) fn follow(app: &AppHandle, label: &str, session: &WindowSession) {
    let released = session.released.filter(|_| session.held.is_none());
    let Some(share) = session.held.or(released.map(|release| release.share)) else {
        return;
    };
    let source = session.geometry.rect;
    let mut hold = Hold {
        pointer: released.and_then(native::released),
        placed: None,
    };
    let app = app.clone();
    let label = label.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        // The last move may still take a few steps after the release.
        let mut patience = 25;
        while let Some(held) = is_held(&app, &label) {
            if let Some(point) = hold.wanted(held, native::pointer())
                && native::hang(&app, &label, point, share, source)
            {
                hold.placed = Some(point);
            }
            if !held && app.get_webview_window(&label).is_some() {
                if hold.placed == hold.pointer || patience == 0 {
                    crate::app::on_main(&app, move |app| let_go(app, &label));
                    return;
                }
                patience -= 1;
            }
            std::thread::sleep(STEP);
        }
    });
}

/// `None` once the window is gone.
fn is_held(app: &AppHandle, label: &str) -> Option<bool> {
    let registry = app.state::<Viewers>();
    let entries = registry.entries.lock().unwrap();
    entries.get(label).map(Entry::held)
}

/// The window stays where it is and becomes the active one, if its session
/// goes on and the system lets it.
fn let_go(app: &AppHandle, label: &str) {
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    native::lower(&window);
    let live = app
        .state::<Viewers>()
        .entries
        .lock()
        .unwrap()
        .get(label)
        .is_some_and(Entry::live);
    if live && let Err(error) = crate::shell::focus_window(&window) {
        tracing::warn!(%error, "could not activate the window that was let go of");
    }
}

/// Where the person held the window last, and where it was put last. Points
/// are in the units of the system, y down.
#[derive(Default)]
struct Hold {
    pointer: Option<(f64, f64)>,
    placed: Option<(f64, f64)>,
}

impl Hold {
    /// Where the window still has to go. Someone who lets go before it exists
    /// finds it in that place, not where the pointer is by then.
    fn wanted(&mut self, held: bool, pointer: Option<(f64, f64)>) -> Option<(f64, f64)> {
        if held || self.pointer.is_none() {
            self.pointer = pointer.or(self.pointer);
        }
        self.pointer.filter(|_| self.pointer != self.placed)
    }
}

/// The upper left corner of a window that hangs on the pointer: in the middle
/// of its title bar's height, at `share` of its width, but not on its buttons.
/// `ends` is the room that the pointer leaves free on the left and the right.
/// Like a window that is dragged here, it does not go above `top`, the upper
/// end of the monitor's free area.
pub(super) fn corner(pointer: (f64, f64), share: f64, width: f64, bar: f64, ends: (f64, f64), top: f64) -> (f64, f64) {
    let grip = (share * width).min(width - ends.1).max(ends.0);
    (pointer.0 - grip, (pointer.1 - bar / 2.).max(top))
}

/// The class of a held window, by which it is found before Tauri knows it.
#[cfg(windows)]
pub(crate) fn window_class(label: &str) -> String {
    format!("Meldow {} {label}", std::process::id())
}

#[cfg(windows)]
mod native {
    use super::{corner, window_class};
    use oink_foundation::window_share::{WindowRect, WindowRelease};
    use tauri::{AppHandle, WebviewWindow};
    use windows::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::{
                FindWindowW, GetClientRect, GetCursorPos, GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST, IsWindowVisible,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos,
            },
        },
    };
    use windows::core::HSTRING;

    /// The three buttons on the right, in CSS pixels.
    const ENDS: (f64, f64) = (12., 150.);

    pub(super) fn pointer() -> Option<(f64, f64)> {
        let mut point = POINT::default();
        // SAFETY: a read-only query with a local out-pointer.
        unsafe { GetCursorPos(&mut point) }.ok()?;
        Some((point.x.into(), point.y.into()))
    }

    pub(super) fn released(release: WindowRelease) -> Option<(f64, f64)> {
        Some((release.x, release.y))
    }

    /// `true` once the window is in its place. Its thread carries this out
    /// even while it creates the web view and runs nothing else.
    pub(super) fn hang(_: &AppHandle, label: &str, pointer: (f64, f64), share: f64, source: WindowRect) -> bool {
        find(label).is_some_and(|window| step(window, pointer, share, source))
    }

    pub(super) fn find(label: &str) -> Option<HWND> {
        // SAFETY: a lookup among the windows of the desktop.
        unsafe { FindWindowW(&HSTRING::from(window_class(label)), None) }.ok()
    }

    /// Its size is always the one for the monitor under the pointer. Windows
    /// gives a window the scale of the monitor that holds most of it, and
    /// another size with that. Placed by the size it has, it would change back
    /// and forth on the border of two scales.
    pub(super) fn step(window: HWND, pointer: (f64, f64), share: f64, source: WindowRect) -> bool {
        let point = POINT {
            x: pointer.0 as i32,
            y: pointer.1 as i32,
        };
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut same) = (0, 0);
        let (mut frame, mut client, mut inside) = (RECT::default(), RECT::default(), POINT::default());
        // SAFETY: queries with local buffers, and a move of this program's own
        // window. A window that is gone only fails them.
        unsafe {
            let under = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            if !GetMonitorInfoW(under, &mut monitor).as_bool()
                || GetDpiForMonitor(under, MDT_EFFECTIVE_DPI, &mut dpi, &mut same).is_err()
                || GetWindowRect(window, &mut frame).is_err()
                || GetClientRect(window, &mut client).is_err()
                || !ClientToScreen(window, &mut inside).as_bool()
            {
                return false;
            }
            let scale = f64::from(dpi) / 96.;
            let relative = f64::from(dpi) / f64::from(GetDpiForWindow(window));
            let border = |pixels: i32| (f64::from(pixels) * relative).round() as u32;
            let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
            let chrome = (border(width - client.right), border(height - client.bottom));
            let extent = |area: RECT| ((area.right - area.left) as u32, (area.bottom - area.top) as u32);
            let work = monitor.rcWork;
            let (size, _) = crate::shell::app_placement(
                0,
                crate::shell::app_picture(source, extent(monitor.rcMonitor), scale),
                extent(work),
                chrome,
                scale,
            );
            let size = ((size.0 + chrome.0) as i32, (size.1 + chrome.1) as i32);
            let (x, y) = corner(
                pointer,
                share,
                size.0.into(),
                border(inside.y - frame.top).into(),
                (ENDS.0 * scale, ENDS.1 * scale),
                work.top.into(),
            );
            let (x, y) = (x.round() as i32, y.round() as i32);
            let sized = size == (width, height);
            if sized && (x, y) == (frame.left, frame.top) && IsWindowVisible(window).as_bool() {
                return true;
            }
            // It appears in its final size.
            let mut flags = SWP_NOACTIVATE;
            if sized {
                flags |= SWP_SHOWWINDOW;
            }
            let _ = SetWindowPos(window, Some(HWND_TOPMOST), x, y, size.0, size.1, flags);
        }
        false
    }

    pub(super) fn lower(window: &WebviewWindow) {
        let Ok(window) = window.hwnd() else { return };
        // SAFETY: the live window of this thread changes its order only.
        let lowered = unsafe {
            SetWindowPos(
                window,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
        if let Err(error) = lowered {
            tracing::warn!(%error, "a window that was let go of stays above the others");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_lies_on_the_title_bar_at_every_scale() {
        for scale in [1., 1.5, 2.] {
            let (width, bar) = (1000. * scale, 32. * scale);
            let ends = (12. * scale, 150. * scale);
            // On the primary monitor, and on one to the left of and above it.
            for (pointer, top) in [((900., 500.), 0.), ((-1200., -700.), -1440.)] {
                let (x, y) = corner(pointer, 0.25, width, bar, ends, top);
                assert_eq!((pointer.0 - x, pointer.1 - y), (250. * scale, 16. * scale));
            }
        }
    }

    #[test]
    fn the_pointer_keeps_off_the_buttons_and_the_title_bar_below_a_menu_bar() {
        let left = |share, ends| 500. - corner((500., 300.), share, 800., 28., ends, 0.).0;
        // Buttons on the right, as on Windows, and on the left, as on a Mac.
        assert_eq!((left(0., (12., 150.)), left(1., (12., 150.))), (12., 650.));
        assert_eq!((left(0., (80., 12.)), left(1., (80., 12.))), (80., 788.));
        assert_eq!(corner((500., 0.), 0.5, 800., 28., (80., 12.), 37.).1, 37.);
    }

    #[test]
    fn the_window_follows_while_it_is_held_and_never_moves_afterwards() {
        let mut hold = Hold::default();
        let (first, second, away) = ((10., 20.), (30., 40.), (500., 600.));
        assert_eq!(hold.wanted(true, Some(first)), Some(first));
        hold.placed = Some(first);
        assert_eq!(hold.wanted(true, Some(first)), None);
        assert_eq!(hold.wanted(true, Some(second)), Some(second));
        // Let go before the window got there.
        assert_eq!(hold.wanted(false, Some(away)), Some(second));
        hold.placed = Some(second);
        assert_eq!(hold.wanted(false, Some(away)), None);
        // Let go before there was a window.
        let mut hold = Hold {
            pointer: Some(first),
            placed: None,
        };
        assert_eq!(hold.wanted(false, Some(away)), Some(first));
    }
}

/// A real window, as in the full-screen tests of the viewer.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::{native, window_class};
    use oink_foundation::window_share::WindowRect;
    use tao::{
        event_loop::EventLoopBuilder,
        platform::windows::{EventLoopBuilderExtWindows, WindowBuilderExtWindows},
        window::WindowBuilder,
    };
    use windows::Win32::{
        Foundation::LPARAM,
        UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetForegroundWindow, GetWindowLongW, HTCAPTION, IsWindowVisible, SendMessageW, WM_NCHITTEST,
            WS_EX_TOPMOST,
        },
    };

    #[test]
    fn a_held_window_appears_under_the_pointer_without_taking_the_focus() {
        let event_loop = EventLoopBuilder::new().with_any_thread(true).build();
        let label = "viewer-held";
        assert!(native::find(label).is_none());
        let _window = WindowBuilder::new()
            .with_window_classname(window_class(label))
            .with_visible(false)
            .with_focused(false)
            .build(&event_loop)
            .expect("test window");
        let window = native::find(label).expect("found by its class");
        let source = WindowRect {
            x: 0.,
            y: 0.,
            width: 640.,
            height: 400.,
        };
        for pointer in [(300., 200.), (420., 260.)] {
            // The last step finds nothing left to do.
            assert!((0..5).any(|_| native::step(window, pointer, 0.4, source)));
            let point = ((pointer.1 as isize) << 16) | pointer.0 as isize;
            // SAFETY: queries about the live window of this thread.
            unsafe {
                assert!(IsWindowVisible(window).as_bool());
                assert_ne!(GetForegroundWindow(), window);
                assert_ne!(GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0, 0);
                let hit = SendMessageW(window, WM_NCHITTEST, None, Some(LPARAM(point)));
                assert_eq!(hit.0, HTCAPTION as isize);
            }
        }
    }
}

//! Real windows of the test process, which never take the foreground.
use super::duplication::{DesktopState, Dpi, desktop_state};
use oink_foundation::window_share::{WindowInfo, WindowRect};
use std::{
    io::Write,
    sync::{OnceLock, mpsc},
    thread::JoinHandle,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostMessageW, PostQuitMessage,
            RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY,
            WNDCLASSW, WS_OVERLAPPEDWINDOW,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

pub(super) const TITLE: &str = "Meldow window test";
const CLASS: PCWSTR = w!("MeldowWindowTest");

/// The test runner hides what a passing test prints, but not this.
pub(super) fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// Without a desktop there is nothing to test, for example on a build machine
/// whose session is locked.
pub(super) fn desktop(test: &str) -> bool {
    let state = desktop_state();
    if state != DesktopState::Unlocked {
        note(&format!("SKIP: {test}: the desktop is {state:?}"));
    }
    state == DesktopState::Unlocked
}

extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: the messages of the test's own windows, on their own thread.
    unsafe {
        if message == WM_DESTROY {
            PostQuitMessage(0);
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

/// A window of the calling thread, shown without being activated.
pub(super) fn show(ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, area: (i32, i32, i32, i32), owner: Option<HWND>) -> HWND {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: CLASS,
            ..Default::default()
        };
        // SAFETY: the class name and the procedure are static.
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
    });
    let (x, y, width, height) = area;
    let title = HSTRING::from(TITLE);
    // SAFETY: a plain window of the registered class.
    unsafe {
        let hwnd = CreateWindowExW(ex, CLASS, &title, style, x, y, width, height, owner, None, None, None)
            .expect("test window");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        hwnd
    }
}

/// An application window on a thread that answers its messages.
pub(super) struct TestWindow {
    handle: isize,
    thread: Option<JoinHandle<()>>,
}

impl TestWindow {
    pub(super) fn open(x: i32, y: i32, width: i32, height: i32) -> Self {
        let (send, created) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _dpi = Dpi::enter().expect("physical pixels");
            let hwnd = show(WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW, (x, y, width, height), None);
            send.send(hwnd.0 as isize).expect("the test waits for its window");
            let mut message = MSG::default();
            // SAFETY: a local structure and the messages of this thread, until
            // its only window has been destroyed.
            unsafe {
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    DispatchMessageW(&message);
                }
            }
        });
        Self {
            handle: created.recv().expect("test window"),
            thread: Some(thread),
        }
    }

    pub(super) fn hwnd(&self) -> HWND {
        HWND(self.handle as _)
    }

    /// What the agent knows of a window that it only has the numbers of.
    pub(super) fn info(&self) -> WindowInfo {
        WindowInfo {
            id: self.handle as u32,
            pid: std::process::id() as i32,
            app_name: String::new(),
            title: String::new(),
            rect: WindowRect {
                x: 0.,
                y: 0.,
                width: 1.,
                height: 1.,
            },
        }
    }

    /// As a person closes it. Returns when it is gone.
    pub(super) fn close(&mut self) {
        if let Some(thread) = self.thread.take() {
            // SAFETY: a message for the test's own window.
            let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            let _ = thread.join();
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        self.close();
    }
}

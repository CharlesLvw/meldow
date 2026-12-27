//! Keep the interface alive when another message loop runs inside a redraw.
//!
//! Tao 0.37.1 redraws its windows from `WM_PAINT` and asserts that its hidden
//! event target gets none of its own meanwhile. An input method that takes the
//! focus, a screen reader or a call into another process waits in a message
//! loop of its own. That loop delivers the message and ends the process.
//!
//! Tao 0.38 accepts the message, but there a single click on the title bar of
//! a window without a system frame can end its dragging (tauri-apps/tao#1470).
//! Until one version has both right, the message waits for the redraw's end.

use std::cell::Cell;
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{RDW_INTERNALPAINT, RedrawWindow, ValidateRect},
    System::Threading::GetCurrentThreadId,
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{EnumThreadWindows, GetClassNameW, WM_NCDESTROY, WM_PAINT},
    },
};
use windows::core::BOOL;

const EVENT_TARGET_CLASS: &str = "Tao Thread Event Target";
const SUBCLASS: usize = 0x4f49_5244;
// Which of Tao's windows the subclass sits on.
const WINDOW: usize = 0;
const EVENT_TARGET: usize = 1;

thread_local! {
    static REDRAWING: Cell<bool> = const { Cell::new(false) };
    /// The event target, while its message waits.
    static WAITING: Cell<Option<isize>> = const { Cell::new(None) };
}

/// For each of Tao's windows, on the UI thread, while it is hidden.
pub fn prepare(window: &tauri::WebviewWindow) -> tauri::Result<()> {
    guard(HWND(window.hwnd()?.0)).map_err(|error| std::io::Error::other(error).into())
}

fn guard(window: HWND) -> windows::core::Result<()> {
    // SAFETY: `window` belongs to this thread, as do all windows visited here.
    // Installing the same subclass again changes nothing.
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(guard_event_target), LPARAM(0));
        SetWindowSubclass(window, Some(window_proc), SUBCLASS, WINDOW).ok()
    }
}

unsafe extern "system" fn guard_event_target(window: HWND, _: LPARAM) -> BOOL {
    let mut class = [0; 64];
    // SAFETY: a live window of this thread and a buffer of the stated length.
    let length = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    if class[..length].iter().copied().eq(EVENT_TARGET_CLASS.encode_utf16()) {
        // SAFETY: as in `guard`.
        let _ = unsafe { SetWindowSubclass(window, Some(window_proc), SUBCLASS, EVENT_TARGET) };
    }
    true.into()
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    kind: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        // SAFETY: remove only this subclass; the destruction continues below.
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(window_proc), id) };
    }
    // SAFETY: the unchanged message continues down this window's subclass chain.
    let next = || unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message != WM_PAINT {
        return next();
    }
    if REDRAWING.replace(true) {
        if kind != EVENT_TARGET {
            return next();
        }
        WAITING.set(Some(hwnd.0 as isize));
        // SAFETY: this window's own message, which ends once the window counts as painted.
        let _ = unsafe { ValidateRect(Some(hwnd), None) };
        return LRESULT(0);
    }
    let result = next();
    REDRAWING.set(false);
    if let Some(event_target) = WAITING.take() {
        // SAFETY: asks for the message again; a window destroyed meanwhile only fails the call.
        let _ = unsafe { RedrawWindow(Some(HWND(event_target as _)), None, None, RDW_INTERNALPAINT) };
    }
    result
}

/// A real event loop with real windows. Needs an interactive desktop session,
/// as the full-screen tests of the viewer do.
#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::time::{Duration, Instant};
    use tao::{
        event::Event,
        event_loop::{ControlFlow, EventLoop, EventLoopBuilder},
        platform::{
            run_return::EventLoopExtRunReturn,
            windows::{EventLoopBuilderExtWindows, WindowExtWindows},
        },
        window::{Window, WindowBuilder},
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendNotifyMessageW, WM_APP,
    };

    const FROM_OUTSIDE: u32 = WM_APP + 77;
    const ROUNDS: usize = 20;

    thread_local! {
        static ANSWERING: Cell<bool> = const { Cell::new(false) };
    }

    /// The part of an input method or a screen reader: something outside sends
    /// a message while the window is redrawn, and the answer takes a message
    /// loop of its own, in which paint messages go on.
    unsafe extern "system" fn asked_during_the_redraw(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if message == WM_PAINT && !ANSWERING.get() {
            let window = hwnd.0 as isize;
            // SAFETY: a message without pointers. It waits until this thread looks for messages.
            let sent = move || unsafe { SendNotifyMessageW(HWND(window as _), FROM_OUTSIDE, WPARAM(0), LPARAM(0)) };
            std::thread::spawn(sent).join().unwrap().unwrap();
        }
        if message == FROM_OUTSIDE {
            ANSWERING.set(true);
            let mut waiting = MSG::default();
            for _ in 0..8 {
                // SAFETY: a valid out-pointer, and only messages of this thread.
                unsafe {
                    if !PeekMessageW(&mut waiting, None, WM_PAINT, WM_PAINT, PM_REMOVE).as_bool() {
                        break;
                    }
                    DispatchMessageW(&waiting);
                }
            }
            ANSWERING.set(false);
            return LRESULT(0);
        }
        // SAFETY: the unchanged message continues down this window's subclass chain.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    fn test_window(event_loop: &EventLoop<()>, guarded: bool) -> Window {
        let window = WindowBuilder::new()
            .with_focused(false)
            .build(event_loop)
            .expect("test window");
        let hwnd = HWND(window.hwnd() as _);
        // SAFETY: this thread's own window.
        assert!(unsafe { SetWindowSubclass(hwnd, Some(asked_during_the_redraw), 1, 0) }.as_bool());
        if guarded {
            guard(hwnd).unwrap();
        }
        window
    }

    /// Returns the completed redraws, or Tao's panic. Tao looks for messages
    /// during the redraw of one window only when there is another one.
    fn redraw(guarded: bool) -> std::thread::Result<usize> {
        let mut event_loop = EventLoopBuilder::new().with_any_thread(true).build();
        let windows = [(); 2].map(|()| test_window(&event_loop, guarded));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut rounds = 0;
        catch_unwind(AssertUnwindSafe(|| {
            event_loop.run_return(|event, _, control_flow| {
                if matches!(event, Event::RedrawEventsCleared) {
                    rounds += 1;
                    windows.iter().for_each(Window::request_redraw);
                }
                *control_flow = if rounds >= ROUNDS || Instant::now() >= deadline {
                    ControlFlow::Exit
                } else {
                    ControlFlow::WaitUntil(deadline)
                };
            })
        }))
        .map(|_| rounds)
    }

    #[test]
    fn a_message_loop_inside_a_redraw_does_not_end_the_interface() {
        let fault = redraw(false).expect_err("Tao no longer has the fault: this module can go");
        let fault = fault.downcast_ref::<&str>().copied().unwrap_or_default();
        assert!(fault.contains("flush_paint_messages"), "another fault: {fault}");

        assert_eq!(redraw(true).unwrap(), ROUNDS);
    }
}

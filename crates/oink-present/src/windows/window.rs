//! The picture's own child window. It only shows pixels: it is disabled, so the
//! mouse goes to the page underneath and the viewer keeps focus and activation.
//!
//! The page's windows belong to the browser's process. `HTTRANSPARENT` hands a
//! message on only within one thread: answered here, both threads leave the
//! message to the other one, and on Windows 10 a single click in the picture
//! then blocks the title bar, the toolbar and all other input of the viewer.

use super::Command;
use super::cursor::{CursorWindow, UPDATE_CURSOR};
use super::software::Bitmap;
use crate::{CursorOverlay, Rect};
use anyhow::{Context, Result, bail};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRectRgn, DeleteObject, EndPaint, GetUpdateRect, HBRUSH, InvalidateRect, PAINTSTRUCT,
    RDW_INVALIDATE, RDW_NOCHILDREN, RDW_UPDATENOW, RedrawWindow, SetWindowRgn, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GWL_EXSTYLE, GWLP_USERDATA, GetClientRect, GetQueueStatus, GetWindowLongPtrW,
    GetWindowThreadProcessId, HWND_TOP, IDC_ARROW, LWA_ALPHA, LoadCursorW, PostMessageW, QS_INPUT, RegisterClassExW,
    SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT, SW_HIDE, SW_SHOWNA, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, WM_APP, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED_AFTERPARENT,
    WM_ERASEBKGND, WM_NCDESTROY, WM_PAINT, WM_SHOWWINDOW, WM_SIZE, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_DISABLED,
    WS_EX_LAYERED, WS_EX_NOPARENTNOTIFY,
};
use windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("MeldowExtendedDisplayPicture");
const UPDATE_CLIP: u32 = WM_APP + 2;
const PREPARE_SOFTWARE: u32 = WM_APP + 3;
const PAINT_SOFTWARE: u32 = WM_APP + 4;
const UNCLIPPED: i32 = -1;

/// The window procedure owns one reference through the window's user data and
/// clears the flag when the window goes.
struct Shared {
    alive: AtomicBool,
    preparing_software: AtomicBool,
    paint_pending: AtomicBool,
    gpu_repaint: OnceLock<mpsc::Sender<Command>>,
    clip: AtomicI32,
    cursor: Option<CursorWindow>,
    bitmap: Mutex<Option<Arc<Bitmap>>>,
}

impl Shared {
    // One wakeup per damaged GPU surface, independent of how many exposure
    // events arrive before the presenter can consume it.
    fn request_gpu_repaint(&self) {
        if let Some(sender) = self.gpu_repaint.get()
            && !self.paint_pending.swap(true, Ordering::AcqRel)
        {
            let _ = sender.send(Command::Repaint);
        }
    }
}

pub(crate) struct PictureWindow {
    hwnd: isize,
    shared: Arc<Shared>,
    refresh_hz: AtomicU32,
}

impl PictureWindow {
    /// Creates the hidden window as a child of `parent`. Call on the thread
    /// that owns `parent`; that thread's message loop serves this window too.
    pub fn create(parent: isize) -> Result<Self> {
        // SAFETY: no arguments; the returned handle is this module's, valid for the process lifetime.
        let module = unsafe { GetModuleHandleW(None) }.context("module handle is unavailable")?;
        let instance = HINSTANCE(module.0);
        static CLASS: OnceLock<bool> = OnceLock::new();
        let registered = *CLASS.get_or_init(|| {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_procedure),
                hInstance: instance,
                // SAFETY: a null instance with a predefined identifier loads a system cursor.
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
                // No background brush: the swap chain covers every pixel.
                hbrBackground: HBRUSH::default(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `class` is fully initialized and its strings are static.
            unsafe { RegisterClassExW(&class) != 0 }
        });
        if !registered {
            bail!("the picture window class could not be registered");
        }
        // As large as the viewer from the start: the first picture is then
        // drawn at a real size even if it arrives before the first placement.
        let (width, height) = client_size(parent).unwrap_or((1, 1));
        // SAFETY: the class is registered, `parent` is the caller's live window on this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                CLASS_NAME,
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS | WS_DISABLED,
                0,
                0,
                width.max(1) as i32,
                height.max(1) as i32,
                Some(HWND(parent as _)),
                None,
                Some(instance),
                None,
            )
        }
        .context("the picture window could not be created")?;
        let cursor = match CursorWindow::create(hwnd) {
            Ok(cursor) => Some(cursor),
            Err(error) => {
                tracing::debug!(%error, "the separate cursor is unavailable");
                None
            }
        };
        let shared = Arc::new(Shared {
            alive: AtomicBool::new(true),
            preparing_software: AtomicBool::new(false),
            paint_pending: AtomicBool::new(false),
            gpu_repaint: OnceLock::new(),
            bitmap: Mutex::default(),
            clip: AtomicI32::new(UNCLIPPED),
            cursor,
        });
        // SAFETY: the window was just created on this thread; its procedure
        // takes this reference back when the window is destroyed.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::into_raw(Arc::clone(&shared)) as isize) };
        Ok(Self {
            hwnd: hwnd.0 as isize,
            shared,
            refresh_hz: AtomicU32::new(0),
        })
    }

    pub fn set_refresh_hz(&self, hz: u32) {
        self.refresh_hz.store(hz, Ordering::Relaxed);
    }

    pub fn refresh_hz(&self) -> u32 {
        self.refresh_hz.load(Ordering::Relaxed)
    }

    pub fn handle(&self) -> isize {
        self.hwnd
    }

    /// The thread that owns the window, while it exists.
    pub fn thread(&self) -> Option<u32> {
        let hwnd = self.hwnd()?;
        // SAFETY: querying a window handle has no preconditions; a stale one yields 0.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
        (thread != 0).then_some(thread)
    }

    fn hwnd(&self) -> Option<HWND> {
        self.shared
            .alive
            .load(Ordering::Acquire)
            .then_some(HWND(self.hwnd as _))
    }

    pub fn cursor_available(&self) -> bool {
        self.hwnd().is_some() && self.shared.cursor.is_some()
    }

    pub fn set_cursor(&self, cursor: Option<CursorOverlay>) {
        if let Some((window, overlay)) = self.hwnd().zip(self.shared.cursor.as_ref()) {
            overlay.set_cursor(window, cursor);
        }
    }

    pub(super) fn enable_gpu_repaint(&self, sender: mpsc::Sender<Command>) {
        let _ = self.shared.gpu_repaint.set(sender);
    }

    pub(super) fn take_gpu_repaint(&self) {
        self.shared.paint_pending.store(false, Ordering::Release);
    }

    pub(super) fn repaint(&self) {
        let Some(hwnd) = self.hwnd() else { return };
        if self.shared.gpu_repaint.get().is_some() {
            self.shared.request_gpu_repaint();
        } else {
            let _ = self.queue_software_paint(hwnd);
        }
    }

    /// Only the software presenter needs a redirected GDI surface. Ask
    /// the owner while the picture is still hidden and before sending Ready.
    pub(super) fn prepare_software_surface(&self) -> Result<()> {
        let hwnd = self.hwnd().context("the picture window is gone")?;
        self.shared.preparing_software.store(true, Ordering::Release);
        let mut result = 0;
        // SAFETY: only a private message with no pointers goes to the window
        // owner. The sender runs on the presenter thread and holds no locks.
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                PREPARE_SOFTWARE,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                2000,
                Some(&mut result),
            )
        };
        self.shared.preparing_software.store(false, Ordering::Release);
        if sent.0 == 0 || result != 1 || self.hwnd().is_none() {
            bail!("the software picture surface could not be prepared");
        }
        Ok(())
    }

    // The last CPU picture survives an uncover, a resize or a move even if
    // the window is static and no new video samples arrive.
    pub(super) fn publish(&self, bitmap: Bitmap) -> Result<()> {
        let hwnd = self.hwnd().context("the picture window is gone")?;
        *super::lock(&self.shared.bitmap) = Some(Arc::new(bitmap));
        self.queue_software_paint(hwnd)
    }

    fn queue_software_paint(&self, hwnd: HWND) -> Result<()> {
        // A busy front window can keep winning ordinary WM_PAINT selection.
        // Queue one turn per picture, replacing its frame until that turn.
        if !self.shared.paint_pending.swap(true, Ordering::AcqRel) {
            // SAFETY: no pointers cross threads. The owner reads the cached frame.
            if let Err(error) = unsafe { PostMessageW(Some(hwnd), PAINT_SOFTWARE, WPARAM(0), LPARAM(0)) } {
                self.shared.paint_pending.store(false, Ordering::Release);
                // SAFETY: request a normal repaint if the posted queue is full.
                if !unsafe { InvalidateRect(Some(hwnd), None, false) }.as_bool() {
                    return Err(error).context("the software picture could not be queued");
                }
            }
        }
        Ok(())
    }

    pub fn picture_size(&self, size: (u32, u32)) {
        if let Some((window, overlay)) = self.hwnd().zip(self.shared.cursor.as_ref()) {
            overlay.picture_size(window, size);
        }
    }

    /// Moves the window to `rect` above its siblings and shows or hides it.
    /// A hidden window keeps its place and size, so pictures drawn meanwhile
    /// are right when it appears. Safe from any thread: both requests are
    /// queued to the owning thread.
    pub fn place(&self, rect: Rect, visible: bool) {
        let Some(hwnd) = self.hwnd() else {
            return;
        };
        if rect.width > 0 && rect.height > 0 {
            // SAFETY: the handle is this live window's; a window destroyed meanwhile only fails the call.
            let moved = unsafe {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                )
            };
            if let Err(error) = moved {
                tracing::debug!(%error, "picture window could not be placed");
            }
        }
        self.show(visible && rect.width > 0 && rect.height > 0);
    }

    /// Keep the surface and cursor coordinates stable as the controls appear.
    pub fn clip_height(&self, height: Option<i32>) {
        let height = height.unwrap_or(UNCLIPPED);
        if let Some(hwnd) = self.hwnd()
            && self.shared.clip.swap(height, Ordering::AcqRel) != height
        {
            // SAFETY: no pointers cross threads. The owner reads the latest height.
            let _ = unsafe { PostMessageW(Some(hwnd), UPDATE_CLIP, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Hides the window where it is.
    pub fn hide(&self) {
        self.show(false);
    }

    fn show(&self, visible: bool) {
        if let Some(hwnd) = self.hwnd() {
            // Shown without activation: the viewer window keeps the focus.
            // SAFETY: as in `place`; the request is posted, never waited for.
            let _ = unsafe { ShowWindowAsync(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) };
        }
    }

    /// The window's size in pixels; `None` once it no longer exists.
    pub fn client_size(&self) -> Option<(u32, u32)> {
        client_size(self.hwnd()?.0 as isize)
    }
}

impl Drop for PictureWindow {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd() {
            // The owning thread destroys the window when it handles the message.
            // SAFETY: posting to a window handle is safe from any thread.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
}

/// The client size of `hwnd` in pixels, if the window exists.
pub(super) fn client_size(hwnd: isize) -> Option<(u32, u32)> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid out-pointer; an invalid handle only fails the call.
    unsafe { GetClientRect(HWND(hwnd as _), &mut rect) }.ok()?;
    Some((
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    ))
}

extern "system" fn window_procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_ERASEBKGND => LRESULT(1),
        // A minimized window can return at exactly the old size. Moving it
        // to a new display can also leave the viewport dimensions unchanged.
        WM_SHOWWINDOW | WM_DISPLAYCHANGE | WM_DPICHANGED_AFTERPARENT => {
            // SAFETY: this procedure owns hwnd. The invalidated region is
            // painted once the window becomes visible, never on a timer.
            unsafe {
                if message != WM_SHOWWINDOW || wparam.0 != 0 {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        WM_PAINT => {
            let state = shared_for_message(hwnd);
            let bitmap = state.as_ref().and_then(|s| super::lock(&s.bitmap).clone());
            if let Some(bitmap) = bitmap
                && let Some(client) = client_size(hwnd.0 as isize)
            {
                let mut paint = PAINTSTRUCT::default();
                // SAFETY: this window is servicing WM_PAINT on its own thread.
                unsafe {
                    let dc = BeginPaint(hwnd, &mut paint);
                    if !dc.is_invalid() {
                        bitmap.paint(dc, client);
                    }
                    let _ = EndPaint(hwnd, &paint);
                }
            } else {
                // A flip-discard back buffer cannot be used as the retained
                // frame. Validate real damage before asking the D3D thread
                // to blit its last decoded texture. Ignore internal paint
                // messages without damage, and coalesce repeated invalidations.
                // SAFETY: this is the window's own WM_PAINT callback.
                let damaged = unsafe {
                    let damaged = GetUpdateRect(hwnd, None, false).as_bool();
                    let _ = ValidateRect(Some(hwnd), None);
                    damaged
                };
                if damaged && let Some(state) = state {
                    state.request_gpu_repaint();
                }
            }
            LRESULT(0)
        }
        PAINT_SOFTWARE => {
            // Disarm before drawing, so a frame arriving during the blit
            // can request another turn at the back of the owner's queue.
            if shared_for_message(hwnd).is_some_and(|state| state.paint_pending.swap(false, Ordering::AcqRel)) {
                let mut flags = RDW_INVALIDATE | RDW_NOCHILDREN;
                // Posted messages precede hardware input. If a click, drag or
                // key is waiting, leave this blit to ordinary WM_PAINT.
                // SAFETY: checks the current thread's queue without dispatching.
                if unsafe { GetQueueStatus(QS_INPUT) } >> 16 == 0 {
                    flags |= RDW_UPDATENOW;
                }
                // SAFETY: the owner may enter WM_PAINT here. No locks are held.
                if !unsafe { RedrawWindow(Some(hwnd), None, None, flags) }.as_bool() {
                    // SAFETY: request a normal repaint on this same window.
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
            }
            LRESULT(0)
        }
        PREPARE_SOFTWARE => {
            // Only an armed picture window may change its style. Ignore a
            // delayed message sent to a handle since reused by another viewer.
            if !shared_for_message(hwnd).is_some_and(|state| state.preparing_software.swap(false, Ordering::AcqRel)) {
                return LRESULT(0);
            }
            match redirect_software(hwnd) {
                Ok(()) => LRESULT(1),
                Err(error) => {
                    tracing::warn!(%error, "software picture redirection failed");
                    LRESULT(0)
                }
            }
        }
        UPDATE_CLIP => {
            if let Some(state) = shared_for_message(hwnd) {
                apply_clip(hwnd, state.clip.load(Ordering::Acquire));
            }
            LRESULT(0)
        }
        UPDATE_CURSOR | WM_SIZE => {
            if let Some(state) = shared_for_message(hwnd)
                && let Some(cursor) = &state.cursor
            {
                if message == UPDATE_CURSOR {
                    cursor.apply(hwnd);
                } else {
                    cursor.window_resized(hwnd);
                }
            }
            if message == UPDATE_CURSOR {
                LRESULT(0)
            } else {
                // SAFETY: retaining the picture window's normal size handling.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
        WM_NCDESTROY => {
            // SAFETY: the user data is either null or the reference stored at
            // creation, taken back exactly once here.
            unsafe {
                let shared = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const Shared;
                if !shared.is_null() {
                    let shared = Arc::from_raw(shared);
                    shared.alive.store(false, Ordering::Release);
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        // SAFETY: default handling of this window's own message.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

// Give GDI its own opaque compositor backing above WebView2. Changing
// only the extended style leaves WS_DISABLED and input routing untouched.
fn redirect_software(hwnd: HWND) -> windows::core::Result<()> {
    // SAFETY: the picture's own window procedure runs this before reveal.
    // WS_EX_NOPARENTNOTIFY is present from creation, so the old style is nonzero.
    unsafe {
        let previous = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if previous == 0 || SetWindowLongPtrW(hwnd, GWL_EXSTYLE, previous | WS_EX_LAYERED.0 as isize) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
        )
    }
}

fn apply_clip(hwnd: HWND, height: i32) {
    // SAFETY: on the HWND owner thread. A successful SetWindowRgn takes
    // ownership of the region; a failed one leaves it for us to release.
    unsafe {
        if height == UNCLIPPED {
            SetWindowRgn(hwnd, None, true);
            return;
        }
        // Only the lower edge is clipped, even if the client width changes.
        let region = CreateRectRgn(0, 0, 32_768, height);
        if region.is_invalid() || SetWindowRgn(hwnd, Some(region), true) == 0 {
            if !region.is_invalid() {
                let _ = DeleteObject(region.into());
            }
            // The controls must remain reachable even when GDI is out of resources.
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
            tracing::warn!("could not expose the full-screen toolbar over the picture");
        }
    }
}

fn shared_for_message(hwnd: HWND) -> Option<Arc<Shared>> {
    // SAFETY: only this window's thread reads or replaces GWLP_USERDATA. Keep a
    // reference in case a call made while handling this message closes it.
    unsafe {
        let shared = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        if shared.is_null() {
            return None;
        }
        Arc::increment_strong_count(shared);
        Some(Arc::from_raw(shared))
    }
}

/// Needs an interactive desktop session, as the viewer's other window tests do.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::CursorBitmap;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, DispatchMessageW, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
        WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        WS_VISIBLE, WindowFromPoint,
    };

    const TEST_CLASS: PCWSTR = w!("MeldowExtendedDisplayTest");
    const AREA: Rect = Rect {
        x: 0,
        y: 0,
        width: 240,
        height: 160,
    };

    extern "system" fn test_procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: default handling of the test windows' own messages.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    fn test_window(parent: Option<HWND>, style: WINDOW_STYLE, extended: WINDOW_EX_STYLE) -> HWND {
        static REGISTERED: OnceLock<()> = OnceLock::new();
        REGISTERED.get_or_init(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(test_procedure),
                lpszClassName: TEST_CLASS,
                ..Default::default()
            };
            // SAFETY: the class name and the procedure are static.
            assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        });
        // SAFETY: a plain window of the registered class, owned by the calling thread.
        unsafe {
            CreateWindowExW(
                extended,
                TEST_CLASS,
                PCWSTR::null(),
                style | WS_VISIBLE,
                if parent.is_some() { 0 } else { 60 },
                if parent.is_some() { 0 } else { 60 },
                AREA.width,
                AREA.height,
                parent,
                None,
                None,
                None,
            )
        }
        .expect("test window")
    }

    fn pump() {
        let mut message = MSG::default();
        // SAFETY: `message` is a valid out-pointer; only the calling thread's messages are handled.
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: a message just taken from this thread's queue.
            unsafe { DispatchMessageW(&message) };
        }
    }

    fn window_at(x: i32, y: i32) -> isize {
        // SAFETY: a query without preconditions.
        unsafe { WindowFromPoint(POINT { x, y }) }.0 as isize
    }

    // A real picture HWND with a recording command channel exercises the GPU
    // wakeup path even on a Windows machine without a hardware video decoder.
    #[test]
    fn a_static_gpu_picture_replays_once_per_exposure_even_without_a_size_change() {
        let viewer = test_window(None, WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
        let picture = PictureWindow::create(viewer.0 as isize).unwrap();
        let (tx, rx) = mpsc::channel();
        picture.enable_gpu_repaint(tx);
        let child = picture.hwnd().unwrap();
        let damage = || {
            // SAFETY: this thread owns the test window and its visible child.
            unsafe { RedrawWindow(Some(child), None, None, RDW_INVALIDATE | RDW_UPDATENOW) }
                .ok()
                .unwrap();
        };
        picture.place(AREA, true);
        pump();
        damage();
        damage();
        picture.repaint();
        assert!(matches!(rx.try_recv(), Ok(Command::Repaint)));
        assert!(rx.try_recv().is_err());
        picture.take_gpu_repaint();
        // An internal paint with no damage must not start a present loop.
        window_procedure(child, WM_PAINT, WPARAM(0), LPARAM(0));
        assert!(rx.try_recv().is_err());
        let size = picture.client_size();
        picture.hide();
        pump();
        picture.place(AREA, true);
        pump();
        assert_eq!(picture.client_size(), size);
        assert!(matches!(rx.try_recv(), Ok(Command::Repaint)));
        assert!(rx.try_recv().is_err());
        picture.take_gpu_repaint();
        damage();
        assert!(matches!(rx.try_recv(), Ok(Command::Repaint)));
        // SAFETY: this thread owns the entire test window hierarchy.
        let _ = unsafe { DestroyWindow(viewer) };
    }

    /// The page belongs to the browser's process; a window of another thread
    /// stands in for it here. Windows asks each of the two threads whose mouse
    /// it is, so both have to find the page, never the picture over it.
    #[test]
    fn every_thread_finds_the_page_under_the_picture_and_its_cursor() {
        let viewer = test_window(None, WS_POPUP, WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
        let parent = viewer.0 as isize;
        let centre = (60 + AREA.width / 2, 60 + AREA.height / 2);
        let (created, page) = mpsc::channel();
        let (ask, asked) = mpsc::channel::<()>();
        let browser = std::thread::spawn(move || {
            let page = test_window(Some(HWND(parent as _)), WS_CHILD, WINDOW_EX_STYLE::default());
            created.send(page.0 as isize).unwrap();
            while asked.try_recv() == Err(mpsc::TryRecvError::Empty) {
                pump();
                std::thread::sleep(Duration::from_millis(1));
            }
            let found = window_at(centre.0, centre.1);
            // SAFETY: this thread's own window.
            let _ = unsafe { DestroyWindow(page) };
            found
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let wait_for = |what: &str, ready: &mut dyn FnMut() -> bool| {
            // A window's child on another thread messages it: keep answering.
            while !ready() {
                assert!(Instant::now() < deadline, "{what}");
                pump();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let mut found = None;
        wait_for("the page's window", &mut || {
            found = page.try_recv().ok();
            found.is_some()
        });
        let page = found.unwrap();

        let picture = PictureWindow::create(parent).unwrap();
        picture.place(AREA, true);
        picture.picture_size((640, 360));
        picture.set_cursor(Some(CursorOverlay {
            x: 32_768,
            y: 32_768,
            bitmap: Arc::new(CursorBitmap {
                width: 16,
                height: 16,
                hot_x: 8,
                hot_y: 8,
                bgra: vec![255; 16 * 16 * 4].into(),
            }),
        }));
        // A test program without a manifest gets no separate cursor on x64.
        let cursor = picture.shared.cursor.as_ref().map(CursorWindow::handle);
        // SAFETY: queries of windows that this thread owns.
        let shown = |window: isize| unsafe { IsWindowVisible(HWND(window as _)) }.as_bool();
        wait_for("the picture and its cursor", &mut || {
            shown(picture.handle()) && cursor.is_none_or(shown)
        });

        let here = window_at(centre.0, centre.1);
        ask.send(()).unwrap();
        wait_for("the browser's answer", &mut || browser.is_finished());
        let there = browser.join().unwrap();
        // SAFETY: this thread's own window; the picture is its child and goes with it.
        let _ = unsafe { DestroyWindow(viewer) };
        assert_eq!(
            (here, there),
            (page, page),
            "the picture {} must not take the mouse on any thread",
            picture.handle()
        );
    }
}

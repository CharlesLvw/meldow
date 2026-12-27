//! AppKit delivers screen and full-screen changes even when the WebView
//! keeps the same dimensions. Native objects never leave the main thread.
use super::{Viewers, monitor_hz, refresh_surface};
use block2::RcBlock;
use objc2::{MainThreadMarker, rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSEvent, NSWindow};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSOperationQueue, NSString};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow};

fn native_window(window: &WebviewWindow) -> Option<Retained<NSWindow>> {
    MainThreadMarker::new()?;
    // SAFETY: Tauri's live window is retained on its event-loop thread.
    unsafe { Retained::retain(window.ns_window().ok()?.cast::<NSWindow>()) }
}

pub(super) fn display_hz(window: &WebviewWindow) -> Option<u32> {
    let screen = native_window(window)?.screen()?;
    Some(monitor_hz(screen.maximumFramesPerSecond().try_into().ok()?))
}

pub(crate) fn watch_displays(app: &AppHandle) -> Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>> {
    let center = NSNotificationCenter::defaultCenter();
    [
        ("NSWindowDidChangeScreenNotification", None),
        ("NSApplicationDidChangeScreenParametersNotification", None),
        ("NSWindowDidEnterFullScreenNotification", Some(true)),
        ("NSWindowDidExitFullScreenNotification", Some(false)),
    ]
    .into_iter()
    .map(|(name, fullscreen)| {
        let app = app.clone();
        let callback = RcBlock::new(move |notification: std::ptr::NonNull<NSNotification>| {
            // SAFETY: the notification is live throughout this main-queue callback.
            let object = unsafe { notification.as_ref() }.object();
            let labels: Vec<_> = app.state::<Viewers>().entries.lock().unwrap().keys().cloned().collect();
            for label in labels {
                let Some(window) = app.get_webview_window(&label) else {
                    continue;
                };
                if name != "NSApplicationDidChangeScreenParametersNotification"
                    && window.ns_window().ok() != object.as_ref().map(|o| Retained::as_ptr(o).cast_mut().cast())
                {
                    continue;
                }
                if let Some(fullscreen) = fullscreen {
                    let watch = fullscreen.then(|| watch_toolbar(&window));
                    if let Some(entry) = app.state::<Viewers>().entries.lock().unwrap().get_mut(&label) {
                        entry.toolbar_watch = watch;
                    }
                    let _ = app.emit_to(
                        EventTarget::webview_window(label.clone()),
                        "viewer-fullscreen",
                        fullscreen,
                    );
                }
                refresh_surface(&app, &label);
            }
        });
        // SAFETY: the block captures a thread-safe handle, runs only on the
        // main queue and has the lifetime of the application event loop.
        unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(&NSString::from_str(name)),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &callback,
            )
        }
    })
    .collect()
}

// Leave an already visible toolbar alone as the pointer moves onto a
// control. A drag all the way to the bottom edge belongs to the desktop.
fn toolbar_state(x: f64, bottom: f64, width: f64, pressed: bool) -> Option<bool> {
    if pressed {
        return None;
    }
    let inside = (0.0..width).contains(&x) && bottom >= 0.;
    if inside && bottom > 6. && bottom <= 48. {
        return None;
    }
    Some(inside && bottom <= 6.)
}

fn watch_toolbar(window: &WebviewWindow) -> tokio::sync::oneshot::Sender<()> {
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        let mut last = None;
        loop {
            tokio::select! {
                _ = &mut stopped => return,
                _ = tokio::time::sleep(std::time::Duration::from_millis(90)) => {}
            }
            let (send, sampled) = tokio::sync::oneshot::channel();
            let view = window.clone();
            if window
                .run_on_main_thread(move || {
                    let Some(native) = native_window(&view) else { return };
                    let Some(content) = native.contentView() else { return };
                    let point = content.convertPoint_fromView(native.mouseLocationOutsideOfEventStream(), None);
                    let bounds = content.bounds();
                    let y = point.y - bounds.origin.y;
                    let bottom = if content.isFlipped() { bounds.size.height - y } else { y };
                    let state = toolbar_state(
                        point.x - bounds.origin.x,
                        bottom,
                        bounds.size.width,
                        NSEvent::pressedMouseButtons() != 0,
                    );
                    let _ = send.send(state);
                })
                .is_err()
            {
                return;
            }
            let sample = tokio::select! {
                _ = &mut stopped => return,
                result = sampled => result,
            };
            let Ok(sample) = sample else { return };
            if let Some(show) = sample
                && last != Some(show)
            {
                let _ = window.emit_to(
                    EventTarget::webview_window(window.label().to_owned()),
                    "viewer-toolbar",
                    show,
                );
                last = Some(show);
            }
        }
    });
    stop
}

#[cfg(test)]
mod tests {
    use super::toolbar_state;
    #[test]
    fn fullscreen_toolbar_can_be_reached_without_stealing_a_drag() {
        let state = |x, y, pressed| toolbar_state(x, y, 800., pressed);
        assert_eq!(state(10., 6., false), Some(true));
        assert_eq!(state(10., 44., false), None);
        assert_eq!(state(10., 49., false), Some(false));
        assert_eq!(state(10., 1., true), None);
        assert_eq!(state(10., -1., false), Some(false));
        assert_eq!(state(800., 2., false), Some(false));
        assert_eq!(state(-1., 0., false), Some(false));
    }
}

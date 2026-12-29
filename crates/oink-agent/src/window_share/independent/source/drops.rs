//! Keep observing title-bar drops while the W0 owner is awaiting native
//! capture or the first SDP answer. No polling task exists outside this mode.
use super::*;
use std::collections::VecDeque;
use tokio::sync::watch;

const SAMPLE: Duration = Duration::from_millis(20);

#[derive(Default)]
struct Pending(VecDeque<WindowInfo>);

impl Pending {
    fn next(&self, live: &[App]) -> Option<WindowInfo> {
        let first = self.0.front()?;
        live.iter()
            .all(|app| app.session.view.state == WindowState::Ready)
            .then(|| first.clone())
    }

    // Keep the entry at the front until its opening attempt finishes. That
    // way it counts against the window budget even while ScreenCaptureKit starts.
    fn enqueue(&mut self, window: &WindowInfo, live: &[WindowSession]) -> bool {
        let sent = live.iter().filter(|v| v.source_window.id != u32::MAX);
        if sent.clone().any(|v| same_window(&v.source_window, window)) || self.0.iter().any(|w| same_window(w, window))
        {
            return true;
        }
        if sent.count() + self.0.len() >= MAX_INDEPENDENT_WINDOWS {
            return false;
        }
        self.0.push_back(window.clone());
        true
    }
}

pub(super) struct Drops {
    pending: Arc<Mutex<Pending>>,
    display: watch::Sender<WindowRect>,
    task: tokio::task::JoinHandle<()>,
}

impl Drops {
    pub(super) fn start(node: Node, catalog: Arc<Mutex<Catalog>>, marker: WindowSession) -> Self {
        let pending = Arc::new(Mutex::new(Pending::default()));
        let (display, mut bounds) = watch::channel(marker.geometry.rect);
        let queue = pending.clone();
        let mut pressed = capture::left_drag_point().is_some();
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(SAMPLE);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut drag = None;
            loop {
                tokio::select! {
                    changed = bounds.changed() => {
                        if changed.is_err() {break;}
                        drag = None;
                        pressed = capture::left_drag_point().is_some();
                        continue;
                    }
                    _ = interval.tick() => {}
                }
                let display = *bounds.borrow();
                if let Some((x, y)) = capture::left_drag_point() {
                    if !pressed
                        && !contains(display, x, y)
                        && lock(&catalog).accepts(&marker.id)
                        && !request::source_paused(&node)
                    {
                        drag = capture::window_at_point(x, y)
                            .filter(|w| y - w.rect.y < 56. && !on_screen(w.rect, display))
                            .map(|w| (w, x, y));
                    }
                    pressed = true;
                    continue;
                }
                pressed = false;
                let Some((window, x, y)) = drag.take() else { continue };
                if !still_dropped(&window, display) {
                    continue;
                }
                capture::return_drop_pointer(display, x, y);
                let admitted = {
                    let state = lock(&catalog);
                    state.accepts(&marker.id) && lock(&queue).enqueue(&window, state.views())
                };
                if !admitted {
                    restore(window, display).await;
                    if lock(&catalog).accepts(&marker.id) {
                        rejected(&node, &marker, state_error(LIMIT));
                    }
                }
            }
        });
        Self { pending, display, task }
    }

    pub(super) fn reposition(&self, display: WindowRect) {
        self.display.send_replace(display);
    }

    pub(super) fn next(&self, live: &[App]) -> Option<WindowInfo> {
        lock(&self.pending).next(live)
    }

    pub(super) fn waiting(&self) -> bool {
        !lock(&self.pending).0.is_empty()
    }

    pub(super) fn pop(&self) {
        lock(&self.pending).0.pop_front();
    }

    pub(super) async fn finish(self) {
        let display = *self.display.borrow();
        drop(self.display);
        let _ = self.task.await;
        let pending = std::mem::take(&mut lock(&self.pending).0);
        for window in pending {
            restore(window, display).await;
        }
    }
}

pub(super) fn still_dropped(window: &WindowInfo, display: WindowRect) -> bool {
    capture::window_info(window).is_some_and(|w| drop_inside(window.rect, w.rect, display))
}

pub(super) async fn restore(window: WindowInfo, display: WindowRect) {
    let _ = tokio::task::spawn_blocking(move || {
        if still_dropped(&window, display) {
            capture::restore_window(&window, window.rect);
        }
    })
    .await;
}

pub(super) fn rejected(node: &Node, marker: &WindowSession, error: ApiError) {
    tracing::warn!(?error, "independent window drop returned");
    let mut report = marker.clone();
    report.error = Some(match error {
        ApiError::InvalidState { message } | ApiError::Unavailable { message } => message,
        _ => UNAVAILABLE.into(),
    });
    node.emit(ApiEvent::WindowShare { session: report });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn win(id: u32) -> WindowInfo {
        WindowInfo {
            id,
            pid: 7,
            app_name: "Editor".into(),
            title: "Document".into(),
            rect: WindowRect {
                x: 0.,
                y: 0.,
                width: 500.,
                height: 300.,
            },
        }
    }
    #[test]
    fn first_window_and_queued_drops_share_the_admission_budget() {
        let mut queue = Pending::default();
        let mut first = placeholder(DeviceId([3; 32]), "a".repeat(32), "Mac", WindowDirection::Source);
        first.source_window = win(1);
        let mut marker = first.clone();
        marker.source_window = win(u32::MAX);
        let views = [marker, first];
        for i in [1, 2, 2, 3, 4] {
            assert!(queue.enqueue(&win(i), &views));
        }
        assert!(queue.enqueue(&win(5), &views));
        let mut live = [App::new(views[1].clone())];
        assert!(queue.next(&live).is_none());
        live[0].session.view.state = WindowState::Ready;
        assert_eq!(queue.next(&live), Some(win(2)));
        assert_eq!(queue.0.into_iter().map(|w| w.id).collect::<Vec<_>>(), [2, 3, 4, 5]);
    }
    #[test]
    fn queue_remembers_the_original_position_while_setup_is_busy() {
        let mut queue = Pending::default();
        let first = win(1);
        assert!(queue.enqueue(&first, &[]));
        let mut moved = first.clone();
        moved.rect.x = 130.;
        assert!(queue.enqueue(&moved, &[]));
        let limit = MAX_INDEPENDENT_WINDOWS as u32;
        for i in 2..=limit {
            assert!(queue.enqueue(&win(i), &[]));
        }
        assert!(!queue.enqueue(&win(limit + 1), &[]));
        assert_eq!(queue.0.pop_front(), Some(first));
        assert!(queue.enqueue(&win(limit + 1), &[]));
        assert_eq!(
            queue.0.into_iter().map(|w| w.id).collect::<Vec<_>>(),
            (2..=limit + 1).collect::<Vec<_>>()
        );
    }
}

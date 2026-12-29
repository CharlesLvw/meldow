//! A window leaves this Mac with the drag that moves it. The viewer shows it under the pointer
//! at once. Meanwhile the unseen screen opens here, takes the window and starts its picture.
use super::*;
use oink_foundation::Point;
use oink_routing::ScreenPos;
use std::sync::atomic::{AtomicBool, Ordering};

/// The highest title bar, with tabs or tools in it. A press below it moves no window.
const TITLE_BAR: f64 = 56.;
/// How far a window may hang behind the pointer that drags it.
const SLACK: f64 = 60.;

/// The window whose title bar went down with the left button.
#[derive(Clone)]
pub(in crate::window_share::independent) struct Grab {
    /// As it stood when the pointer began to move.
    window: WindowInfo,
    /// Its frame when the button went down.
    home: WindowRect,
    /// The person knows why it does not go along.
    told: bool,
}

/// A window at the edge, in the hand of the person.
struct Hanging {
    window: WindowInfo,
    geometry: WindowGeometry,
    /// Where along its width the pointer holds it, from 0 to 1.
    held: f64,
    home: WindowRect,
}

/// The way of a dragged window to the unseen screen.
pub(super) struct Placing {
    id: String,
    home: WindowRect,
    stop: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<Result<Placed, String>>,
}

struct Placed {
    /// The screen, when it had to open for this window.
    unseen: Option<Unseen>,
    window: WindowInfo,
    geometry: WindowGeometry,
}

impl Grab {
    /// Blocking: what the button took hold of at `press`.
    fn find(press: Point) -> Option<Self> {
        let at = capture::left_drag_point()?;
        Self::new(capture::window_at_point(at.0, at.1)?, press, at)
    }

    /// The pointer stands at `at` by now, and the window has gone along.
    fn new(window: WindowInfo, press: Point, at: (f64, f64)) -> Option<Self> {
        let r = window.rect;
        (at.1 - r.y < TITLE_BAR).then_some(Self {
            home: WindowRect {
                x: r.x + press.x - at.0,
                y: r.y + press.y - at.1,
                ..r
            },
            window,
            told: false,
        })
    }

    /// Blocking: the window as it hangs on the pointer now, if it does.
    fn hanging(self) -> Option<Hanging> {
        let at = capture::left_drag_point()?;
        let window = capture::shown_window(&self.window).filter(|w| hangs(self.window.rect, w.rect, at))?;
        let r = window.rect;
        Some(Hanging {
            geometry: capture::window_geometry(&window, 1)?,
            held: ((at.0 - r.x) / r.width).clamp(0., 1.),
            home: self.home,
            window,
        })
    }
}

/// Whether the window has moved, and with the pointer. A drag that resizes it leaves its other
/// edges where they were. A tiled window gets another size when it moves.
fn hangs(before: WindowRect, now: WindowRect, (x, y): (f64, f64)) -> bool {
    let stays = |a: f64, b: f64| (a - b).abs() < 1.;
    let across = stays(before.x, now.x) || stays(before.x + before.width, now.x + now.width);
    let down = stays(before.y, now.y) || stays(before.y + before.height, now.y + now.height);
    !(across && down)
        && (now.x - SLACK..=now.x + now.width + SLACK).contains(&x)
        && (now.y - SLACK..=now.y + TITLE_BAR + SLACK).contains(&y)
}

/// Blocking: puts a dragged window back to where the drag began.
fn put_back(window: &WindowInfo, home: WindowRect) {
    wait_for_drop();
    capture::restore_window(window, home);
}

/// Blocking: the system moves a window until it has seen the button come up.
fn wait_for_drop() {
    for _ in 0..50 {
        if capture::left_drag_point().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Placing {
    pub(super) fn finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Source {
    /// Calls a dragged window back from its way to the unseen screen. The native step under way
    /// ends first. Says where the window belongs if it has arrived; otherwise it is back.
    pub(super) async fn call_back(&mut self, id: &str) -> Option<WindowRect> {
        let placing = self.placing.take_if(|placing| placing.id == id)?;
        placing.stop.store(true, Ordering::Release);
        let placed = placing.task.await.ok()?.ok()?;
        if let Some(unseen) = placed.unseen {
            self.stand(unseen);
        }
        Some(placing.home)
    }
}

impl Owner {
    pub(in crate::window_share) async fn window_drag(&mut self, event: WindowDragEvent) {
        match event {
            WindowDragEvent::Began { at } => {
                let found = tokio::task::spawn_blocking(move || Grab::find(at)).await;
                self.apps.grab = found.ok().flatten();
            }
            WindowDragEvent::Asked { to } => self.window_asked(to).await,
            WindowDragEvent::Released => self.window_released().await,
        }
    }

    /// The gesture is complete at the edge to `to`. When there is a reason that keeps the window
    /// here the person reads it, and the router gets no answer: the gesture was meant for this.
    async fn window_asked(&mut self, to: ScreenPos) {
        let peer = to.screen.device;
        let (node, grab) = (self.node.clone(), self.apps.grab.clone());
        let found = tokio::task::spawn_blocking(move || Some((grab?.hanging()?, permitted(&node)))).await;
        let Some((hanging, permitted)) = found.ok().flatten() else {
            self.input(InputCommand::KeepWindow);
            return;
        };
        let admitted = self.admit_drag(peer).map_err(str::to_owned);
        let vacant = match admitted.and_then(|vacant| permitted.map(|()| vacant)) {
            Ok(vacant) => vacant,
            Err(error) => {
                if let Some(grab) = &mut self.apps.grab
                    && !std::mem::replace(&mut grab.told, true)
                {
                    self.refuse_drag(&error);
                }
                return;
            }
        };
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.input(InputCommand::CarryWindow { reply });
        // Otherwise the button is up or the pointer has turned back.
        if let Ok(Ok(true)) = tokio::time::timeout(Duration::from_secs(1), answer).await {
            self.apps.grab = None;
            self.hand_over(peer, to.screen.display, hanging, vacant).await;
        }
    }

    /// Whether one more window can go along to `peer`, and the slot it takes: without one it needs
    /// another connection. Every refusal of a complete gesture is decided here, except for missing
    /// permissions.
    fn admit_drag(&self, peer: DeviceId) -> Result<Option<(usize, usize)>, &'static str> {
        let source = self.apps.source.as_ref();
        if request::source_paused(&self.node) {
            return Err(request::PAUSED);
        }
        if !self.streams.window_carry(peer, true) {
            return Err(UNSUPPORTED);
        }
        if self.session.is_some() || source.map_or(!self.apps.windows.is_empty(), |s| s.marker.peer != peer) {
            return Err(BUSY);
        }
        if self.apps.recovery.is_some() || source.is_some_and(|s| !lock(&self.handle.catalog).accepts(&s.marker.id)) {
            return Err(request::INTERRUPTED);
        }
        if self.apps.negotiating() {
            return Err(CONNECTING);
        }
        self.vacant_slot(peer)
    }

    /// The person sees why a window does not go along, on the screen with the pointer.
    pub(in crate::window_share::independent) fn refuse_drag(&self, error: &str) {
        tracing::info!(%error, "a dragged window does not go along");
        let (node, error) = (self.node.clone(), error.to_owned());
        tokio::task::spawn_blocking(move || node.window_drag_refused(&error));
    }

    /// The pointer is at the other computer. The window goes there at once as it hangs here, and
    /// its picture follows as soon as the unseen screen holds it.
    async fn hand_over(&mut self, peer: DeviceId, monitor: String, hanging: Hanging, vacant: Option<(usize, usize)>) {
        let Hanging {
            window,
            mut geometry,
            held,
            home,
        } = hanging;
        let slot = match self.dragged_slot(peer, vacant).await {
            Ok(slot) => slot,
            Err(error) => {
                tracing::warn!(?error, "no video connection for a dragged window");
                let _ = tokio::task::spawn_blocking(move || put_back(&window, home)).await;
                self.retire_empty(false);
                self.refuse_drag(request::INTERRUPTED);
                return;
            }
        };
        geometry.revision = slot.revision;
        let view = outgoing(peer, slot.id, &window, geometry, slot.sdp.is_some());
        let mut app = App::new(view.clone());
        app.dragged = true;
        // It takes no input on its way.
        app.missing_since = Some(Instant::now());
        self.apps.windows.push(app);

        let source = self.apps.source.as_mut().expect("the desk of the taken slot");
        let place = (slot.index, source.groups[slot.group].next_revision(slot.index));
        let sender = slot.sender;
        let standing = source
            .screen
            .as_ref()
            .map(|s| (source.marker.geometry.rect, lock(s).display_id()));
        let (node, stop) = (self.node.clone(), Arc::new(AtomicBool::new(false)));
        let stopped = Arc::clone(&stop);
        let offer = Action::AppOffer {
            id: view.id.clone(),
            window: window.clone(),
            geometry,
            sdp: slot.sdp,
            held: Some(held),
        };
        let task = tokio::task::spawn_blocking(move || {
            let active = || {
                if stopped.load(Ordering::Acquire) {
                    Err(request::INTERRUPTED.to_owned())
                } else if request::source_paused(&node) {
                    Err(request::PAUSED.to_owned())
                } else {
                    Ok(())
                }
            };
            let placed = (|| -> Result<Placed, String> {
                let (unseen, (display, display_id)) = match standing {
                    Some(standing) => (None, standing),
                    None => {
                        let unseen = open_unseen(&node, peer, Some(&monitor), &active)?;
                        let standing = (unseen.rect, unseen.screen.display_id());
                        (Some(unseen), standing)
                    }
                };
                wait_for_drop();
                let allowed = || active().is_ok() && capture::is_extended_display(display_id);
                let (window, geometry, _) = place_window(&window, display, place, &sender, &allowed)?;
                Ok(Placed {
                    unseen,
                    window,
                    geometry,
                })
            })();
            // A screen that had opened is gone by now and has returned the window to the main one.
            if placed.is_err() {
                put_back(&window, home);
            }
            placed
        });
        source.held = Some(view.id.clone());
        source.placing = Some(Placing {
            id: view.id.clone(),
            home,
            stop,
            task,
        });
        if self.streams.send(peer, &offer).is_err() {
            self.close_app(&view.id, Some(request::INTERRUPTED.into()), false).await;
            return;
        }
        tracing::info!(
            slot = place.0,
            opened = standing.is_none(),
            "a dragged window goes along"
        );
        self.publish_app(&view);
        self.send_icon(&view).await;
    }

    /// The slot for a dragged window. The desk opens with it, its screen follows.
    async fn dragged_slot(&mut self, peer: DeviceId, vacant: Option<(usize, usize)>) -> ApiResult<Slot> {
        if self.apps.source.is_none() {
            let marker = self.host(peer)?;
            self.apps.bound = self.streams.resume_peer(peer);
            self.publish_app(&marker);
            self.apps.source = Some(Source::new(marker, true));
        }
        self.take_slot(peer, vacant).await
    }

    /// The dragged window stands on the unseen screen, or is back where the drag began.
    pub(super) async fn window_arrived(&mut self) {
        let Some(source) = self.apps.source.as_mut() else {
            return;
        };
        let Some(Placing { id, home, task, .. }) = source.placing.take() else {
            return;
        };
        let placed = match task.await.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok(placed) => placed,
            Err(error) => {
                self.close_app(&id, Some(error), true).await;
                return;
            }
        };
        if let Some(unseen) = placed.unseen {
            source.stand(unseen);
            self.publish_app(&self.apps.source.as_ref().unwrap().marker);
        }
        let Some(index) = self.apps.index(&id) else {
            return;
        };
        let now = Instant::now();
        let app = &mut self.apps.windows[index];
        app.original = Some(home);
        // The next look confirms its place before it takes input, as after an interruption.
        app.missing_since = Some(now);
        app.probe_at = now;
        app.session.view.source_window = placed.window;
        app.session.view.geometry = placed.geometry;
        let after_ms = app.session.opened.elapsed().as_millis() as u64;
        let view = app.session.view.clone();
        let sent = self.streams.send(
            view.peer,
            &Action::Geometry {
                id,
                geometry: view.geometry,
                source_display_key: None,
            },
        );
        if let Some(sender) = self.apps.source.as_ref().and_then(|source| source.sender(&view.id)) {
            sender.publish_slot(independent_slot(&view.id).unwrap());
        }
        tracing::info!(
            after_ms,
            width = view.geometry.width,
            height = view.geometry.height,
            "a dragged window has arrived"
        );
        self.publish_app(&view);
        if sent.is_err() {
            self.interrupted_control().await;
        }
    }

    /// The viewer drops the window where the pointer is. An interrupted viewer has dropped it already.
    async fn window_released(&mut self) {
        let Some(source) = self.apps.source.as_mut() else {
            return;
        };
        let peer = source.marker.peer;
        let Some(id) = source.held.take() else {
            return;
        };
        if self.apps.recovery.is_none()
            && self.apps.index(&id).is_some()
            && self.streams.send(peer, &Action::AppReleased { id }).is_err()
        {
            self.interrupted_control().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> WindowRect {
        WindowRect { x, y, width, height }
    }

    #[test]
    fn only_a_window_that_moves_with_the_pointer_hangs_on_it() {
        let before = rect(400., 200., 800., 600.);
        // Held 100 points from its left edge and 14 below its top, up to the right edge.
        let at = (1469., 330.);
        assert!(hangs(before, rect(1369., 316., 800., 600.), at));
        assert!(hangs(before, rect(1369., 200., 800., 600.), (1469., 214.)));
        // It lags behind, or is tiled and gets its former size back.
        assert!(hangs(before, rect(1330., 300., 800., 600.), at));
        assert!(hangs(rect(0., 25., 735., 931.), rect(1100., 316., 640., 480.), at));
        // Text is selected or a tab is torn off, and the window stays.
        assert!(!hangs(before, before, at));
        // An edge or a corner is dragged, on every side.
        for resized in [
            rect(400., 200., 1069., 600.),
            rect(400., 200., 1069., 730.),
            rect(100., 200., 1100., 600.),
            rect(100., 120., 1100., 680.),
            rect(400., 120., 800., 680.),
        ] {
            let corner = (resized.x + resized.width, resized.y);
            assert!(!hangs(before, resized, corner), "{resized:?}");
        }
        // Something else has moved it.
        assert!(!hangs(before, rect(20., 40., 800., 600.), at));
        assert!(!hangs(before, rect(1369., 40., 800., 600.), at));
    }

    #[test]
    fn a_window_is_taken_by_its_title_bar_and_belongs_where_the_button_went_down() {
        let window = |rect| WindowInfo {
            id: 7,
            pid: 8,
            app_name: "Sample".into(),
            title: String::new(),
            rect,
        };
        let press = Point::new(500., 210.);
        // It has already moved as far as the pointer.
        let grab = Grab::new(window(rect(406., 203., 800., 600.)), press, (506., 213.)).unwrap();
        assert_eq!(grab.home, rect(400., 200., 800., 600.));
        assert_eq!(grab.window.rect, rect(406., 203., 800., 600.));
        assert!(Grab::new(window(rect(400., 200., 800., 600.)), press, (500., 255.)).is_some());
        assert!(Grab::new(window(rect(400., 200., 800., 600.)), press, (500., 256.)).is_none());
    }
}

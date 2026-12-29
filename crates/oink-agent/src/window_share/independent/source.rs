//! Only this Mac can select a window. A peer can control or return a
//! selected window, never enumerate local applications or replace a slot.
use super::*;
use oink_video::{WindowSender, capture};

const UNAVAILABLE: &str = "independent_unavailable: the window is no longer available";
const LIMIT: &str = "independent_limit: return a window before sending another";
const CONNECTING: &str = "independent_connecting: waiting for the first window";
const WATCH: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Updates {
    anchor: [Option<WindowGeometry>; WINDOW_SLOTS],
    failed: [bool; WINDOW_SLOTS],
    interrupted: bool,
}

pub(super) struct Source {
    pub(super) marker: WindowSession,
    screen: ExtendedScreen,
    layout: LayoutGuard,
    sender: Option<Arc<WindowSender>>,
    group: String,
    serial: u32,
    revision: [u64; WINDOW_SLOTS],
    updates: Arc<Mutex<Updates>>,
    drag: Option<(WindowInfo, f64, f64)>,
    pressed: bool,
    watch: Instant,
}

impl Source {
    async fn connect(&mut self, addr: std::net::SocketAddr) -> ApiResult<String> {
        self.updates = Default::default();
        let updates = Arc::clone(&self.updates);
        let errors = Arc::clone(&self.updates);
        let sender = WindowSender::new(
            addr,
            Arc::new(move |slot, g| {
                lock(&updates).anchor[slot] = Some(g);
            }),
            Arc::new(move |which, _error| {
                let mut updates = lock(&errors);
                if let Some(slot) = which {
                    updates.failed[slot] = true;
                } else {
                    updates.interrupted = true;
                }
            }),
        )
        .await
        .map_err(|e| unavailable(e.to_string()))?;
        let sdp = sender.offer().await.map_err(|e| unavailable(e.to_string()))?;
        if !wire::valid_sdp(&sdp) {
            sender.close().await;
            return Err(unavailable("Invalid window video offer"));
        }
        self.group = format!("af{}", &session_id()?[..22]);
        self.serial = 0;
        self.sender = Some(Arc::new(sender));
        Ok(sdp)
    }

    pub(super) async fn remove(&mut self, view: &WindowSession, original: Option<WindowRect>, last: bool) {
        let slot = independent_slot(&view.id).expect("independent sender slot");
        let sender = self.sender.clone();
        let win = view.source_window.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(sender) = sender {
                sender.stop_slot(slot);
            }
            if let Some(rect) = original
                && !capture::restore_window(&win, rect)
            {
                tracing::warn!(slot, "original window unavailable during return");
            }
        })
        .await;
        // A subsequent first window gets a new offer and a different group ID.
        if last && let Some(sender) = self.sender.take() {
            sender.close().await;
        }
    }
    pub(super) async fn finish(mut self, error: Option<String>) -> WindowSession {
        if let Some(sender) = self.sender.take() {
            sender.close().await;
        }
        let _ = tokio::task::spawn_blocking(move || drop(self.screen)).await;
        drop(self.layout);
        self.marker.state = if error.is_some() {
            WindowState::Failed
        } else {
            WindowState::Closed
        };
        self.marker.error = error;
        self.marker
    }

    fn next_revision(&mut self, slot: usize) -> u64 {
        self.revision[slot] += 1;
        self.revision[slot]
    }
}

fn contains(r: WindowRect, x: f64, y: f64) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}
fn on_screen(r: WindowRect, display: WindowRect) -> bool {
    contains(display, r.x + r.width / 2., r.y + r.height / 2.)
}
fn drop_inside(from: WindowRect, to: WindowRect, display: WindowRect) -> bool {
    !on_screen(from, display)
        && (from.x != to.x || from.y != to.y)
        && contains(display, to.x + to.width * 0.5, to.y + 16.)
}
fn same_window(w: &WindowInfo, other: &WindowInfo) -> bool {
    w.id == other.id && w.pid == other.pid
}

impl Owner {
    pub(in crate::window_share) async fn open_apps(&mut self, peer: DeviceId) -> ApiResult<WindowSession> {
        if !self.streams.independent(peer, true) {
            return Err(unavailable(UNSUPPORTED));
        }
        if self.session.is_some() || self.apps.active() {
            return Err(state_error(BUSY));
        }
        let id = session_id()?;
        let mut layout = LayoutGuard::capture(&self.node, peer, &id);
        let node = self.node.clone();
        let (screen, rect) = tokio::task::spawn_blocking(move || -> Result<_, String> {
            request::verify_local_source(&node)?;
            if crate::agent_api::permission_state(&node, crate::api::PermissionKind::Accessibility)
                != oink_foundation::input::PermissionState::Granted
            {
                return Err("accessibility_required".into());
            }
            let active = || {
                if request::source_paused(&node) {
                    Err(request::PAUSED.into())
                } else {
                    Ok(())
                }
            };
            let points = (1920, 1080);
            let (mut screen, _) = ExtendedScreen::open(&node, peer, points, &active)?;
            active()?;
            let mode = DisplayMode {
                points,
                pixels: (3840, 2160),
                density: 2,
            };
            let (rect, _) = screen.resize(&node, mode, 60, || active().is_ok())?;
            if !capture::is_extended_display(screen.display_id()) {
                return Err(screen::IDENTITY_LOST.into());
            }
            Ok((screen, rect))
        })
        .await
        .map_err(|e| unavailable(e.to_string()))?
        .map_err(unavailable)?;
        layout.opened(screen.source_display_key().as_deref()).await;
        let mut marker = placeholder(
            peer,
            id,
            &self.node.device_name(self.node.id()),
            WindowDirection::Source,
        );
        marker.display = false;
        marker.source_window.id = u32::MAX;
        marker.source_window.rect = rect;
        marker.source_window.title = "Independent windows".into();
        marker.geometry.rect = rect;
        marker.geometry.width = 3840;
        marker.geometry.height = 2160;
        marker.state = WindowState::Ready;
        self.apps.source = Some(Source {
            marker: marker.clone(),
            screen,
            layout,
            sender: None,
            group: String::new(),
            serial: 0,
            revision: Default::default(),
            updates: Default::default(),
            drag: None,
            pressed: capture::left_drag_point().is_some(),
            watch: Instant::now(),
        });
        if request::source_paused(&self.node) || !self.streams.independent(peer, true) {
            self.close_apps(Some(request::INTERRUPTED.into()), false).await;
            return Err(unavailable(request::INTERRUPTED));
        }
        self.publish_app(&marker);
        Ok(marker)
    }

    pub(in crate::window_share) async fn send_app(
        &mut self,
        peer: DeviceId,
        id: u32,
        pid: i32,
        original: Option<WindowRect>,
    ) -> ApiResult<()> {
        let source = self
            .apps
            .source
            .as_ref()
            .filter(|s| s.marker.peer == peer)
            .ok_or_else(|| state_error(UNAVAILABLE))?;
        if !self.streams.independent(peer, true)
            || request::source_paused(&self.node)
            || !lock(&self.handle.catalog).accepts(&source.marker.id)
        {
            return Err(unavailable(request::INTERRUPTED));
        }
        if self.apps.windows.iter().any(|s| s.session.view.source_window.id == id) {
            return Err(state_error(UNAVAILABLE));
        }
        if self
            .apps
            .windows
            .iter()
            .any(|s| s.session.view.state == WindowState::Connecting)
        {
            return Err(state_error(CONNECTING));
        }
        let slot = (0..WINDOW_SLOTS)
            .find(|slot| {
                self.apps
                    .windows
                    .iter()
                    .all(|a| independent_slot(&a.session.view.id) != Some(*slot))
            })
            .ok_or_else(|| state_error(LIMIT))?;
        let display = source.marker.geometry.rect;
        let addr = self
            .node
            .links()?
            .links()
            .by_peer(peer)
            .and_then(|l| l.remote_address)
            .ok_or_else(|| unavailable(request::INTERRUPTED))?;
        let source = self.apps.source.as_mut().unwrap();
        let first = self.apps.windows.is_empty();
        let offer = if first { Some(source.connect(addr).await?) } else { None };
        let sender = source.sender.clone().ok_or_else(|| unavailable(UNAVAILABLE))?;
        let revision = source.next_revision(slot);
        source.serial += 1;
        let session_id = format!("{}{:06x}a{slot}", source.group, source.serial);
        {
            let mut updates = lock(&source.updates);
            updates.anchor[slot] = None;
            updates.failed[slot] = false;
        }
        let node = self.node.clone();
        let catalog = self.handle.catalog.clone();
        let marker = source.marker.id.clone();
        let display_id = source.screen.display_id();
        let opened = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let allowed = || {
                !request::source_paused(&node)
                    && lock(&catalog).accepts(&marker)
                    && capture::is_extended_display(display_id)
            };
            if !allowed() {
                return Err(request::INTERRUPTED.into());
            }
            let selected = capture::windows()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|w| w.id == id && w.pid == pid)
                .ok_or(UNAVAILABLE)?;
            let before = capture::move_window_to_display(&selected, display).map_err(|e| e.to_string())?;
            let home = original.unwrap_or(before);
            let placed = (|| {
                let w = capture::window_info(&selected)
                    .filter(|w| on_screen(w.rect, display))
                    .ok_or(UNAVAILABLE)?;
                let g = capture::window_geometry(&w, revision).ok_or(UNAVAILABLE)?;
                if !allowed() {
                    return Err(request::INTERRUPTED);
                }
                sender.start_slot(slot, &w, g).map_err(|error| {
                    tracing::warn!(slot,%error,"independent capture refused");
                    UNAVAILABLE
                })?;
                Ok((w, g, home))
            })();
            if placed.is_err() {
                capture::restore_window(&selected, home);
            }
            placed.map_err(str::to_owned)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        let (window, geometry, home) = match opened {
            Ok(ok) => ok,
            Err(error) => {
                if first && let Some(sender) = source.sender.take() {
                    sender.close().await;
                }
                tracing::warn!(slot,reason=%error,"unable to send window");
                return Err(unavailable(UNAVAILABLE));
            }
        };
        let view = WindowSession {
            id: session_id.clone(),
            peer,
            source_window: window.clone(),
            geometry,
            direction: WindowDirection::Source,
            state: if first {
                WindowState::Connecting
            } else {
                WindowState::Ready
            },
            offer_sdp: None,
            error: None,
            display: false,
            source_display_key: None,
        };
        let mut app = App::new(view.clone());
        app.original = Some(home);
        self.apps.windows.push(app);
        let action = Action::AppOffer {
            id: session_id.clone(),
            window,
            geometry,
            sdp: offer,
        };
        if request::source_paused(&self.node)
            || !lock(&self.handle.catalog).accepts(&source.marker.id)
            || self.streams.send(peer, &action).is_err()
        {
            self.close_app(&session_id, Some(request::INTERRUPTED.into()), false)
                .await;
            return Err(unavailable(request::INTERRUPTED));
        }
        source.sender.as_ref().unwrap().publish_slot(slot);
        tracing::info!(
            slot,
            width = geometry.width,
            height = geometry.height,
            "independent window sent"
        );
        self.publish_app(&view);
        Ok(())
    }

    pub(super) async fn app_control(&mut self, index: usize, action: Action) {
        let Some(source) = &mut self.apps.source else { return };
        let Some(sender) = source.sender.clone() else {
            return;
        };
        let app = &mut self.apps.windows[index];
        let v = &app.session.view;
        let slot = independent_slot(&v.id).unwrap();
        match action {
            Action::Answer { id, sdp } if v.state == WindowState::Connecting => {
                let answer = tokio::time::timeout(Duration::from_secs(10), sender.answer(sdp)).await;
                if !matches!(answer, Ok(Ok(()))) {
                    self.close_app(&id, Some("Window negotiation failed".into()), true)
                        .await;
                    return;
                }
                app.session.view.state = WindowState::Ready;
                self.publish_app(&self.apps.windows[index].session.view);
            }
            Action::ViewerSize { size, .. } if app.session.viewer != Some(size) => {
                app.session.viewer = Some(size);
                app.resize_after = Some(Instant::now() + Duration::from_millis(180));
            }
            Action::AppVisibility { visible, focused, .. } => {
                let session_id = v.id.clone();
                app.visibility = Some((visible, focused));
                if focused {
                    sender.focus(slot);
                }
                if !focused || !visible {
                    app.session.input_active = false;
                    app.point = None;
                    self.input(InputCommand::WindowShareRelease {
                        session_id: session_id.clone(),
                    });
                }
                let _ = tokio::task::spawn_blocking(move || sender.set_visible(slot, visible)).await;
            }
            Action::Input { input } => self.app_input(index, input).await,
            _ => {}
        }
    }

    async fn app_input(&mut self, index: usize, input: WindowInput) {
        let app = &self.apps.windows[index];
        let v = &app.session.view;
        let peer = v.peer;
        if !input_admitted(v, app.session.last_input, self.node.id(), peer, &input)
            || !self.origin_current(peer, input.origin)
        {
            return;
        }
        let id = v.id.clone();
        let geometry = v.geometry;
        let window = v.source_window.clone();
        let active = app.session.input_active;
        let release = release_only(&input.event);
        let dragging = self.node.input_thread().is_ok_and(|t| t.status().dnd_active);
        let stop = matches!(input.event, WindowInputEvent::Release)
            || drag_blocks_input(dragging, &input.event)
            || app.visibility.is_some_and(|(vis, _)| !vis)
            || (!active && release);
        let app = &mut self.apps.windows[index];
        app.session.last_input = input.sequence;
        if stop {
            app.session.input_active = false;
            app.point = None;
            self.input(InputCommand::WindowShareRelease { session_id: id });
            return;
        }
        let point = if let WindowInputEvent::Pointer { u, v } = input.event {
            let r = geometry.rect;
            app.point = Some((r.x + u * (r.width - 1.), r.y + v * (r.height - 1.)));
            None
        } else if matches!(
            input.event,
            WindowInputEvent::Button { pressed: true, .. }
                | WindowInputEvent::Scroll { .. }
                | WindowInputEvent::Gesture { .. }
        ) && !release
        {
            let Some(p) = app.point else {
                return;
            };
            Some(p)
        } else {
            None
        };
        let check = !active || (!release && !matches!(input.event, WindowInputEvent::Pointer { .. }));
        if check {
            let ok = tokio::task::spawn_blocking(move || {
                if !capture::window_info(&window).is_some_and(|w| w.rect == geometry.rect) {
                    return false;
                }
                if !capture::window_focused(&window) && !capture::activate_window(&window) {
                    return false;
                }
                point.is_none_or(|(x, y)| capture::window_at_point(x, y).is_some_and(|w| same_window(&w, &window)))
            })
            .await
            .unwrap_or(false);
            if !ok {
                self.apps.windows[index].session.input_active = false;
                self.input(InputCommand::WindowShareRelease { session_id: id });
                return;
            }
        }
        if request::source_paused(&self.node) {
            return;
        }
        let catalog = lock(&self.handle.catalog);
        if !catalog.accepts(&id) {
            return;
        }
        if !active {
            for a in &mut self.apps.windows {
                a.session.input_active = false;
            }
            self.apps.windows[index].session.input_active = true;
            if let Some(s) = self.apps.source.as_ref().and_then(|s| s.sender.as_ref()) {
                s.focus(independent_slot(&id).unwrap());
            }
            self.input(InputCommand::WindowShareSource {
                session_id: id,
                peer,
                geometry,
            });
        }
        self.input(InputCommand::WindowShareInput(input));
    }
    pub(in crate::window_share) async fn poll_apps(&mut self) {
        let Some(source) = self.apps.source.as_mut() else {
            return;
        };
        let peer = source.marker.peer;
        let display = source.marker.geometry.rect;
        if request::source_paused(&self.node) || lock(&self.handle.catalog).blocked(&source.marker.id) {
            return;
        }
        let updates = std::mem::take(&mut *lock(&source.updates));
        if updates.interrupted {
            self.close_apps(Some(request::INTERRUPTED.into()), true).await;
            return;
        }
        let mut close = vec![];
        for app in &mut self.apps.windows {
            let v = &mut app.session.view;
            let slot = independent_slot(&v.id).unwrap();
            if updates.failed[slot] {
                close.push(v.id.clone());
                continue;
            }
            if let Some(g) = updates.anchor[slot]
                && g.rtp_timestamp.is_some()
                && g.revision == v.geometry.revision
                && geometry_newer(v.geometry, g)
            {
                v.geometry = g;
                if self
                    .streams
                    .send(
                        peer,
                        &Action::Geometry {
                            id: v.id.clone(),
                            geometry: g,
                            source_display_key: None,
                        },
                    )
                    .is_err()
                {
                    close.push(v.id.clone());
                    continue;
                }
                lock(&self.handle.catalog).publish(v);
                self.node.emit(ApiEvent::WindowShare { session: v.clone() });
            }
        }
        for id in close {
            self.close_app(&id, Some(UNAVAILABLE.into()), true).await;
        }
        let source = self.apps.source.as_mut().unwrap();
        // A drop is accepted only for a title bar that started off the receiving
        // display and actually moved there. Never publish existing windows by scan.
        if let Some((x, y)) = capture::left_drag_point() {
            if !source.pressed {
                source.pressed = true;
                if !contains(display, x, y) {
                    source.drag = capture::window_at_point(x, y)
                        .filter(|w| y - w.rect.y < 56. && !on_screen(w.rect, display))
                        .map(|w| (w, x, y));
                }
            }
        } else if source.pressed {
            source.pressed = false;
            if let Some((before, x, y)) = source.drag.take()
                && let Some(after) = capture::window_info(&before)
                && drop_inside(before.rect, after.rect, display)
                && !self
                    .apps
                    .windows
                    .iter()
                    .any(|app| same_window(&before, &app.session.view.source_window))
            {
                capture::return_drop_pointer(display, x, y);
                if let Err(error) = self.send_app(peer, before.id, before.pid, Some(before.rect)).await {
                    let _ = tokio::task::spawn_blocking(move || capture::restore_window(&before, before.rect)).await;
                    tracing::warn!(?error, "independent window drop returned");
                    if let Some(s) = &mut self.apps.source {
                        let mut report = s.marker.clone();
                        report.error = Some(match error {
                            ApiError::InvalidState { message } | ApiError::Unavailable { message } => message,
                            _ => UNAVAILABLE.into(),
                        });
                        self.node.emit(ApiEvent::WindowShare { session: report });
                    }
                }
                return;
            }
        }
        let now = Instant::now();
        if now.duration_since(source.watch) < WATCH {
            return;
        }
        source.watch = now;
        if source.screen.verify_binding().is_err()
            || !capture::is_extended_display(source.screen.display_id())
            || !request::recording::allowed()
        {
            self.close_apps(Some(screen::IDENTITY_LOST.into()), true).await;
            return;
        }
        if let Ok(rect) = source.screen.bounds()
            && rect != display
        {
            source.marker.geometry.rect = rect;
            source.marker.source_window.rect = rect;
            source.drag = None;
            self.publish_app(&self.apps.source.as_ref().unwrap().marker);
        }
        for i in (0..self.apps.windows.len()).rev() {
            if let Err(error) = self.refresh_window(i).await {
                let id = self.apps.windows[i].session.view.id.clone();
                self.close_app(&id, error, true).await;
            }
        }
    }

    async fn refresh_window(&mut self, index: usize) -> Result<(), Option<String>> {
        let source = self.apps.source.as_mut().unwrap();
        let app = &mut self.apps.windows[index];
        let s = &mut app.session;
        let v = &s.view;
        if v.state != WindowState::Ready {
            return Ok(());
        }
        let display = source.marker.geometry.rect;
        let slot = independent_slot(&v.id).unwrap();
        let old = v.source_window.clone();
        let requested = if app.resize_after.is_some_and(|at| at <= Instant::now()) {
            app.resize_after = None;
            s.viewer
        } else {
            None
        };
        let window = tokio::task::spawn_blocking(move || {
            if let Some(size) = requested {
                let w = (f64::from(size.width) / size.scale).round();
                let h = (f64::from(size.height) / size.scale).round();
                if w >= 100. && h >= 60. && ((old.rect.width - w).abs() > 1. || (old.rect.height - h).abs() > 1.) {
                    capture::resize_window(&old, w, h);
                }
            }
            capture::window_info(&old)
        })
        .await
        .ok()
        .flatten()
        .ok_or(None)?;
        if !on_screen(window.rect, display) {
            // The user has already brought it back. Keep their chosen position.
            app.original = None;
            return Err(None);
        }
        if v.source_window.rect == window.rect && requested.is_none() {
            return Ok(());
        }
        let mut g =
            capture::window_geometry(&window, source.revision[slot] + 1).ok_or_else(|| Some(UNAVAILABLE.into()))?;
        if let Some(size) = s.viewer {
            let (w, h) = (g.width, g.height);
            (g.width, g.height) = encode_size(
                (w, h),
                Some(ViewerSize {
                    width: w.min(size.width),
                    height: h.min(size.height),
                    ..size
                }),
            );
        }
        if v.geometry.rect == g.rect && v.geometry.width == g.width && v.geometry.height == g.height {
            return Ok(());
        }
        source.next_revision(slot);
        let sender = source.sender.clone().unwrap();
        tokio::task::spawn_blocking(move || sender.resize_slot(slot, g))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| Some(UNAVAILABLE.into()))?;
        s.view.geometry = g;
        s.view.source_window = window;
        app.point = None;
        s.input_active = false;
        let view = s.view.clone();
        self.input(InputCommand::WindowShareRelease {
            session_id: view.id.clone(),
        });
        self.streams
            .send(
                view.peer,
                &Action::Geometry {
                    id: view.id.clone(),
                    geometry: g,
                    source_display_key: None,
                },
            )
            .map_err(|_| Some(request::INTERRUPTED.into()))?;
        self.publish_app(&view);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dropping_a_title_bar_requires_crossing_to_the_dedicated_display() {
        let display = WindowRect {
            x: -1920.,
            y: -100.,
            width: 1920.,
            height: 1080.,
        };
        let left = WindowRect {
            x: -1700.,
            y: 0.,
            width: 800.,
            height: 500.,
        };
        let right = WindowRect { x: 360., ..left };
        assert!(drop_inside(right, left, display));
        assert!(!drop_inside(left, left, display));
        assert!(!drop_inside(right, WindowRect { x: -300., ..right }, display));
        assert!(!drop_inside(right, WindowRect { y: 970., ..left }, display));
    }
}

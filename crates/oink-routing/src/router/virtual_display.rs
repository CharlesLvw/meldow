//! This computer's own virtual displays. The person sees their picture on a monitor of
//! another computer, so the pointer goes where that monitor stands on the desk.
use super::*;

impl Router {
    /// The system moves the cursor onto a virtual display wherever that touches a screen
    /// natively. Where it may not go, continue as if it had stopped at the edge.
    pub(super) fn virtual_local_motion(
        &mut self,
        dx: f64,
        dy: f64,
        cursor: Option<Point>,
        now: Micros,
    ) -> Option<Disposition> {
        let at = self.cursor_off_virtual(cursor?, (dx, dy))?;
        // The replay outside the hook decides; the system must not cross before that.
        if !self.mouse_local() && self.defer_system_clip_motion(dx, dy, cursor, now) {
            return Some(Disposition::Swallow);
        }
        if self.local_motion_unconstrained(dx, dy, Some(at), now) == Disposition::Pass {
            self.out
                .push(Output::Inject(InjectEvent::MoveToWithDelta { pos: at, dx, dy }));
        }
        Some(Disposition::Swallow)
    }

    /// Where the cursor belongs instead: on the screen it came from, else on the nearest
    /// one. `None` when it may stay, which includes everything a held button drags.
    fn cursor_off_virtual(&self, cursor: Point, delta: (f64, f64)) -> Option<Point> {
        if !(self.mouse_local() || self.has_pointer_focus()) || self.game_mode().active || self.dragging() {
            return None;
        }
        let display = self.displays.iter().find(|d| d.bounds.contains(cursor))?;
        let screen = ScreenId::new(self.me(), &display.key);
        if !self.layout.is_virtual_display(&screen) {
            return None;
        }
        let from = if self.mouse_local() {
            self.local_cursor.as_ref()
        } else {
            self.pointer.as_ref()
        }
        .filter(|p| p.screen != screen);
        if let Some(monitor) = self.layout.shown_on(&screen) {
            if self.mouse_local() {
                return None;
            }
            let from = from?;
            // Twice the way, because on the first pixel the cursor has hardly left its screen.
            let way = (2. * (cursor.x - from.local.x), 2. * (cursor.y - from.local.y));
            let exit = self.layout.first_portal_native(from, way)?;
            let to = ScreenId::new(exit.to.screen.device, exit.to.screen.display);
            if to == monitor || to.device == self.me() {
                return None;
            }
        }
        from.filter(|p| self.on_plane(&p.screen))
            .and_then(|p| {
                let bounds = self.displays.iter().find(|d| d.key == p.screen.display)?.bounds;
                Some(bounds.clamp(Point::new(p.local.x + delta.0, p.local.y + delta.1)))
            })
            .or_else(|| self.nearest_placed(cursor).map(|at| at.local))
    }

    /// The system joins the picture and an own screen wherever the two touch natively. On the
    /// desk the way leads to another height there, or to another screen. A held button keeps
    /// the crossing of the system, because what it drags follows the cursor.
    pub(super) fn across_picture(&self, from: &ScreenPos, to: &ScreenPos, delta: (f64, f64)) -> Option<ScreenPos> {
        if from.screen == to.screen
            || from.screen.device != to.screen.device
            || ![from, to].iter().any(|p| self.layout.is_virtual_display(&p.screen))
            || self.dragging()
        {
            return None;
        }
        // Twice the way, because on the first pixel the cursor has hardly left its screen.
        let exit = self.layout.first_portal_native(from, (2. * delta.0, 2. * delta.1))?.to;
        let there = self.own_picture(ScreenPos::new(
            ScreenId::new(exit.screen.device, exit.screen.display),
            exit.local,
        ));
        (there.screen.device == self.me()).then_some(there)
    }

    /// The picture has left its monitor. The pointer on it goes on as the pointer of that
    /// monitor's computer at the same spot, or returns to a screen of this computer.
    pub(super) fn leave_virtual_display(&mut self, before: &dyn LayoutQuery) {
        if self.mouse_local() || !self.has_pointer_focus() || self.game_mode().active || self.dragging() {
            return;
        }
        let Some(at) = self.pointer.clone() else { return };
        let real = self.placed(at.clone());
        if real == at {
            return;
        }
        let there = before.shown_on(&at.screen).and_then(|monitor| {
            let local = self.layout.from_plane(&monitor, before.to_plane(&at)?)?;
            Some(ScreenPos::new(monitor, local))
        });
        self.pointer = Some(real.clone());
        match there.filter(|p| self.input_ready(p.screen.device) && !self.leave_blocked()) {
            Some(there) => self.hand_off(there, None),
            None => self.out.push(Output::Inject(InjectEvent::MoveTo { pos: real.local })),
        }
    }

    /// A virtual display that shows this computer's picture on the monitor of `to` takes its
    /// place there: for this computer's own mouse, and for whatever a held button drags.
    pub(super) fn own_picture(&self, to: ScreenPos) -> ScreenPos {
        self.displays
            .iter()
            .map(|d| ScreenId::new(self.me(), &d.key))
            .find(|screen| self.layout.shown_on(screen).as_ref() == Some(&to.screen))
            .and_then(|screen| {
                let local = self.layout.from_plane(&screen, self.layout.to_plane(&to)?)?;
                Some(ScreenPos::new(screen, local))
            })
            .unwrap_or(to)
    }

    /// Nobody sees a virtual display without a place. Go on from the nearest screen instead.
    pub(super) fn placed(&self, at: ScreenPos) -> ScreenPos {
        if !self.layout.is_virtual_display(&at.screen) || self.on_plane(&at.screen) {
            return at;
        }
        self.nearest_placed(at.local).unwrap_or(at)
    }

    pub(super) fn dragging(&self) -> bool {
        self.pointer_buttons_held() || self.handoff_blocked()
    }

    fn on_plane(&self, screen: &ScreenId) -> bool {
        self.layout.reference_per_native_unit(screen).is_some()
    }

    fn nearest_placed(&self, p: Point) -> Option<ScreenPos> {
        let distance = |at: &ScreenPos| (at.local.x - p.x).hypot(at.local.y - p.y);
        self.displays
            .iter()
            .map(|d| ScreenPos::new(ScreenId::new(self.me(), &d.key), d.bounds.clamp(p)))
            .filter(|at| self.on_plane(&at.screen))
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
    }
}

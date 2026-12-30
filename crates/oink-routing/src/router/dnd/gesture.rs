//! Exit identity, normal pressure and landing have one lifetime across native
//! detection, hosted drags, and delayed hold/export acknowledgements.
use super::*;
use crate::router::ExitEdge;

/// A hand pushes in strokes. A longer pause means that it has stopped.
const PUSH_PAUSE_US: u64 = 250_000;

#[derive(Clone, Debug)]
pub(in crate::router) struct EdgeGesture {
    pub edge: ExitEdge,
    pub landing: ScreenPos,
    pub at: Point,
    probe_at: Point,
    pressure: DampingDepth,
    pub crossing: Option<std::time::Instant>,
    /// Start and last moment of the pushing that goes on.
    pushing: Option<(u64, u64)>,
    /// A native probe looks for dragged content here.
    pub probed: bool,
    /// The gesture for a window has been reported for this approach.
    pub asked: bool,
}
impl EdgeGesture {
    #[cfg(test)]
    pub fn fixture(source: DeviceId, target: DeviceId, at: Point, normal: (f64, f64), pressure: f64) -> Self {
        let mut gesture = Self::new(
            ExitEdge::fixture(crate::ScreenId::new(source, "screen"), normal),
            ScreenPos::new(crate::ScreenId::new(target, "screen"), at),
            at,
        );
        gesture.push(pressure, 1., 0);
        gesture
    }

    pub fn new(edge: ExitEdge, landing: ScreenPos, at: Point) -> Self {
        Self {
            edge,
            landing,
            at,
            probe_at: at,
            pressure: DampingDepth::default(),
            crossing: None,
            pushing: None,
            probed: true,
            asked: false,
        }
    }
    pub fn same_edge(&self, edge: &ExitEdge, landing: &ScreenPos) -> bool {
        self.edge == *edge && self.landing.screen == landing.screen
    }
    pub fn select(&mut self, edge: ExitEdge, landing: ScreenPos, at: Point) {
        if !self.same_edge(&edge, &landing) {
            self.pressure = DampingDepth::default();
            self.crossing = None;
            self.pushing = None;
            self.asked = false;
        }
        self.edge = edge;
        self.landing = landing;
        self.at = at;
    }
    pub fn push(&mut self, amount: f64, threshold: f64, now: u64) {
        self.pressure.push(amount);
        if amount > 0. {
            let since = self
                .pushing
                .filter(|(_, last)| now.saturating_sub(*last) <= PUSH_PAUSE_US)
                .map_or(now, |(since, _)| since);
            self.pushing = Some((since, now));
        }
        if self.crossed(threshold) {
            self.crossing.get_or_insert_with(std::time::Instant::now);
        }
    }
    pub fn crossed(&self, threshold: f64) -> bool {
        self.pressure.crossed(threshold)
    }
    pub fn pushed_for(&self, time: u64) -> bool {
        self.pushing
            .is_some_and(|(since, last)| last.saturating_sub(since) >= time)
    }
    pub fn follow(&mut self, at: Point, landing: ScreenPos) {
        self.at = at;
        // Tangent movement never adds pressure or replays normal travel already
        // paid when the gesture selected this portal.
        if self.edge.normal.0 == 0. {
            self.landing.local.x = landing.local.x;
        } else {
            self.landing.local.y = landing.local.y;
        }
    }
    pub fn follow_probe(&mut self) -> bool {
        let moved = self.probed
            && ((self.probe_at.x - self.at.x).abs() > PROBE_FOLLOW_UNITS
                || (self.probe_at.y - self.at.y).abs() > PROBE_FOLLOW_UNITS);
        if moved {
            self.probe_at = self.at;
        }
        moved
    }
}

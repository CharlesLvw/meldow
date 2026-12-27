//! Resize only the dedicated desktop. Preserve its origin unless it would
//! overlap another screen or leave a gap across which a window cannot move.
use crate::{settings::Mode, topology::Route};

pub(super) fn same_binding(original: &Route, current: &Route) -> bool {
    original.same_monitor(current) && original.source == current.source
}

pub(super) fn position(screens: &[Route], current: &Route, mode: Mode) -> Option<(i32, i32)> {
    let (width, height) = (i64::from(mode.width), i64::from(mode.height));
    let (x, y) = (i64::from(current.x), i64::from(current.y));
    let mut next = Route {
        width: mode.width,
        height: mode.height,
        ..current.clone()
    };
    let mut best = None;
    let mut distance = i64::MAX;
    let mut candidate = |left: i64, top: i64| {
        let delta = (left - x).abs() + (top - y).abs();
        if delta >= distance {
            return;
        }
        let (Ok(left), Ok(top)) = (i32::try_from(left), i32::try_from(top)) else {
            return;
        };
        next.x = left;
        next.y = top;
        if !next.primary() && !screens.iter().any(|r| next.overlaps(r)) {
            best = Some((left, top));
            distance = delta;
        }
    };
    for screen in screens {
        let (left, top) = (i64::from(screen.x), i64::from(screen.y));
        let right = left + i64::from(screen.width);
        let bottom = top + i64::from(screen.height);
        // These candidates each share at least one pixel of edge. Include
        // both ends so another display blocking the nearest edge can be avoided.
        for cx in [x.clamp(left - width + 1, right - 1), left, right - width] {
            candidate(cx, top - height);
            candidate(cx, bottom);
        }
        for cy in [y.clamp(top - height + 1, bottom - 1), top, bottom - height] {
            candidate(left - width, cy);
            candidate(right, cy);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::topology::Endpoint;

    fn screen(id: u32, x: i32, y: i32) -> Route {
        let endpoint = Endpoint { adapter: (1, 2), id };
        Route {
            source: endpoint,
            target: endpoint,
            key: format!("monitor-{id}"),
            x,
            y,
            width: 1920,
            height: 1080,
            format: 4,
            rotation: 1,
            scaling: 1,
            refresh: (60, 1),
        }
    }

    #[test]
    fn resized_targets_stay_reachable_without_moving_other_screens() {
        let original = [screen(1, 0, 0), screen(2, 1920, -120)];
        let smaller = Mode {
            width: 1600,
            height: 900,
            hz: 60,
        };
        let larger = Mode {
            width: 2560,
            height: 1440,
            hz: 120,
        };
        let right = screen(3, 3840, 22);
        let left = screen(3, -1920, 80);
        let top = screen(3, 0, -1080);
        assert_eq!(position(&original, &right, larger), Some((3840, 22)));
        assert_eq!(position(&original, &left, larger), Some((-2560, 80)));
        assert_eq!(position(&original, &left, smaller), Some((-1600, 80)));
        assert_eq!(position(&original, &top, smaller), Some((0, -900)));
        // Above the primary, growing right would collide with the taller second screen.
        let (x, y) = position(&original, &top, larger).unwrap();
        let grown = Route {
            x,
            y,
            width: larger.width,
            height: larger.height,
            ..top
        };
        assert!(original.iter().all(|screen| !screen.overlaps(&grown)));
    }

    #[test]
    fn a_reused_gdi_name_never_overrides_the_monitor_path_or_adapter() {
        // Even a new device given the same DISPLAYn, coordinates and mode
        // must still have the original PnP key and the exact CCD endpoints.
        let original = screen(2, 1920, 0);
        let mut next = original.clone();
        next.width = 1600;
        assert!(same_binding(&original, &next));
        next.key = "replacement".into();
        assert!(!same_binding(&original, &next));
        next.key = original.key.clone();
        next.source.adapter.1 += 1;
        assert!(!same_binding(&original, &next));
        next.source = original.source;
        next.target.id += 1;
        assert!(!same_binding(&original, &next));
    }
}

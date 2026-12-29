//! Where a shared window stands, in physical pixels of the desktop.
use oink_foundation::window_share::WindowRect;

/// The rectangle `SetWindowPos` needs to give the visible frame its place. It
/// counts the invisible borders that `window` has around `frame`.
pub(super) fn with_borders(target: WindowRect, window: WindowRect, frame: WindowRect) -> WindowRect {
    WindowRect {
        x: target.x + window.x - frame.x,
        y: target.y + window.y - frame.y,
        width: target.width + window.width - frame.width,
        height: target.height + window.height - frame.height,
    }
}

/// The lower right corner of `area`, both edges flush, and no larger than it.
/// Windows keeps menus inside the monitor. Here they stay inside the window
/// too, and its picture holds nothing that lies outside.
pub(super) fn corner((width, height): (f64, f64), area: WindowRect) -> WindowRect {
    let (width, height) = (width.min(area.width), height.min(area.height));
    WindowRect {
        x: area.x + area.width - width,
        y: area.y + area.height - height,
        width,
        height,
    }
}

/// The part of `work` for a window that stands `place` steps away from the lower right corner,
/// behind as many smaller ones. A step is a little wider than the invisible border of a window,
/// so a strip of each one stays uncovered by the next.
pub(super) fn row(work: WindowRect, place: u32, scale: f64) -> WindowRect {
    const STEP: f64 = 8.;
    let away = (f64::from(place) * STEP * scale).round();
    WindowRect {
        width: work.width - away,
        height: work.height - away,
        ..work
    }
}

/// The part of `work` above and to the left of the window's lower right corner,
/// in which it can take another size without moving that corner.
pub(super) fn up_to_corner(frame: WindowRect, work: WindowRect) -> WindowRect {
    WindowRect {
        width: frame.x + frame.width - work.x,
        height: frame.y + frame.height - work.y,
        ..work
    }
}

/// The same size in points on a monitor with another scale.
pub(super) fn rescaled(frame: WindowRect, from: f64, to: f64) -> (f64, f64) {
    ((frame.width * to / from).round(), (frame.height * to / from).round())
}

/// A frame is all that is kept of a window's old place. The exact work area
/// of a monitor stands for a maximized window.
pub(super) fn was_maximized(frame: WindowRect, work: WindowRect) -> bool {
    frame == work
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> WindowRect {
        WindowRect { x, y, width, height }
    }

    /// A second monitor to the left, with a task bar at its lower edge.
    const WORK: WindowRect = WindowRect {
        x: -1920.,
        y: -200.,
        width: 1920.,
        height: 1032.,
    };

    #[test]
    fn invisible_borders_are_added_around_the_requested_frame() {
        // As Windows 10 and 11 draw a resizable window at 96 DPI.
        let (window, frame) = (rect(93., 100., 814., 607.), rect(100., 100., 800., 600.));
        assert_eq!(
            with_borders(rect(-50., 20., 640., 480.), window, frame),
            rect(-57., 20., 654., 487.)
        );
        // A window that draws its own frame has none.
        assert_eq!(with_borders(WORK, frame, frame), WORK);
    }

    #[test]
    fn a_window_stands_flush_in_the_lower_right_corner_and_never_exceeds_the_area() {
        assert_eq!(corner((800., 600.), WORK), rect(-800., 232., 800., 600.));
        assert_eq!(corner((2400., 600.), WORK), rect(-1920., 232., 1920., 600.));
        assert_eq!(corner((2400., 1600.), WORK), WORK);
    }

    #[test]
    fn windows_in_a_row_leave_a_strip_of_each_other_and_stay_on_the_monitor() {
        assert_eq!(row(WORK, 0, 1.5), WORK);
        assert_eq!(corner((800., 600.), row(WORK, 1, 1.5)), rect(-812., 220., 800., 600.));
        assert_eq!(corner((2400., 600.), row(WORK, 2, 1.)), rect(-1920., 216., 1904., 600.));
    }

    #[test]
    fn a_new_size_keeps_the_corner_and_stays_on_the_monitor() {
        let parked = corner((800., 600.), WORK);
        assert_eq!(up_to_corner(parked, WORK), WORK);
        // Moved since: 100 pixels up and 300 to the left.
        let moved = rect(parked.x - 300., parked.y - 100., 800., 600.);
        let area = up_to_corner(moved, WORK);
        assert_eq!(corner((1000., 700.), area), rect(-1300., 32., 1000., 700.));
        assert_eq!(corner((4000., 4000.), area), rect(-1920., -200., 1620., 932.));
    }

    #[test]
    fn a_window_keeps_its_size_in_points_on_a_monitor_of_another_scale() {
        let frame = rect(300., 200., 1201., 901.);
        assert_eq!(rescaled(frame, 1.5, 1.), (801., 601.));
        assert_eq!(rescaled(frame, 1., 1.25), (1501., 1126.));
        assert_eq!(rescaled(frame, 1.25, 1.25), (1201., 901.));
    }

    #[test]
    fn only_the_exact_work_area_stands_for_a_maximized_window() {
        assert!(was_maximized(WORK, WORK));
        assert!(!was_maximized(rect(-1920., -200., 1920., 1031.), WORK));
        assert!(!was_maximized(rect(-1920., -200., 1920., 1080.), WORK));
    }
}

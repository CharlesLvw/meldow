//! Where a shared window stands and what lies over it, in physical pixels of
//! the desktop.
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

/// Where the visible `frame` of a window begins in a picture of that window which shows some of the
/// invisible borders as well. Windows leaves them in the pictures of a maximized window, and below one
/// that has come up from the taskbar. None for a picture without them, and for one of another size: the
/// window had that before, or Windows enlarges its program.
pub(super) fn frame_in_picture(
    picture: (u32, u32),
    window: WindowRect,
    frame: WindowRect,
    maximized: bool,
) -> Option<(u32, u32)> {
    let (width, height) = (f64::from(picture.0), f64::from(picture.1));
    let with_borders = if maximized {
        (frame.width..=window.width).contains(&width) && (frame.height..=window.height).contains(&height)
    } else {
        (width, height) == (frame.width, window.height)
    };
    if !with_borders || (width, height) == (frame.width, frame.height) {
        return None;
    }
    // It lacks as much on the left as on the right, and nothing at the top.
    let left = frame.x - window.x - (window.width - width) / 2.;
    let within = |from: f64, spare: f64| from.clamp(0., spare) as u32;
    Some((
        within(left, width - frame.width),
        within(frame.y - window.y, height - frame.height),
    ))
}

/// Whether the two have an area in common.
pub(super) fn touch(a: WindowRect, b: WindowRect) -> bool {
    a.x.max(b.x) < (a.x + a.width).min(b.x + b.width) && a.y.max(b.y) < (a.y + a.height).min(b.y + b.height)
}

pub(super) fn contains(outer: WindowRect, inner: WindowRect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.x + outer.width >= inner.x + inner.width
        && outer.y + outer.height >= inner.y + inner.height
}

/// Where a dialog is seen in the picture of its window. One that does not stand there as a whole comes
/// into the middle. Of a larger one the lower right part is seen, which has the buttons.
pub(super) fn inside(dialog: WindowRect, window: WindowRect) -> WindowRect {
    let middle = |from: f64, spare: f64| from + (spare / 2.).floor().min(spare);
    if contains(window, dialog) {
        return dialog;
    }
    WindowRect {
        x: middle(window.x, window.width - dialog.width),
        y: middle(window.y, window.height - dialog.height),
        ..dialog
    }
}

/// A window that stands in front of the shared one and touches its frame.
pub(super) struct InFront<W> {
    pub(super) window: W,
    pub(super) frame: WindowRect,
    pub(super) kind: Kind,
}

pub(super) enum Kind {
    /// An ordinary window, or a menu or a dialog of one.
    Ordinary,
    /// Of the shared window's program, or of the system.
    Own,
    /// Of another program, like the list of an input method.
    Foreign,
}

/// What lies over the shared window.
#[derive(Debug, PartialEq)]
pub(in super::super) enum Over<W> {
    Nothing,
    /// A menu, a drop-down list, a tooltip, a dialog or the list of an input method.
    Something,
    /// Another window or its menu, which must never get into the picture.
    Another(W),
}

pub(super) fn over<W>(window: WindowRect, in_front: impl IntoIterator<Item = InFront<W>>) -> Over<W> {
    let mut over = Over::Nothing;
    for front in in_front {
        match front.kind {
            Kind::Ordinary => return Over::Another(front.window),
            // A transparent overlay. It lies over everything and has nothing to show.
            Kind::Foreign if contains(front.frame, window) => {}
            Kind::Own | Kind::Foreign => over = Over::Something,
        }
    }
    over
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

    #[test]
    fn a_picture_with_invisible_borders_is_cut_to_the_visible_frame() {
        // As Windows Server 2022 gives them at 96 DPI.
        let (window, frame) = (rect(193., 160., 360., 240.), rect(200., 160., 346., 233.));
        assert_eq!(frame_in_picture((346, 233), window, frame, false), None);
        assert_eq!(frame_in_picture((346, 240), window, frame, false), Some((0, 0)));
        let (full, work) = (rect(-8., -8., 1040., 744.), rect(0., 0., 1024., 728.));
        assert_eq!(frame_in_picture((1026, 737), full, work, true), Some((1, 8)));
        assert_eq!(frame_in_picture((1040, 744), full, work, true), Some((8, 8)));
        assert_eq!(frame_in_picture((1024, 728), full, work, true), None);
        // From before a resize, from before it was maximized, and of a program that Windows enlarges.
        for (picture, window, frame, maximized) in [
            ((346, 239), window, frame, false),
            ((350, 236), window, frame, false),
            ((346, 233), full, work, true),
            ((683, 486), full, work, true),
            ((231, 156), window, frame, false),
        ] {
            assert_eq!(frame_in_picture(picture, window, frame, maximized), None, "{picture:?}");
        }
        // A border on one side only never leads out of the picture.
        let uneven = rect(-16., 0., 1040., 728.);
        assert_eq!(frame_in_picture((1030, 728), uneven, work, true), Some((6, 0)));
    }

    #[test]
    fn windows_side_by_side_do_not_touch() {
        let window = rect(-800., 232., 800., 600.);
        assert!(touch(window, rect(-801., 100., 2., 133.)) && touch(WORK, window) && touch(window, WORK));
        assert!(!touch(window, rect(-900., 232., 100., 600.)) && !touch(window, rect(-800., 832., 800., 48.)));
        // Some programs keep an empty window in front.
        assert!(!touch(window, rect(-700., 300., 0., 0.)));
        assert!(contains(WORK, window) && contains(window, window));
        assert!(!contains(window, WORK) && !contains(WORK, rect(-801., 232., 802., 600.)));
    }

    #[test]
    fn a_dialog_comes_into_the_middle_of_its_window_and_a_larger_one_shows_its_buttons() {
        let window = corner((460., 340.), WORK);
        // As Windows centres a message on the monitor.
        assert_eq!(
            inside(rect(-1136., 238., 352., 156.), window),
            rect(-406., 584., 352., 156.)
        );
        // Seen in part.
        assert_eq!(
            inside(rect(-500., 600., 352., 157.), window),
            rect(-406., 583., 352., 157.)
        );
        // A person may move it within the window.
        let moved = rect(-460., 676., 352., 156.);
        assert_eq!(inside(moved, window), moved);
        // Larger, and then only wider.
        let files = inside(rect(-1200., 100., 960., 600.), window);
        assert_eq!(files, rect(-960., 232., 960., 600.));
        assert_eq!(inside(files, window), files);
        assert_eq!(
            inside(rect(-1200., 100., 600., 200.), window),
            rect(-600., 562., 600., 200.)
        );
    }

    #[test]
    fn only_menus_dialogs_and_input_lists_lie_over_a_window() {
        let window = corner((800., 600.), WORK);
        let look = |in_front: Vec<(&'static str, Kind, WindowRect)>| {
            let in_front = in_front
                .into_iter()
                .map(|(window, kind, frame)| InFront { window, frame, kind });
            over(window, in_front)
        };
        let menu = || ("menu", Kind::Own, rect(-760., 260., 200., 300.));
        let overlay = || ("overlay", Kind::Foreign, WORK);
        assert_eq!(look(vec![]), Over::Nothing);
        assert_eq!(look(vec![menu()]), Over::Something);
        // Larger than its window.
        assert_eq!(look(vec![("dialog", Kind::Own, WORK)]), Over::Something);
        let list = ("input method", Kind::Foreign, rect(-700., 500., 320., 40.));
        assert_eq!(look(vec![list]), Over::Something);

        assert_eq!(look(vec![overlay()]), Over::Nothing);
        assert_eq!(look(vec![overlay(), menu(), overlay()]), Over::Something);
        // Another window in front, no matter what else is there.
        let browser = ("browser", Kind::Ordinary, rect(-1000., 100., 400., 300.));
        assert_eq!(look(vec![menu(), browser, overlay()]), Over::Another("browser"));
    }
}

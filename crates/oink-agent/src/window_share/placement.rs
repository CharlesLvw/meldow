//! Where the extended display stands on this desktop. The system wants every display to touch
//! another one, so it stands beside the real screens, as near as possible to the monitor that
//! shows it on the desk. A window dragged towards that monitor then arrives on the display.
use crate::node::Node;
use oink_display::{
    arrangement::{NativeConfiguration, NativeOrigin, snap_beside},
    layout::Layout,
};
use oink_foundation::{DeviceId, Point, Rect, window_share::WindowRect};

/// Called under the platform observation gate, on the blocking worker.
/// No valid plan (including a mirrored or stale display) means no OS edit.
pub(super) fn arrange(node: &Node, key: &str, current: WindowRect, viewer: DeviceId, monitor: Option<&str>) {
    let Some(backend) = node.inner.display_backend.as_ref() else {
        return;
    };
    let Ok(native) = backend.native_configuration() else {
        return;
    };
    let current = Rect::new(current.x, current.y, current.width, current.height);
    if !native.sources().any(|d| d.key == key && d.bounds == current) {
        return;
    }
    let (layout, _, _) = node.layout();
    let Some(origins) = plan(&layout, node.id(), &native, key, viewer, monitor) else {
        return;
    };
    let stays = Point::new(current.x, current.y);
    if origins.iter().any(|o| o.key == key && o.origin == stays) {
        return;
    }
    // Both backends revalidate the snapshot. On macOS a separate
    // process writes it to avoid blocking the owning Quartz process.
    match backend.apply_native_origins(&native, &origins) {
        Ok(_) => tracing::info!("placed the extended display towards the monitor that shows it"),
        Err(error) => tracing::warn!(%error, "could not place the extended display"),
    }
}

fn plan(
    layout: &Layout,
    local: DeviceId,
    native: &NativeConfiguration,
    key: &str,
    viewer: DeviceId,
    monitor: Option<&str>,
) -> Option<Vec<NativeOrigin>> {
    if native.displays.iter().any(|d| d.mirror_of.is_some()) {
        return None;
    }
    let moving = native.displays.iter().position(|d| d.key == key && !d.primary)?;
    let (offset, scale) = layout.device_transform(local)?;
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    let screens = || layout.screens.iter().filter(move |s| s.id.device == viewer);
    // The viewer opens on its main monitor and reports another one afterwards.
    let shown = screens()
        .find(|s| Some(s.id.display.as_str()) == monitor)
        .or_else(|| screens().find(|s| s.primary))?;
    let bounds: Vec<_> = native.sources().map(|d| d.bounds).collect();
    let (center, size) = (shown.rect.center(), bounds[moving]);
    let desired = Point::new(
        (center.x - offset.x) / scale - size.w / 2.,
        (center.y - offset.y) / scale - size.h / 2.,
    );
    let next = snap_beside(&bounds, moving, desired).ok()?;
    let origins = native
        .sources()
        .enumerate()
        .map(|(i, d)| NativeOrigin {
            key: d.key.clone(),
            origin: if i == moving {
                next
            } else {
                Point::new(d.bounds.x, d.bounds.y)
            },
        })
        .collect::<Vec<_>>();
    native.with_origins(&origins).ok()?;
    Some(origins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_display::arrangement::NativeDisplay;
    use oink_foundation::display::DisplayInfo;

    const MAC: DeviceId = DeviceId([1; 32]);
    const WIN: DeviceId = DeviceId([2; 32]);
    const MAIN: Rect = Rect::new(0., 0., 1470., 956.);
    const EXTERNAL: Rect = Rect::new(-450., -1080., 1920., 1080.);
    const VIEWER: Rect = Rect::new(0., 0., 2560., 1440.);
    const UPPER: Rect = Rect::new(0., -1440., 2560., 1440.);
    const MAC_SCALE: f64 = 0.7045705743146736 / 1470.;
    const WIN_SCALE: f64 = 0.8702623906705538 / 2560.;

    fn display(key: &str, bounds: Rect) -> DisplayInfo {
        DisplayInfo {
            key: key.into(),
            name: key.into(),
            bounds,
            pixel_width: bounds.w as u32,
            pixel_height: bounds.h as u32,
            reference_extent: None,
            rotation_deg: 0,
            is_primary: matches!(key, "main" | "viewer"),
            is_builtin: key == "main",
            is_virtual: key == "extension",
        }
    }

    fn native(displays: &[(&str, Rect)]) -> NativeConfiguration {
        NativeConfiguration {
            displays: displays
                .iter()
                .map(|(key, bounds)| NativeDisplay {
                    key: (*key).into(),
                    bounds: *bounds,
                    primary: *key == "main",
                    mirror_of: None,
                    mode: String::new(),
                })
                .collect(),
        }
    }

    /// Two monitors of the Windows PC stand one above the other. The left edge of the
    /// lower one touches the Mac's main screen, 65 points above it.
    fn desk() -> Layout {
        let mut layout = Layout::auto(&[
            (MAC, vec![display("main", MAIN), display("external", EXTERNAL)]),
            (WIN, vec![display("viewer", VIEWER), display("upper", UPPER)]),
        ]);
        layout.place_device(MAC, Point::default(), MAC_SCALE, true);
        layout.place_device(WIN, Point::new(1470. * MAC_SCALE, -65. * MAC_SCALE), WIN_SCALE, true);
        layout
    }

    /// The extension's new origin. Nothing else may move.
    fn placed(layout: &Layout, source: DeviceId, before: &NativeConfiguration, viewer: DeviceId) -> [Point; 3] {
        [None, Some("upper"), Some("unplugged")].map(|monitor| {
            let origins = plan(layout, source, before, "extension", viewer, monitor).unwrap();
            let after = before.with_origins(&origins).unwrap();
            for real in before.sources().filter(|d| d.key != "extension") {
                assert!(after.displays.contains(real), "the real displays must stay fixed");
            }
            origins.iter().find(|o| o.key == "extension").unwrap().origin
        })
    }

    #[test]
    fn the_display_stands_beside_the_screens_at_the_height_of_the_monitor_that_shows_it() {
        // Wherever the system put it at first.
        for at in [Point::new(1470., 0.), Point::new(0., 956.), Point::new(-2560., 0.)] {
            let desktop = native(&[
                ("main", MAIN),
                ("external", EXTERNAL),
                ("extension", Rect::new(at.x, at.y, 2560., 1440.)),
            ]);
            // The main monitor of the viewer counts until it reports another one.
            assert_eq!(
                placed(&desk(), MAC, &desktop, WIN),
                [
                    Point::new(1470., -274.),
                    Point::new(1470., -1296.),
                    Point::new(1470., -274.)
                ]
            );
        }
    }

    #[test]
    fn a_windows_source_counts_in_its_own_pixels() {
        let mut layout = Layout::auto(&[
            (WIN, vec![display("main", VIEWER)]),
            (MAC, vec![display("viewer", MAIN), display("upper", EXTERNAL)]),
        ]);
        layout.place_device(WIN, Point::default(), WIN_SCALE, true);
        // The Mac stands to the left, 100 pixels below the monitor's upper edge.
        layout.place_device(MAC, Point::new(-1470. * MAC_SCALE, 100. * WIN_SCALE), MAC_SCALE, true);
        let desktop = native(&[("main", VIEWER), ("extension", Rect::new(2560., 0., 2940., 1912.))]);
        // The upper monitor wants it higher, but half of the edge has to stay joined.
        assert_eq!(
            placed(&layout, WIN, &desktop, MAC),
            [
                Point::new(-2940., -182.),
                Point::new(-2940., -1192.),
                Point::new(-2940., -182.)
            ]
        );
    }

    #[test]
    fn missing_identity_primary_or_mirroring_never_authorize_an_automatic_move() {
        let layout = desk();
        let mut config = native(&[
            ("main", MAIN),
            ("external", EXTERNAL),
            ("extension", Rect::new(1470., 0., 1600., 900.)),
        ]);
        for key in ["absent", "main"] {
            assert!(plan(&layout, MAC, &config, key, WIN, None).is_none());
        }
        // Nor without a place for the viewer.
        assert!(plan(&layout, MAC, &config, "extension", DeviceId([3; 32]), None).is_none());
        config.displays[1].mirror_of = Some("main".into());
        assert!(plan(&layout, MAC, &config, "extension", WIN, None).is_none());
    }
}

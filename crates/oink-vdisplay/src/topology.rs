//! Protect the complete pre-session desktop. GDI's DISPLAYn is a reusable
//! alias and is never evidence that a target belongs to this session.
#[cfg(windows)]
mod native;
mod resize;
#[cfg(windows)]
pub(crate) use native::owns_adapter;
#[cfg(windows)]
pub use native::{Baseline, Target};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Endpoint {
    adapter: (i32, u32),
    id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    target: Endpoint,
    source: Endpoint,
    key: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    format: i32,
    rotation: i32,
    scaling: i32,
    refresh: (u32, u32),
}

impl Route {
    fn primary(&self) -> bool {
        self.x == 0 && self.y == 0
    }

    fn same_monitor(&self, other: &Self) -> bool {
        self.target == other.target && self.key.eq_ignore_ascii_case(&other.key)
    }

    fn overlaps(&self, other: &Self) -> bool {
        let intersects = |x: i32, width: u32, y: i32, length: u32| {
            i64::from(x) < i64::from(y) + i64::from(length) && i64::from(y) < i64::from(x) + i64::from(width)
        };
        intersects(self.x, self.width, other.x, other.width) && intersects(self.y, self.height, other.y, other.height)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Detached,
    Independent,
    Mirrored,
    OriginalChanged,
    Foreign,
}

/// Only the additional, PnP-verified target may move or change modes.
/// A newly plugged-in external monitor must never be removed by restoring
/// the previous path array. A clone can have a different CCD source ID.
fn assess(before: &[Route], active: &[Route], owned: Option<Endpoint>) -> State {
    let mut extra = None;
    for route in active {
        if before.iter().any(|original| original.same_monitor(route)) {
            continue;
        }
        if Some(route.target) != owned || extra.is_some() {
            return State::Foreign;
        }
        extra = Some(route);
    }
    if !before.iter().any(Route::primary) || !before.iter().all(|r| active.contains(r)) {
        return State::OriginalChanged;
    }
    let Some(extension) = extra else { return State::Detached };
    if extension.primary()
        || before
            .iter()
            .any(|r| r.source == extension.source || r.overlaps(extension))
    {
        return State::Mirrored;
    }
    State::Independent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(id: u32, x: i32) -> Route {
        let endpoint = Endpoint { adapter: (0, 1), id };
        Route {
            source: endpoint,
            target: endpoint,
            key: format!("monitor-{id}"),
            x,
            y: 0,
            width: 1920,
            height: 1080,
            format: 4,
            rotation: 1,
            scaling: 1,
            refresh: (60, 1),
        }
    }

    #[test]
    fn only_the_independent_extension_can_move_and_resize() {
        let before = [route(1, 0), route(2, -1920)];
        let mut screens = [route(2, -1920), route(1, 0), route(3, 1920)];
        let target = Some(screens[2].target);
        assert_eq!(assess(&before, &screens[..2], target), State::Detached);
        assert_eq!(assess(&before, &screens, target), State::Independent);
        screens[2].x = -1920;
        screens[2].y = -1600;
        screens[2].width = 2560;
        screens[2].height = 1600;
        assert_eq!(assess(&before, &screens, target), State::Independent);
        screens[2].y += 1;
        assert_eq!(assess(&before, &screens, target), State::Mirrored);
        screens[2] = route(3, 0);
        assert_eq!(assess(&before, &screens, target), State::Mirrored);
        screens[2] = route(3, 1920);
        screens[2].source = screens[1].source;
        assert_eq!(assess(&before, &screens, target), State::Mirrored);
    }

    #[test]
    fn a_missing_screen_or_a_change_to_the_original_mode_or_primary_is_unsafe() {
        let before = [route(1, 0), route(2, 1920)];
        let extra = route(3, -1920);
        let target = Some(extra.target);
        assert_eq!(
            assess(&before, std::slice::from_ref(&extra), target),
            State::OriginalChanged
        );
        assert_eq!(
            assess(&before, &[route(1, 0), extra.clone()], target),
            State::OriginalChanged
        );
        let mut active = [route(1, -1920), route(2, 0), route(3, 1920)];
        assert_eq!(assess(&before, &active, target), State::OriginalChanged);
        active = [route(1, 0), route(2, 1920), extra];
        active[0].refresh = (59_940, 1000);
        assert_eq!(assess(&before, &active, target), State::OriginalChanged);
        active[0] = route(1, 0);
        active[1].width = 1280;
        assert_eq!(assess(&before, &active, target), State::OriginalChanged);
        assert_eq!(assess(&[], &[], None), State::OriginalChanged);
    }

    #[test]
    fn unknown_hotplug_or_reused_target_id_does_not_authorize_a_topology_write() {
        let before = [route(1, 0)];
        let mut active = [route(1, 0), route(2, 1920), route(3, -1920)];
        let target = Some(active[1].target);
        assert_eq!(assess(&before, &active, target), State::Foreign);
        assert_eq!(assess(&before, &active[..2], None), State::Foreign);
        active[0].key = "new-panel".into();
        assert_eq!(assess(&before, &active[..2], target), State::Foreign);
    }
}

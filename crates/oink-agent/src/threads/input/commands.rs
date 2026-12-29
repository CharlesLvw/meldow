//! Bounded ordinary-thread admission. State updates share one reserved queue marker;
//! replacing a pending value never queues another marker. Only command consumption
//! resolves that marker: capture callbacks and stream reads do no extra work.
use super::{InputCommand, drag::Queued};
use arc_swap::ArcSwap;
use crossbeam_queue::ArrayQueue;
use oink_foundation::window_share::MAX_INDEPENDENT_WINDOWS;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

const ACTION_CAPACITY: usize = 1024;
const LOCAL_STATE_CAPACITY: usize = 28 + MAX_INDEPENDENT_WINDOWS;
const STATE_CAPACITY: usize = LOCAL_STATE_CAPACITY + 2 * oink_protocol::v1::limits::MEMBERS;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StateKey<'a> {
    Local(u8),
    Peer(u8, oink_foundation::DeviceId),
    Release(&'a str),
}

fn state_key(command: &InputCommand) -> Option<StateKey<'_>> {
    use InputCommand::*;
    let kind = match command {
        // Track numbers repeat across connections and successive occupants.
        WindowShareRelease { session_id } => return Some(StateKey::Release(session_id)),
        WindowShareSource { .. } => 25,
        WindowShareSurface { .. } => 26,
        WindowShareOutput(_) => 27,
        WindowShareInput(_) => return None,
        DndPrepared(_) => return None,
        #[cfg(debug_assertions)]
        DndWatchdogSnapshotForTest(_) => return None,
        Paused(_) => 0,
        Controllable(_) => 2,
        InjectionAvailable(_) => 23,
        FocusLock(_) => 3,
        GameMode(_) => 4,
        KeyboardDisabled(_) => 18,
        PeerAdmission(admission) => return Some(StateKey::Peer(17, admission.boot.device_id)),
        RetirePeer(boot) => return Some(StateKey::Peer(17, boot.device_id)),
        SessionLocked(_) => 19,
        LocalFeel(_) => 6,
        LocalDisplays(_) | LocalDisplayFailure => 7,
        EdgeResistance(_) => 9,
        PointerSample { .. } => 10,
        VolumeExit(..) => 11,
        Hotkeys(_) => 12,
        EventFrequency(_) => 13,
        DndAvailable(_) => 14,
        // Shutdown must remain deliverable even when action admission is exhausted.
        Stop => 15,
        PeerFacts { boot, .. } => return Some(StateKey::Peer(16, boot.device_id)),
        ReceiveEmergency { .. }
        | TriggerEmergency { .. }
        | ApplyOwnerPreferences { .. }
        | ApplyOwnerPause { .. }
        | ReleaseOwnedFocusLock { .. }
        | PrepareUpdate { .. }
        | CommitUpdate { .. }
        | AbortUpdate { .. }
        | LockFocusTo { .. }
        | MovePointerTo(_)
        | ReturnPointerHome
        | DiagnosticsSnapshot
        | Outbound { .. }
        | OutboundGone { .. }
        | Inbound { .. }
        | InboundGone { .. }
        | DndEvent(_)
        | CarryWindow { .. }
        | KeepWindow
        | DndItems { .. }
        | DndRefused { .. }
        | PeerMessage { .. }
        | DndDeliveryReceipt { .. }
        | DndContentDemand { .. }
        | SendMessage { .. } => return None,
    };
    Some(StateKey::Local(kind))
}

pub(super) struct StateCommand(InputCommand);
impl Clone for StateCommand {
    fn clone(&self) -> Self {
        use InputCommand::*;
        // Stream handles and drag actions are never put in the replacement batch.
        let command = match &self.0 {
            WindowShareRelease { session_id } => WindowShareRelease {
                session_id: session_id.clone(),
            },
            WindowShareSource {
                session_id,
                peer,
                geometry,
            } => WindowShareSource {
                session_id: session_id.clone(),
                peer: *peer,
                geometry: *geometry,
            },
            WindowShareSurface { peer, surface } => WindowShareSurface {
                peer: *peer,
                surface: surface.clone(),
            },
            WindowShareOutput(sender) => WindowShareOutput(sender.clone()),
            Paused(v) => Paused(*v),
            Controllable(v) => Controllable(*v),
            InjectionAvailable(v) => InjectionAvailable(*v),
            FocusLock(v) => FocusLock(*v),
            GameMode(v) => GameMode(*v),
            KeyboardDisabled(v) => KeyboardDisabled(*v),
            PeerAdmission(v) => PeerAdmission(v.clone()),
            RetirePeer(v) => RetirePeer(*v),
            SessionLocked(v) => SessionLocked(*v),
            LocalFeel(v) => LocalFeel(v.clone()),
            LocalDisplays(v) => LocalDisplays(v.clone()),
            LocalDisplayFailure => LocalDisplayFailure,
            EdgeResistance(v) => EdgeResistance(v.clone()),
            PointerSample {
                scope,
                application,
                sample,
                hidden,
            } => PointerSample {
                scope: *scope,
                application: *application,
                sample: *sample,
                hidden: *hidden,
            },
            VolumeExit(v, keep) => VolumeExit(v.clone(), keep.clone()),
            Hotkeys(v) => Hotkeys(v.clone()),
            EventFrequency(v) => EventFrequency(*v),
            DndAvailable(v) => DndAvailable(*v),
            Stop => Stop,
            PeerFacts {
                boot,
                os,
                displays,
                transform,
            } => PeerFacts {
                boot: *boot,
                os: *os,
                displays: displays.clone(),
                transform: transform.clone(),
            },
            _ => unreachable!("only state commands enter the replacement batch"),
        };
        Self(command)
    }
}
impl StateCommand {
    pub(super) fn queued(self) -> Queued {
        Queued {
            command: self.0,
            declaration: Ok(None),
        }
    }
}

#[allow(clippy::large_enum_variant)] // Keep existing action payloads inline in the fixed-capacity queue.
pub(super) enum Batch {
    Action(Queued),
    State,
}

#[derive(Clone, Default)]
struct Pending {
    commands: Vec<StateCommand>,
    // Last source and viewer delivered to the router. Publish them atomically
    // with the drain so a racing release cannot miss a change of ownership.
    selected: [Option<Arc<str>>; 2],
}

impl Pending {
    fn selections(&self) -> [Option<Arc<str>>; 2] {
        let mut selected = self.selected.clone();
        for cmd in &self.commands {
            match &cmd.0 {
                InputCommand::WindowShareSource { session_id, .. } => selected[0] = Some(session_id.as_str().into()),
                InputCommand::WindowShareSurface { surface, .. } => {
                    selected[1] = Some(surface.session_id.as_str().into())
                }
                _ => {}
            }
        }
        selected
    }

    // Rapid close/reopen cycles can outnumber the live windows in one batch.
    // Only previously or newly selected sessions can own held keys.
    fn reserve_release(&mut self) {
        if self
            .commands
            .iter()
            .filter(|c| matches!(c.0, InputCommand::WindowShareRelease { .. }))
            .count()
            < MAX_INDEPENDENT_WINDOWS
        {
            return;
        }
        let selected = self.selections();
        self.commands.retain(|cmd| match &cmd.0 {
            InputCommand::WindowShareRelease { session_id } => self
                .selected
                .iter()
                .chain(&selected)
                .any(|id| id.as_deref() == Some(session_id)),
            _ => true,
        });
    }

    fn drained(&self) -> Self {
        Self {
            commands: vec![],
            selected: self.selections(),
        }
    }
}

pub(super) struct Commands {
    queue: ArrayQueue<Batch>,
    actions: AtomicUsize,
    state: ArcSwap<Pending>,
    rejected: AtomicU64,
}
impl Commands {
    pub(super) fn new() -> Self {
        Self {
            queue: ArrayQueue::new(ACTION_CAPACITY + 1),
            actions: AtomicUsize::new(0),
            state: ArcSwap::default(),
            rejected: AtomicU64::new(0),
        }
    }

    pub(super) fn push(&self, command: InputCommand) -> bool {
        let command = StateCommand(command);
        if let Some(key) = state_key(&command.0) {
            let mut old = self.state.load_full();
            loop {
                let mut next = (*old).clone();
                next.commands.retain(|c| state_key(&c.0) != Some(key));
                // Bound distinct pending peer keys too, including during member churn.
                // Local settings and shutdown retain their reserved space.
                if matches!(key, StateKey::Peer(..))
                    && next
                        .commands
                        .iter()
                        .filter(|c| matches!(state_key(&c.0), Some(StateKey::Peer(..))))
                        .count()
                        >= STATE_CAPACITY - LOCAL_STATE_CAPACITY
                {
                    self.rejected.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                if matches!(key, StateKey::Release(_)) {
                    next.reserve_release();
                }
                next.commands.push(command.clone());
                let previous = self.state.compare_and_swap(&old, Arc::new(next));
                if Arc::ptr_eq(&old, &previous) {
                    if old.commands.is_empty() {
                        // Action admission cannot consume this reserved position.
                        assert!(self.queue.push(Batch::State).is_ok());
                    }
                    return true;
                }
                old = arc_swap::Guard::into_inner(previous);
            }
        }
        if self
            .actions
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < ACTION_CAPACITY).then_some(n + 1)
            })
            .is_err()
        {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        assert!(self.queue.push(Batch::Action(Queued::prepare(command.0))).is_ok());
        true
    }
    pub(super) fn pop(&self) -> Option<Batch> {
        let batch = self.queue.pop()?;
        if matches!(batch, Batch::Action(_)) {
            self.actions.fetch_sub(1, Ordering::Relaxed);
        }
        Some(batch)
    }
    pub(super) fn take_state(&self) -> Vec<StateCommand> {
        Arc::unwrap_or_clone(self.state.rcu(|pending| pending.drained())).commands
    }
    #[cfg(all(test, debug_assertions))]
    pub(super) fn queue_len(&self) -> usize {
        self.queue.len()
    }
    pub(super) fn take_rejected(&self) -> u64 {
        self.rejected.swap(0, Ordering::Relaxed)
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    fn boot(device_id: oink_foundation::DeviceId) -> oink_foundation::session::Boot {
        oink_foundation::session::Boot {
            device_id,
            nonce: [1; 16],
        }
    }

    fn id(group: usize, serial: usize, slot: usize) -> String {
        format!("af{group:022x}{serial:06x}a{slot}")
    }

    #[test]
    fn independent_releases_for_all_tracks_survive_a_shared_queue_marker() {
        use oink_foundation::window_share::WINDOW_SLOTS;
        let commands = Commands::new();
        let windows = (0..MAX_INDEPENDENT_WINDOWS)
            .map(|index| id(index / WINDOW_SLOTS, 1, index % WINDOW_SLOTS))
            .collect::<Vec<_>>();
        for session_id in windows.iter().chain(&windows) {
            assert!(commands.push(InputCommand::WindowShareRelease {
                session_id: session_id.clone()
            }));
        }
        assert_eq!(commands.queue_len(), 1);
        assert!(matches!(commands.pop(), Some(Batch::State)));
        let released = commands
            .take_state()
            .into_iter()
            .map(|cmd| match cmd.0 {
                InputCommand::WindowShareRelease { session_id } => session_id,
                _ => panic!("expected a release"),
            })
            .collect::<Vec<_>>();
        assert_eq!(released, windows);
    }

    #[test]
    fn independent_release_churn_preserves_old_and_new_focus_even_when_actions_are_full() {
        use oink_foundation::window_share::{WindowGeometry, WindowRect, WindowSurface};
        let commands = Commands::new();
        let peer = oink_foundation::DeviceId([3; 32]);
        let rect = WindowRect {
            x: 0.,
            y: 0.,
            width: 640.,
            height: 480.,
        };
        let source = id(1, 1, 0);
        let viewer = id(2, 1, 0);
        let next = id(2, 2, 0);
        let select = |session_id: &str| InputCommand::WindowShareSurface {
            peer,
            surface: WindowSurface {
                session_id: session_id.into(),
                content_rect: rect,
                geometry_revision: 1,
                focused: true,
                visible: true,
                media_ready: true,
                covered: false,
            },
        };
        let release = |session_id: &str| InputCommand::WindowShareRelease {
            session_id: session_id.into(),
        };
        assert!(commands.push(InputCommand::WindowShareSource {
            session_id: source.clone(),
            peer,
            geometry: WindowGeometry {
                rect,
                width: 640,
                height: 480,
                revision: 1,
                rtp_timestamp: Some(1)
            },
        }));
        assert!(commands.push(select(&viewer)));
        assert!(matches!(commands.pop(), Some(Batch::State)));
        assert_eq!(commands.take_state().len(), 2);
        for _ in 0..ACTION_CAPACITY {
            assert!(commands.push(InputCommand::ReturnPointerHome));
        }
        assert!(commands.push(release(&source)));
        assert!(commands.push(release(&viewer)));
        assert!(commands.push(select(&next)));
        assert!(commands.push(release(&next)));
        for serial in 1..=3 * MAX_INDEPENDENT_WINDOWS {
            assert!(commands.push(release(&id(3, serial, 0))));
        }
        assert!(commands.push(InputCommand::Stop));
        assert_eq!(commands.queue_len(), ACTION_CAPACITY + 1);
        for _ in 0..ACTION_CAPACITY {
            assert!(matches!(commands.pop(), Some(Batch::Action(_))));
        }
        assert!(matches!(commands.pop(), Some(Batch::State)));
        let state = commands.take_state();
        assert!(commands.pop().is_none());
        assert!(state.len() <= MAX_INDEPENDENT_WINDOWS + 2);
        assert!(matches!(state.last().unwrap().0, InputCommand::Stop));
        for id in [&source, &viewer, &next] {
            assert!(
                state
                    .iter()
                    .any(|cmd| matches!(&cmd.0, InputCommand::WindowShareRelease { session_id } if session_id == id))
            );
        }
        assert_eq!(commands.take_rejected(), 0);
    }

    #[test]
    fn concurrent_senders_share_bounded_action_admission_and_one_state_marker() {
        let commands = Arc::new(Commands::new());
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let commands = commands.clone();
                scope.spawn(move || {
                    for _ in 0..2000 {
                        commands.push(InputCommand::ReturnPointerHome);
                        commands.push(InputCommand::FocusLock(true));
                    }
                });
            }
        });
        commands.push(InputCommand::FocusLock(false));
        assert_eq!(commands.queue_len(), ACTION_CAPACITY + 1);
        assert_eq!(commands.take_rejected(), 16_000 - ACTION_CAPACITY as u64);
        let mut actions = 0;
        let mut states = 0;
        while let Some(batch) = commands.pop() {
            match batch {
                Batch::Action(_) => actions += 1,
                Batch::State => {
                    let latest = commands.take_state();
                    assert_eq!(latest.len(), 1);
                    assert!(matches!(latest[0].0, InputCommand::FocusLock(false)));
                    states += 1;
                }
            }
        }
        assert_eq!(actions, ACTION_CAPACITY);
        assert_eq!(states, 1);
    }

    #[test]
    fn peer_churn_is_bounded_without_using_local_state_or_shutdown_slots() {
        let commands = Commands::new();
        for id in 0..oink_protocol::v1::limits::MEMBERS as u8 {
            let peer = oink_foundation::DeviceId([id; 32]);
            commands.push(InputCommand::PeerFacts {
                boot: boot(peer),
                displays: vec![],
                transform: None,
                os: oink_routing::Os::Windows,
            });
            commands.push(InputCommand::RetirePeer(boot(peer)));
        }
        commands.push(InputCommand::PeerFacts {
            boot: boot(oink_foundation::DeviceId([200; 32])),
            displays: vec![],
            transform: None,
            os: oink_routing::Os::Windows,
        });
        commands.push(InputCommand::PeerFacts {
            boot: boot(oink_foundation::DeviceId([0; 32])),
            displays: vec![],
            transform: None,
            os: oink_routing::Os::MacOS,
        });
        commands.push(InputCommand::Paused(true));
        commands.push(InputCommand::Stop);
        assert_eq!(commands.take_rejected(), 1);
        assert_eq!(commands.queue_len(), 1);
        assert!(matches!(commands.pop(), Some(Batch::State)));
        let states = commands.take_state();
        assert_eq!(states.len(), STATE_CAPACITY - LOCAL_STATE_CAPACITY + 2);
        assert!(matches!(states.last().unwrap().0, InputCommand::Stop));
        assert!(states.iter().any(|c| matches!(
            c.0,
            InputCommand::PeerFacts {
                os: oink_routing::Os::MacOS,
                ..
            }
        )));
        assert!(commands.pop().is_none());
    }
}

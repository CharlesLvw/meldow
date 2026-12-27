//! The system task owns the device handle. A separate worker maintains its
//! heartbeat so a slow display API cannot hold the user's desktop hostage.
use std::time::{Duration, Instant};

const REUSE: Duration = Duration::from_secs(10);
const CONFIRM: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Opening(Instant),
    Checking(Instant),
    InUse,
    Detaching(Instant),
    Idle(Instant),
    Stopping,
    Stopped,
}

impl Phase {
    fn expired(self, now: Instant) -> bool {
        match self {
            Self::Opening(end) | Self::Checking(end) | Self::Idle(end) | Self::Detaching(end) => now >= end,
            Self::InUse => false,
            Self::Stopping | Self::Stopped => true,
        }
    }

    fn attached(now: Instant, first_use: bool) -> Self {
        if first_use {
            Self::Checking(now + CONFIRM)
        } else {
            Self::InUse
        }
    }

    fn released(now: Instant, reusable: bool) -> Self {
        if reusable {
            Self::Idle(now + REUSE)
        } else {
            Self::Stopping
        }
    }
}

#[cfg(windows)]
pub use native::{Lease, check_display, shutdown};
#[cfg(windows)]
mod native {
    use super::*;
    use crate::{
        confirm, task,
        topology::{Baseline, Target},
    };
    use anyhow::{Context, Result, anyhow, bail, ensure};
    use std::sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    const START: Duration = Duration::from_secs(8);
    const ATTACH: Duration = Duration::from_secs(7);
    const DETACH: Duration = Duration::from_secs(3);
    const HEARTBEAT: Duration = Duration::from_millis(600);

    /// Only opening and closing a display take this gate. The watchdog, UI
    /// and capture thread never wait for display configuration to finish.
    static GATE: Mutex<()> = Mutex::new(());
    static CURRENT: Mutex<Option<Arc<Monitor>>> = Mutex::new(None);

    fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
        value.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn bounded<T: Send + 'static>(timeout: Duration, work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("display-operation".into())
            .spawn(move || {
                let _ = send.send(work());
            })?;
        receive.recv_timeout(timeout).context("display operation timed out")?
    }

    struct Signal {
        phase: Mutex<Phase>,
        changed: Condvar,
        cancelled: Arc<AtomicBool>,
    }

    impl Signal {
        fn transition(&self, phase: Phase) -> Result<()> {
            let mut current = lock(&self.phase);
            ensure!(!current.expired(Instant::now()), "the virtual display lease expired");
            *current = phase;
            self.changed.notify_one();
            Ok(())
        }

        fn stop(&self) {
            self.cancelled.store(true, Ordering::Release);
            let mut phase = lock(&self.phase);
            if *phase != Phase::Stopped {
                *phase = Phase::Stopping;
                self.changed.notify_all();
            }
        }

        fn serve(&self, watch: &task::Watch) -> Result<()> {
            loop {
                let phase = lock(&self.phase);
                let now = Instant::now();
                if phase.expired(now) {
                    return Ok(());
                }
                let wait = match *phase {
                    Phase::Opening(end) | Phase::Checking(end) | Phase::Detaching(end) | Phase::Idle(end) => {
                        HEARTBEAT.min(end.saturating_duration_since(now))
                    }
                    _ => HEARTBEAT,
                };
                let (phase, _) = self
                    .changed
                    .wait_timeout(phase, wait)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if phase.expired(Instant::now()) {
                    return Ok(());
                }
                drop(phase);
                watch.heartbeat()?;
            }
        }

        fn wait_stopped(&self) {
            let _ = self
                .changed
                .wait_timeout_while(lock(&self.phase), DETACH, |p| *p != Phase::Stopped);
        }
    }

    struct Monitor {
        baseline: Baseline,
        instance: String,
        signal: Arc<Signal>,
    }

    impl Monitor {
        fn open() -> Result<Arc<Self>> {
            let baseline = bounded(DETACH, Baseline::capture)?;
            let signal = Arc::new(Signal {
                phase: Mutex::new(Phase::Opening(Instant::now() + START + ATTACH)),
                changed: Condvar::new(),
                cancelled: Arc::new(AtomicBool::new(false)),
            });
            let (send, receive) = mpsc::sync_channel(1);
            let worker = signal.clone();
            std::thread::Builder::new()
                .name("display-watch".into())
                .spawn(move || {
                    match task::start() {
                        Ok(watch) => {
                            if send.send(Ok(watch.instance().to_owned())).is_ok()
                                && let Err(error) = worker.serve(&watch)
                            {
                                tracing::warn!(%error, "virtual display watchdog lost contact");
                            }
                            drop(watch);
                        }
                        Err(error) => {
                            let _ = send.send(Err(error));
                        }
                    }
                    worker.cancelled.store(true, Ordering::Release);
                    *lock(&worker.phase) = Phase::Stopped;
                    worker.changed.notify_all();
                })?;
            let instance = receive.recv_timeout(START).map_err(|_| {
                signal.stop();
                anyhow!("the display task did not start in time")
            })??;
            Ok(Arc::new(Self {
                baseline,
                signal,
                instance,
            }))
        }

        fn restored(self: &Arc<Self>) -> bool {
            let monitor = Arc::clone(self);
            bounded(DETACH, move || {
                let end = Instant::now() + Duration::from_secs(2);
                loop {
                    if monitor.baseline.restored() {
                        return Ok(true);
                    }
                    if Instant::now() >= end {
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_millis(80));
                }
            })
            .unwrap_or(false)
        }

        fn stop(&self) {
            self.signal.stop();
            self.signal.wait_stopped();
        }

        fn release(self: &Arc<Self>, keep: bool) -> bool {
            let _gate = lock(&GATE);
            let starting = self
                .signal
                .transition(Phase::Detaching(Instant::now() + DETACH))
                .is_ok();
            let monitor = Arc::clone(self);
            let detached = starting
                && bounded(DETACH, move || {
                    monitor.baseline.detach(&monitor.instance)?;
                    ensure!(monitor.baseline.restored(), "display layout not restored");
                    Ok(())
                })
                .is_ok();
            if keep && detached && self.signal.transition(Phase::released(Instant::now(), true)).is_ok() {
                tracing::info!("extended display detached, keeping its device briefly for reuse");
                return true;
            }
            self.stop();
            let restored = self.restored();
            tracing::info!(restored, "temporary display released");
            restored
        }
    }

    type Operation = Box<dyn FnOnce(&Baseline, &str) + Send>;

    pub struct Lease {
        monitor: Option<Arc<Monitor>>,
        commands: mpsc::SyncSender<Operation>,
    }

    impl std::fmt::Debug for Lease {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Lease").finish_non_exhaustive()
        }
    }

    impl Lease {
        /// Only called by an already authorized display session.
        pub fn acquire() -> Result<Self> {
            Self::start(false)
        }

        fn start(first_use: bool) -> Result<Self> {
            let _gate = GATE.try_lock().map_err(|_| anyhow!("display operation in progress"))?;
            let previous = lock(&CURRENT).clone();
            let reusable = if let Some(previous) = previous {
                let phase = *lock(&previous.signal.phase);
                match phase {
                    Phase::Idle(_) if !phase.expired(Instant::now()) && previous.restored() => previous
                        .signal
                        .transition(Phase::Opening(Instant::now() + ATTACH))
                        .ok()
                        .map(|_| previous),
                    Phase::Idle(_) | Phase::Stopped | Phase::Stopping => {
                        previous.stop();
                        None
                    }
                    _ => bail!("a display is already active"),
                }
            } else {
                None
            };
            let monitor = match reusable {
                Some(monitor) => monitor,
                None => Monitor::open()?,
            };
            *lock(&CURRENT) = Some(Arc::clone(&monitor));
            // The device is already eligible to appear. Time spent waiting for
            // Windows to finish attaching it counts against the safety timer.
            let connected = Instant::now();
            let active = monitor.clone();
            let opened = bounded(ATTACH, move || {
                let target = active.baseline.attach(&active.instance)?;
                tracing::info!(
                    width = target.width,
                    height = target.height,
                    refresh_hz = target.hz,
                    "verified independent extended display"
                );
                Ok(())
            })
            .and_then(|()| monitor.signal.transition(Phase::attached(connected, first_use)));
            if let Err(error) = opened {
                monitor.stop();
                tracing::warn!(%error, restored = monitor.restored(), "display activation failed");
                return Err(error);
            }
            // Serialize native operations off the caller. The independent
            // watchdog drops the device if a driver blocks this worker.
            let (commands, work) = mpsc::sync_channel::<Operation>(4);
            let active = monitor.clone();
            let started = std::thread::Builder::new().name("display-paths".into()).spawn(move || {
                while let Ok(action) = work.recv() {
                    if active.signal.cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    action(&active.baseline, &active.instance);
                }
            });
            if let Err(error) = started {
                monitor.stop();
                return Err(error.into());
            }
            Ok(Self {
                monitor: Some(monitor),
                commands,
            })
        }

        fn active(&self) -> &Arc<Monitor> {
            self.monitor.as_ref().expect("live display lease")
        }

        pub fn instance(&self) -> &str {
            &self.active().instance
        }

        pub(crate) fn operate<T: Send + 'static>(
            &self,
            action: impl FnOnce(&Baseline, &str) -> Result<T> + Send + 'static,
        ) -> Result<T> {
            let monitor = self.active();
            ensure!(
                !monitor.signal.cancelled.load(Ordering::Acquire),
                "display disconnected"
            );
            let (send, receive) = mpsc::sync_channel(1);
            self.commands
                .try_send(Box::new(move |baseline, instance| {
                    let _ = send.send(action(baseline, instance));
                }))
                .map_err(|_| anyhow!("display path worker unavailable"))?;
            receive.recv_timeout(DETACH).map_err(|_| {
                monitor.signal.stop();
                anyhow!("display path worker timed out")
            })?
        }

        pub fn target(&self) -> Result<Target> {
            self.operate(Baseline::check)
        }

        pub fn set_mode(&self, mode: crate::settings::Mode) -> Result<Target> {
            self.operate(move |baseline, instance| baseline.set_mode(instance, mode))
        }

        pub fn return_windows(&self) -> Result<(u32, u32)> {
            self.operate(crate::return_windows::return_windows)
        }

        pub fn cancelled(&self) -> Arc<AtomicBool> {
            self.active().signal.cancelled.clone()
        }
    }

    impl Drop for Lease {
        fn drop(&mut self) {
            if let Some(monitor) = self.monitor.take() {
                monitor.release(true);
            }
        }
    }

    /// This path has no network session and never captures the desktop.
    /// The watchdog independently enforces the deadline even if the dialog hangs.
    pub fn check_display(chinese: bool) -> Result<bool> {
        let mut lease = Lease::start(true)?;
        let monitor = lease.monitor.take().expect("new lease");
        let deadline = match *lock(&monitor.signal.phase) {
            Phase::Checking(end) => end,
            _ => bail!("display disconnected before confirmation"),
        };
        let cancelled = monitor.signal.cancelled.clone();
        let prompt = monitor.clone();
        let answer = bounded(CONFIRM + Duration::from_millis(300), move || {
            let (send, result) = mpsc::sync_channel(1);
            std::thread::Builder::new()
                .name("display-confirm".into())
                .spawn(move || {
                    let _ = send.send(confirm::confirm(chinese, deadline, cancelled));
                })?;
            loop {
                match result.recv_timeout(Duration::from_millis(300)) {
                    Ok(value) => return value,
                    Err(mpsc::RecvTimeoutError::Disconnected) => bail!("confirmation window closed"),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                if Instant::now() >= deadline || prompt.signal.cancelled.load(Ordering::Acquire) {
                    return Ok(false);
                }
                prompt.baseline.check(&prompt.instance)?;
            }
        });
        let accepted = matches!(answer, Ok(true))
            && Instant::now() < deadline
            && !monitor.signal.cancelled.load(Ordering::Acquire);
        let checked = if accepted {
            let current = monitor.clone();
            bounded(DETACH, move || current.baseline.check(&current.instance).map(|_| ()))
        } else {
            Ok(())
        };
        let restored = monitor.release(accepted && checked.is_ok());
        ensure!(restored, "the original display layout could not be verified");
        checked?;
        Ok(answer? && accepted)
    }

    /// End idle retention immediately when the application exits or the
    /// installer needs exclusive ownership of the driver.
    pub fn shutdown() {
        let monitor = lock(&CURRENT).take();
        if let Some(monitor) = monitor {
            monitor.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_ends_ten_seconds_after_detach_and_never_extends_confirmation() {
        let now = Instant::now();
        let pending = Phase::attached(now, true);
        let idle = Phase::released(now, true);
        assert!(!pending.expired(now + Duration::from_secs(14)));
        assert!(pending.expired(now + Duration::from_secs(15)));
        assert!(!idle.expired(now + Duration::from_millis(9999)));
        assert!(idle.expired(now + Duration::from_secs(10)));
        assert!(!Phase::attached(now, false).expired(now + Duration::from_secs(600)));
        assert!(Phase::released(now, false).expired(now));
        assert!(Phase::Stopped.expired(now));
        assert!(Phase::Opening(now).expired(now));
        assert!(Phase::Detaching(now).expired(now));
    }
}

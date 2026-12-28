//! A waiting thread on Windows wakes on the system timer, which ticks every
//! 15.6 ms unless the process asks for a shorter period. At that tick the
//! wait for the next 60 fps picture ends up to a whole picture late, the
//! sender's pacer releases a large picture over two ticks and the pointer
//! is sampled at 64 Hz. Capture holds a 1 ms period while it runs.
use windows::Win32::{
    Media::{TIMERR_NOERROR, timeBeginPeriod, timeEndPeriod},
    System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    },
};

const PERIOD_MS: u32 = 1;

/// The 1 ms timer period of this process, held until dropped.
pub(super) struct TimerPeriod(());

impl TimerPeriod {
    /// Without it capture still works, at the cadence of the default tick.
    pub(super) fn request() -> Option<Self> {
        honor_requests();
        // SAFETY: a request for the whole process, balanced in Drop.
        let result = unsafe { timeBeginPeriod(PERIOD_MS) };
        if result != TIMERR_NOERROR {
            tracing::warn!(result, "the extended display keeps the default Windows timer period");
            return None;
        }
        Some(Self(()))
    }
}

impl Drop for TimerPeriod {
    fn drop(&mut self) {
        // SAFETY: balances the successful request with the same period.
        unsafe { timeEndPeriod(PERIOD_MS) };
    }
}

/// Windows 11 may ignore the request of a process whose windows are all
/// hidden or covered, which is how the backend runs. Tell it to honor the
/// request. A system without this control rejects the call and honors every
/// request anyway. The setting has no effect while no period is held.
fn honor_requests() {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    // SAFETY: the pseudo handle of this process needs no closing. The
    // initialized structure outlives the call, which receives its size.
    let result = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            std::ptr::from_ref(&state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if let Err(error) = result {
        tracing::debug!(%error, "this Windows version has no timer throttling control");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};

    fn median(mut waits: Vec<Duration>) -> Duration {
        waits.sort_unstable();
        waits[waits.len() / 2]
    }

    /// The capture worker waits on a condition variable for its next picture,
    /// and the pacer and the pointer poll wait on runtime timers. On the
    /// default tick the median of these 3 ms waits is about 15 ms.
    #[test]
    fn short_waits_end_within_a_few_milliseconds_while_the_period_is_held() {
        let _period = TimerPeriod::request().expect("the 1 ms timer period");
        let limit = Duration::from_millis(8);
        let (mutex, wake) = (Mutex::new(()), Condvar::new());
        let blocked = (0..40)
            .map(|_| {
                let started = Instant::now();
                let _ = wake
                    .wait_timeout(mutex.lock().unwrap(), Duration::from_millis(3))
                    .unwrap();
                started.elapsed()
            })
            .collect();
        let blocked = median(blocked);
        assert!(blocked < limit, "condition variable: {blocked:?}");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let timed = runtime.block_on(async {
            let mut waits = Vec::new();
            for _ in 0..40 {
                let started = Instant::now();
                tokio::time::sleep(Duration::from_millis(3)).await;
                waits.push(started.elapsed());
            }
            waits
        });
        let timed = median(timed);
        assert!(timed < limit, "runtime timer: {timed:?}");
    }
}

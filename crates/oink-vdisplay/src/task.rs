//! A scheduled SYSTEM task owns exactly one temporary software device.
//! Its only client is the installed interactive backend. A dropped client
//! handle, a missing heartbeat or the fixed off task ends the lease.
//! No driver-supplied pipe or caller-provided task argument is involved.
mod lease;
mod receipt;
mod software;

use crate::device;
use anyhow::{Result, bail, ensure};
use std::{
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_TIMEOUT},
        System::Threading::{CREATE_NO_WINDOW, CreateEventW, SetEvent, WaitForSingleObject},
    },
    core::{PCWSTR, w},
};

const POLL: Duration = Duration::from_millis(80);
const START_TIMEOUT: Duration = Duration::from_secs(7);
const HEARTBEAT_LIMIT: Duration = Duration::from_secs(5);
const STOP_EVENT: PCWSTR = w!("Global\\MeldowTest.DisplayDriver.Stop");

struct Handle(OwnedHandle);

impl Handle {
    /// The caller transfers ownership of a newly returned kernel handle.
    unsafe fn take(raw: HANDLE) -> Self {
        // SAFETY: the caller owns this live kernel handle and does not use it again.
        Self(unsafe { OwnedHandle::from_raw_handle(raw.0) })
    }

    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn pending(&self) -> bool {
        // SAFETY: both event and process handles remain valid while borrowed.
        unsafe { WaitForSingleObject(self.raw(), 0) == WAIT_TIMEOUT }
    }
}

/// Only an instance actually announced by the SYSTEM task can be used for
/// screen binding. A missing key is normal before the first installation.
pub fn active_instance() -> Result<Option<String>> {
    receipt::active_instance()
}

/// The interactive backend owns the client end. Drop closes the non-inheritable
/// handle immediately, including during cancellation of a pending activation.
pub struct Watch {
    pipe: Handle,
    instance: String,
}

impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch").finish_non_exhaustive()
    }
}

impl Watch {
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// Call from the interactive owner well inside the five-second lease.
    pub fn heartbeat(&self) -> Result<()> {
        lease::pulse(&self.pipe)
    }
}

fn trigger(on: bool, deadline: Instant) -> Result<()> {
    let task = if on {
        r"\Meldow Test\DisplayDriverOn"
    } else {
        r"\Meldow Test\DisplayDriverOff"
    };
    let system = device::system_directory()?;
    let mut process = Command::new(system.join("schtasks.exe"))
        .current_dir(system)
        .args(["/run", "/tn", task])
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    loop {
        if let Some(status) = process.try_wait()? {
            ensure!(status.success(), "display task could not be started");
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = process.kill();
            let _ = process.wait();
            bail!("display task trigger timed out");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// A task already winding down can absorb a new Start request. Retry the
/// trigger once, and only before we have connected to a task.
pub fn start() -> Result<Watch> {
    let now = Instant::now();
    let deadline = now + START_TIMEOUT;
    trigger(true, deadline)?;
    let mut retry = true;
    while Instant::now() < deadline {
        if let Some(pipe) = lease::connect()? {
            let instance = lease::wait_ready(&pipe, deadline)?;
            return Ok(Watch { pipe, instance });
        }
        if retry && now.elapsed() >= Duration::from_secs(2) {
            retry = false;
            trigger(true, deadline)?;
        }
        thread::sleep(POLL);
    }
    bail!("the installed display task did not answer")
}

/// On a normal shutdown the lease closes its own pipe. This also handles
/// stale state after a crash without starting a task on an idle machine.
pub fn stop() -> Result<()> {
    if active_instance()?.is_some() {
        trigger(false, Instant::now() + Duration::from_secs(3))?;
    }
    Ok(())
}

/// Called only by the hidden installed CLI before user preferences, logging
/// or networking start. Returning from this entry point ends the task process.
pub fn run(on: bool) -> Result<()> {
    device::check_installed_cli()?;
    lease::require_system()?;
    // SAFETY: the default descriptor comes from the SYSTEM token. We never
    // accept an existing object as our own activation gate.
    let (stop, exists) = unsafe {
        let event = CreateEventW(None, true, false, STOP_EVENT)?;
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        (Handle::take(event), exists)
    };
    if !on {
        if exists {
            // SAFETY: our handle to the live event grants modify access.
            unsafe { SetEvent(stop.raw())? };
        } else if active_instance()?.is_some() {
            // Keeping the event alive excludes a concurrent on task until
            // the previous boot's stale marker has been cleared.
            receipt::clear()?;
        }
        return Ok(());
    }
    ensure!(!exists, "display task already running");
    // A blocked device call must not keep a phantom monitor alive. The
    // fixed-mode CLI exits on timeout, so Windows also releases an in-flight
    // handle if its driver is hung. Only this process owns the device.
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().name("display-owner".into()).spawn(move || {
        let result = serve(stop, &tx);
        let _ = tx.send(Some(result));
    })?;
    loop {
        match rx.recv_timeout(START_TIMEOUT) {
            Ok(None) => {}
            Ok(Some(result)) => return result,
            Err(_) => bail!("display task stopped responding"),
        }
    }
}

fn serve(stop: Handle, progress: &mpsc::Sender<Option<Result<()>>>) -> Result<()> {
    let (pipe, backend) = lease::accept(&stop)?;
    let _configuration = receipt::validate()?;
    // Installation checks may be slow. Recheck the lease immediately before
    // asking PnP to enumerate anything.
    ensure!(
        stop.pending() && backend.pending() && lease::received(&pipe)?,
        "display request withdrawn"
    );
    let monitor = software::Monitor::create()?;
    receipt::publish(monitor.instance())?;
    let result = supervise(&stop, &pipe, &backend, &monitor, progress);
    drop(monitor);
    receipt::clear()?;
    result
}

fn supervise(
    stop: &Handle,
    pipe: &Handle,
    backend: &Handle,
    monitor: &software::Monitor,
    progress: &mpsc::Sender<Option<Result<()>>>,
) -> Result<()> {
    lease::pulse(pipe)?;
    let mut last = Instant::now();
    let mut check_device = last + Duration::from_secs(2);
    while stop.pending() && backend.pending() && last.elapsed() < HEARTBEAT_LIMIT {
        match lease::received(pipe) {
            Ok(true) => last = Instant::now(),
            Ok(false) => {}
            Err(_) => break, // Closing the client end releases the lease.
        }
        if Instant::now() >= check_device {
            if !monitor.present() {
                break;
            }
            check_device = Instant::now() + Duration::from_secs(1);
        }
        progress.send(None)?;
        thread::sleep(POLL);
    }
    Ok(())
}

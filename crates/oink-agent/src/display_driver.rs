//! Only the local settings surface can request installation or the first
//! display check. Remote requests can use a previously confirmed setup.
use crate::api::{ApiError, ApiResult};
use crate::node::Node;
use oink_vdisplay::{Change, Status};

pub(crate) const UNSUPPORTED: &str = "display_source_hardware_unsupported: this PC can only receive a display";
#[cfg(any(windows, test))]
pub(crate) const UNCONFIRMED: &str = "display_first_use_unconfirmed: confirm the display locally on the source";
#[cfg(any(windows, test))]
pub(crate) const FAILED: &str = "display_driver_failed: the virtual display could not be verified";
#[cfg(windows)]
pub(crate) const BUSY: &str = "display_driver_busy: driver operation already running";

#[cfg(any(windows, test))]
fn require_confirmed(status: Status) -> Result<(), &'static str> {
    use oink_vdisplay::State;
    match status.state {
        State::Installed if status.confirmed => Ok(()),
        State::Installed | State::Cancelled => Err(UNCONFIRMED),
        State::Unsupported => Err(UNSUPPORTED),
        State::Unmanaged => Err("display_driver_unmanaged: a different application owns the display driver"),
        State::NotInstalled | State::VersionMismatch | State::NotLoaded => {
            Err("display_driver_missing: install or repair the display driver on the source")
        }
        State::Error => Err(FAILED),
    }
}

#[cfg(windows)]
pub(crate) fn verify_source(node: &Node) -> Result<(), String> {
    let status = node.display_driver(Operation::Status).map_err(|_| {
        if windows::CONFIRMING.load(std::sync::atomic::Ordering::Acquire) {
            UNCONFIRMED
        } else {
            BUSY
        }
    })?;
    require_confirmed(status).map_err(str::to_owned)
}

#[cfg(windows)]
pub(crate) use windows::acquire;

/// The control owner can go away during native activation. A late lease
/// stays local to this call and is released before an error is returned.
#[cfg(any(windows, test))]
fn activate<T>(
    active: impl Fn() -> Result<(), String>,
    acquire: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    active()?;
    let resource = acquire()?;
    active()?;
    Ok(resource)
}

pub(crate) fn enabled() -> bool {
    cfg!(windows) && env!("OINK_RELEASE_VERSION").ends_with("-test")
}

/// The input and control loops can read the last hardware assessment without
/// invoking DXGI or starting the driver inspector. Recheck it on every open.
pub(crate) fn supported() -> bool {
    #[cfg(windows)]
    {
        enabled() && windows::SUPPORTED.load(std::sync::atomic::Ordering::Acquire)
    }
    #[cfg(not(windows))]
    false
}

pub(crate) fn checking_hardware() -> bool {
    #[cfg(windows)]
    {
        windows::CHECKING.load(std::sync::atomic::Ordering::Acquire)
    }
    #[cfg(not(windows))]
    false
}

#[derive(Clone, Copy)]
pub(crate) enum Operation {
    Status,
    Install,
    Uninstall,
    Confirm,
}

impl From<Change> for Operation {
    fn from(value: Change) -> Self {
        match value {
            Change::Install => Self::Install,
            Change::Uninstall => Self::Uninstall,
        }
    }
}

impl Node {
    pub(crate) fn display_driver(&self, operation: Operation) -> ApiResult<Status> {
        if !self.native_services_enabled() || !enabled() {
            return if matches!(operation, Operation::Status) {
                Ok(Status::default())
            } else {
                Err(ApiError::Unsupported {
                    message: "Display driver installation unavailable".into(),
                })
            };
        }
        #[cfg(windows)]
        {
            use oink_foundation::window_share::{WindowDirection, WindowState};
            if !matches!(operation, Operation::Status)
                && self.inner.window_share.get().is_some_and(|handle| {
                    handle.sessions().iter().any(|s| {
                        s.direction == WindowDirection::Source
                            && matches!(s.state, WindowState::Connecting | WindowState::Ready)
                    })
                })
            {
                return Err(ApiError::Unavailable {
                    message: "display_request_busy: stop the active extended display".into(),
                });
            }
            windows::perform(self, operation)
        }
        #[cfg(not(windows))]
        Ok(Status::default())
    }
}

#[cfg(windows)]
pub(crate) fn startup() {
    use std::sync::atomic::Ordering;
    if enabled() {
        windows::CHECKING.store(true, Ordering::Release);
        let started = std::thread::Builder::new()
            .name("display-driver-reset".into())
            .spawn(|| {
                if let Err(error) = oink_vdisplay::task::stop() {
                    tracing::warn!(%error, "could not close a previous virtual display");
                }
                if let Err(error) = windows::assess() {
                    tracing::warn!(%error, "could not check extended display hardware");
                }
                windows::CHECKING.store(false, Ordering::Release);
            });
        if let Err(error) = started {
            windows::CHECKING.store(false, Ordering::Release);
            tracing::warn!(%error, "could not start extended display hardware check");
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::config::UiLanguage;
    use oink_vdisplay::{
        State, device,
        hardware::{Hardware, hardware},
        lease,
    };
    use std::sync::{
        RwLock,
        atomic::{AtomicBool, Ordering},
    };

    static CHANGING: RwLock<()> = RwLock::new(());
    pub(super) static CHECKING: AtomicBool = AtomicBool::new(false);
    pub(super) static SUPPORTED: AtomicBool = AtomicBool::new(false);
    pub(super) static CONFIRMING: AtomicBool = AtomicBool::new(false);

    pub(super) fn assess() -> anyhow::Result<Hardware> {
        let machine = hardware()?;
        SUPPORTED.store(machine.supported, Ordering::Release);
        Ok(machine)
    }

    /// Do not race a local repair, an uninstall, or a first-use check.
    /// The privileged task independently validates the package and device
    /// owner. Only the interactive agent can validate this user's consent.
    pub(crate) fn acquire(node: &Node, active: impl Fn() -> Result<(), String>) -> Result<lease::Lease, String> {
        let _stable = CHANGING.try_read().map_err(|_| BUSY)?;
        if !enabled() || !node.native_services_enabled() {
            return Err(UNSUPPORTED.into());
        }
        let machine = assess().map_err(|_| FAILED)?;
        if !machine.supported {
            return Err(UNSUPPORTED.into());
        }
        if node.settings().display_confirmation.as_ref() != Some(&machine.fingerprint) {
            return Err(UNCONFIRMED.into());
        }
        activate(active, || {
            lease::Lease::acquire().map_err(|error| {
                tracing::warn!(%error, "could not acquire the extended display");
                FAILED.to_owned()
            })
        })
    }

    fn chinese(language: UiLanguage) -> bool {
        let mut buffer = [0u16; 85];
        // SAFETY: the slice includes space for the locale's trailing NUL.
        let len = unsafe { ::windows::Win32::Globalization::GetUserDefaultLocaleName(&mut buffer) };
        let locale = String::from_utf16_lossy(&buffer[..(len.max(1) - 1) as usize]);
        language.resolve(&locale) == UiLanguage::SimplifiedChinese
    }

    fn perform_inner(node: &Node, operation: Operation) -> anyhow::Result<Status> {
        let machine = assess()?;
        if !machine.supported {
            return Ok(Status::default());
        }
        let current = device::inspect_for(&machine)?;
        let confirmed =
            current == State::Installed && node.settings().display_confirmation.as_ref() == Some(&machine.fingerprint);
        match operation {
            Operation::Confirm if current == State::Installed && !confirmed => {
                CONFIRMING.store(true, Ordering::Release);
                let result = lease::check_display(chinese(node.settings().ui_language));
                CONFIRMING.store(false, Ordering::Release);
                if !result? {
                    return Ok(Status {
                        state: State::Cancelled,
                        confirmed: false,
                    });
                }
                let checked = assess()?;
                anyhow::ensure!(
                    checked.supported && checked.fingerprint == machine.fingerprint,
                    "graphics configuration changed during confirmation"
                );
                node.update_settings(|prefs| prefs.display_confirmation = Some(machine.fingerprint))?;
                Ok(Status {
                    state: State::Installed,
                    confirmed: true,
                })
            }
            Operation::Install | Operation::Uninstall => {
                let action = if matches!(operation, Operation::Install) {
                    Change::Install
                } else {
                    Change::Uninstall
                };
                if !current.allows(action) {
                    return Ok(Status {
                        state: current,
                        confirmed,
                    });
                }
                lease::shutdown();
                let state = std::thread::Builder::new()
                    .name("display-driver-install".into())
                    .spawn(move || device::request(action))?
                    .join()
                    .map_err(|_| anyhow::anyhow!("driver installation worker stopped"))??;
                if matches!(state, State::Installed | State::NotInstalled) {
                    node.update_settings(|prefs| prefs.display_confirmation = None)?;
                }
                Ok(Status {
                    state,
                    confirmed: false,
                })
            }
            _ => Ok(Status {
                state: current,
                confirmed,
            }),
        }
    }

    pub(super) fn perform(node: &Node, operation: Operation) -> ApiResult<Status> {
        let busy = || ApiError::Unavailable { message: BUSY.into() };
        let result = if matches!(operation, Operation::Status) {
            let _read = CHANGING.try_read().map_err(|_| busy())?;
            perform_inner(node, operation)
        } else {
            let _write = CHANGING.try_write().map_err(|_| busy())?;
            perform_inner(node, operation)
        };
        Ok(result.unwrap_or_else(|error| {
            tracing::warn!(%error, "display driver operation failed");
            Status {
                state: State::Error,
                confirmed: false,
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use crate::config::AgentConfig;

    #[test]
    fn a_stop_before_activation_skips_the_device_and_a_late_lease_drops_once() {
        use std::cell::Cell;
        struct Lease<'a>(&'a Cell<u32>);
        impl Drop for Lease<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let stopped = Cell::new(true);
        let releases = Cell::new(0);
        let check = || {
            if stopped.get() {
                Err(String::from("stopped"))
            } else {
                Ok(())
            }
        };
        assert!(super::activate::<()>(check, || panic!("opened a cancelled display")).is_err());
        stopped.set(false);
        assert!(
            super::activate(check, || {
                stopped.set(true);
                Ok(Lease(&releases))
            })
            .is_err()
        );
        assert_eq!(releases.get(), 1);
        stopped.set(false);
        let lease = super::activate(check, || Ok(Lease(&releases))).unwrap();
        assert_eq!(releases.get(), 1);
        drop(lease);
        assert_eq!(releases.get(), 2);
    }

    #[test]
    fn only_an_installed_and_locally_confirmed_driver_can_start_a_session() {
        use oink_vdisplay::{State::*, Status};
        for (state, marker) in [
            (Unsupported, "display_source_hardware_unsupported"),
            (NotInstalled, "display_driver_missing"),
            (VersionMismatch, "display_driver_missing"),
            (NotLoaded, "display_driver_missing"),
            (Unmanaged, "display_driver_unmanaged"),
            (Cancelled, "display_first_use_unconfirmed"),
            (Installed, "display_first_use_unconfirmed"),
            (Error, "display_driver_failed"),
        ] {
            for confirmed in [false, true] {
                let result = super::require_confirmed(Status { state, confirmed });
                if state == Installed && confirmed {
                    assert!(result.is_ok());
                } else {
                    assert_eq!(result.unwrap_err().split_once(':').unwrap().0, marker);
                }
            }
        }
    }

    #[test]
    fn display_confirmation_survives_restart_but_clears_on_removal_and_stays_local() {
        let dir = tempfile::tempdir().unwrap();
        let load = || AgentConfig::load_from(dir.path()).unwrap();
        let mut config = load();
        let owner = config.owner().preferences();
        let key = "a".repeat(64);
        assert!(config.settings.display_confirmation.is_none());
        config.update(|s| s.display_confirmation = Some(key.clone())).unwrap();
        let mut fresh = load();
        assert_eq!(fresh.settings.display_confirmation, Some(key));
        assert_eq!(fresh.owner().preferences(), owner);
        fresh.update(|s| s.display_confirmation = None).unwrap();
        assert!(load().settings.display_confirmation.is_none());
    }
}

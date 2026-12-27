//! Only the local settings surface can request installation or the first
//! display check. Remote requests can use a previously confirmed setup.
use crate::api::{ApiError, ApiResult};
use crate::node::Node;
use oink_vdisplay::{Change, Status};

pub(crate) fn enabled() -> bool {
    cfg!(windows) && env!("OINK_RELEASE_VERSION").ends_with("-test")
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
    if enabled() {
        let _ = std::thread::Builder::new()
            .name("display-driver-reset".into())
            .spawn(|| {
                if let Err(error) = oink_vdisplay::task::stop() {
                    tracing::warn!(%error, "could not close a previous virtual display");
                }
            });
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use crate::config::UiLanguage;
    use oink_vdisplay::{State, device, hardware::hardware, lease};
    use std::sync::Mutex;

    static CHANGING: Mutex<()> = Mutex::new(());

    fn chinese(language: UiLanguage) -> bool {
        let mut buffer = [0u16; 85];
        // SAFETY: the slice includes space for the locale's trailing NUL.
        let len = unsafe { ::windows::Win32::Globalization::GetUserDefaultLocaleName(&mut buffer) };
        let locale = String::from_utf16_lossy(&buffer[..(len.max(1) - 1) as usize]);
        language.resolve(&locale) == UiLanguage::SimplifiedChinese
    }

    fn perform_inner(node: &Node, operation: Operation) -> anyhow::Result<Status> {
        let machine = hardware()?;
        if !machine.supported {
            return Ok(Status::default());
        }
        let current = device::inspect_for(&machine)?;
        let confirmed =
            current == State::Installed && node.settings().display_confirmation.as_ref() == Some(&machine.fingerprint);
        match operation {
            Operation::Confirm if current == State::Installed && !confirmed => {
                if !lease::check_display(chinese(node.settings().ui_language))? {
                    return Ok(Status {
                        state: State::Cancelled,
                        confirmed: false,
                    });
                }
                let checked = hardware()?;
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
        let _operation = CHANGING.try_lock().map_err(|_| ApiError::Unavailable {
            message: "display_driver_busy: driver operation already running".into(),
        })?;
        Ok(perform_inner(node, operation).unwrap_or_else(|error| {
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

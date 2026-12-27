//! The local settings surface alone can request installation. A peer's
//! display request never invokes the privileged installer.
use crate::api::{ApiError, ApiResult};
use crate::node::Node;
use oink_vdisplay::{Change, Status};

pub(crate) fn enabled() -> bool {
    cfg!(windows) && env!("OINK_RELEASE_VERSION").ends_with("-test")
}

impl Node {
    pub(crate) fn display_driver(&self, change: Option<Change>) -> ApiResult<Status> {
        if !self.native_services_enabled() || !enabled() {
            return if change.is_none() {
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
            if change.is_some()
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
            windows::perform(change)
        }
        #[cfg(not(windows))]
        Ok(Status::default())
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use oink_vdisplay::{State, device, hardware::hardware};
    use std::sync::Mutex;

    static CHANGING: Mutex<()> = Mutex::new(());

    fn perform_inner(change: Option<Change>) -> anyhow::Result<Status> {
        let machine = hardware()?;
        if !machine.supported {
            return Ok(Status::default());
        }
        let current = device::inspect()?;
        let state = if let Some(action) = change.filter(|c| current.allows(*c)) {
            std::thread::Builder::new()
                .name("display-driver-install".into())
                .spawn(move || device::request(action))?
                .join()
                .map_err(|_| anyhow::anyhow!("driver installation worker stopped"))??
        } else {
            current
        };
        Ok(Status {
            state,
            confirmed: false,
        })
    }

    pub(super) fn perform(change: Option<Change>) -> ApiResult<Status> {
        let _operation = CHANGING.try_lock().map_err(|_| ApiError::Unavailable {
            message: "display_driver_busy: driver operation already running".into(),
        })?;
        Ok(perform_inner(change).unwrap_or_else(|error| {
            tracing::warn!(%error, "display driver operation failed");
            Status {
                state: State::Error,
                confirmed: false,
            }
        }))
    }
}

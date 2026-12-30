//! A display driver belongs to the local installation, never to a peer.
//! Staging its package and attaching a monitor are separate operations.

use serde::{Deserialize, Serialize};

#[cfg(any(windows, test))]
pub mod confirm;
#[cfg(windows)]
pub mod device;
pub mod hardware;
#[cfg(any(windows, test))]
pub mod lease;
#[cfg(any(windows, test))]
mod return_windows;
pub mod settings;
#[cfg(windows)]
pub mod task;
#[cfg(any(windows, test))]
pub mod topology;
#[cfg(windows)]
pub mod window;

pub const DRIVER_VERSION: &str = "26.12.3";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Unsupported,
    NotInstalled,
    Installed,
    Unmanaged,
    VersionMismatch,
    NotLoaded,
    Cancelled,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    pub confirmed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Install,
    Uninstall,
}

impl State {
    /// A local request may repair an incomplete installation. The elevated
    /// operation independently checks ownership immediately before any write.
    pub fn allows(self, change: Change) -> bool {
        match self {
            Self::NotInstalled => change == Change::Install,
            Self::Installed => change == Change::Uninstall,
            Self::VersionMismatch | Self::NotLoaded => true,
            Self::Unsupported | Self::Unmanaged | Self::Cancelled | Self::Error => false,
        }
    }

    #[cfg(any(windows, test))]
    fn inspection(out: &[u8]) -> Self {
        match std::str::from_utf8(out).map(str::trim) {
            Ok("installed") => Self::Installed,
            Ok("not_installed") => Self::NotInstalled,
            Ok("unmanaged") => Self::Unmanaged,
            Ok("not_loaded") => Self::NotLoaded,
            Ok("version_mismatch") => Self::VersionMismatch,
            _ => Self::Error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_acknowledges_only_an_unambiguous_ownership_result() {
        for (token, state, install, uninstall) in [
            ("installed\r\n", State::Installed, false, true),
            ("not_installed", State::NotInstalled, true, false),
            ("unmanaged", State::Unmanaged, false, false),
            ("not_loaded", State::NotLoaded, true, true),
            ("version_mismatch", State::VersionMismatch, true, true),
            ("installed\nunmanaged", State::Error, false, false),
            ("", State::Error, false, false),
        ] {
            assert_eq!(State::inspection(token.as_bytes()), state);
            assert_eq!(state.allows(Change::Install), install);
            assert_eq!(state.allows(Change::Uninstall), uninstall);
        }
    }
}

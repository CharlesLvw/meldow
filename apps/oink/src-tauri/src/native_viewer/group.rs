//! The window that delivered the first answer may be the first to close.
//! Each live entry owns the same connection, including entries whose page is
//! still starting. An individual decoder only owns its track subscription.
use super::{ErrorCallback, FrameCallback, Shared, lock};
use anyhow::{Context, Result, ensure};
use oink_foundation::window_share::WINDOW_SLOTS;
use oink_video::receiver::{WindowReceiver, WindowTrack};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[derive(Default)]
pub(crate) struct WindowGroup {
    connection: OnceLock<WindowReceiver>,
    members: Mutex<Members>,
}

#[derive(Default)]
struct Members {
    failure: Option<String>,
    viewers: [Weak<Shared>; WINDOW_SLOTS],
}

impl WindowGroup {
    /// The agent sends other slots only after receiving this connection's answer.
    pub(super) async fn attach(
        self: &Arc<Self>,
        slot: usize,
        viewer: &Arc<Shared>,
        offer: Option<&str>,
        on_frame: FrameCallback,
    ) -> Result<(WindowTrack, Option<String>)> {
        let answer = if let Some(offer) = offer {
            ensure!(self.connection.get().is_none(), "repeated window group offer");
            let group = Arc::downgrade(self);
            let on_error: ErrorCallback = Arc::new(move |error| {
                if let Some(group) = group.upgrade() {
                    group.failed(error);
                }
            });
            let (connection, answer) = WindowReceiver::answer(offer, on_error).await?;
            ensure!(self.connection.set(connection).is_ok(), "window group already answered");
            Some(answer)
        } else {
            None
        };
        let receiver = self.connection.get().context("no live connection for this window")?;
        let mut members = lock(&self.members);
        ensure!(members.failure.is_none(), "window group ended");
        let member = members.viewers.get_mut(slot).context("invalid window slot")?;
        let anchor = lock(&viewer.state).geometry.rtp_timestamp;
        let failed = Arc::downgrade(viewer);
        let track = receiver.attach_with_error(
            slot,
            anchor,
            on_frame,
            Arc::new(move |error| {
                if let Some(viewer) = failed.upgrade() {
                    viewer.fail(error);
                }
            }),
        )?;
        *member = Arc::downgrade(viewer);
        Ok((track, answer))
    }

    fn failed(&self, error: String) {
        let viewers = {
            let mut members = lock(&self.members);
            members.failure = Some(error.clone());
            members.viewers.clone()
        };
        for viewer in viewers.into_iter().filter_map(|v| v.upgrade()) {
            viewer.fail(error.clone());
        }
    }
}

impl Drop for WindowGroup {
    fn drop(&mut self) {
        if let Some(receiver) = self.connection.take() {
            tauri::async_runtime::spawn(async move { receiver.close().await });
        }
    }
}

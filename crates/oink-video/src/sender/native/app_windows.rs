//! A single WebRTC connection with four stable, send-only H.264 transceivers.
//! Opening a window starts capture on a vacant slot. The packetizer stays alive
//! when the slot is vacated, so sequence numbers and RTP timestamps never reset.

use super::*;
use crate::receiver::{WINDOW_READY_LABEL, WINDOW_READY_MESSAGE};
#[cfg(target_os = "macos")]
use oink_foundation::window_share::WindowInfo;
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use std::sync::atomic::AtomicUsize;

const SLOTS: usize = 4;
type WindowGeometryCallback = Arc<dyn Fn(usize, WindowGeometry) + Send + Sync>;
type WindowErrorCallback = Arc<dyn Fn(Option<usize>, String) + Send + Sync>;

/// The first revision identifies one lifetime of a slot. Subsequent geometry
/// revisions are strictly increasing even when a different window reuses it.
#[derive(Default)]
struct Lease {
    first: Option<u64>,
    revision: u64,
    visible: bool,
    published: bool,
    reduced: bool,
}

impl Lease {
    fn open(&mut self, geometry: WindowGeometry) -> Result<()> {
        ensure!(self.first.is_none(), "window slot already in use");
        ensure!(
            geometry.valid() && geometry.revision > self.revision,
            "invalid or stale window geometry"
        );
        self.first = Some(geometry.revision);
        self.revision = geometry.revision;
        self.visible = true;
        self.published = false;
        self.reduced = false;
        Ok(())
    }

    fn current(&self, revision: u64) -> bool {
        self.first.is_some() && self.revision == revision
    }

    fn accepts(&self, revision: u64) -> bool {
        self.visible && self.current(revision)
    }
}

struct WindowSlot {
    // Native teardown waits for capture callbacks. Those callbacks only take
    // the lease, never the control lock or the native capture lock.
    control: Mutex<()>,
    lease: Arc<Mutex<Lease>>,
    capture: CaptureOwner,
    frames: Arc<FrameQueue>,
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    markers: Arc<FrameMarkers>,
    playout_delay_id: Arc<AtomicU8>,
}

impl WindowSlot {
    fn stop(&self) {
        let _control = lock(&self.control);
        {
            let mut lease = lock(&self.lease);
            lease.first = None;
            lease.published = false;
            lease.visible = false;
            self.frames.restart();
        }
        let old = lock(&self.capture).take();
        drop(old);
    }

    fn next(&self) -> Option<QueuedFrame> {
        let lease = lock(&self.lease);
        if !lease.published || !lease.visible {
            return None;
        }
        let queued = self
            .frames
            .pop()
            .filter(|frame| lease.accepts(frame.frame.geometry.revision));
        let capture = if queued.is_none() {
            lock(&self.capture).clone()
        } else {
            None
        };
        drop(lease);
        if let Some(capture) = capture
            && self.frames.take_keyframe_request()
        {
            capture.request_keyframe();
        }
        queued
    }

    /// Drop cadence under sustained pressure, retaining full pixels. Avoid
    /// configuring the shared encoder queue while holding the callback lock.
    fn reduce_background(&self, reduce: bool) {
        let mut lease = lock(&self.lease);
        if !lease.published || !lease.visible || lease.reduced == reduce {
            return;
        }
        let Some(capture) = lock(&self.capture).clone() else {
            return;
        };
        let token = lease.first;
        lease.reduced = reduce;
        drop(lease);
        let fps = if reduce {
            DEFAULT_FRAME_RATE / 2
        } else {
            DEFAULT_FRAME_RATE
        };
        if let Err(error) = capture.set_frame_rate(fps) {
            let mut lease = lock(&self.lease);
            if lease.first == token {
                lease.reduced = !reduce;
            }
            tracing::warn!(%error, "independent window rate change rejected");
        }
    }

    fn media<'a>(&'a self, state: &'a State) -> Media<'a> {
        Media {
            state,
            capture: &self.capture,
            frames: &self.frames,
            track: &self.track,
            rtp_sender: &self.sender,
            ssrc: self.ssrc,
            markers: &self.markers,
            playout_delay_id: &self.playout_delay_id,
        }
    }

    async fn feedback(&self) -> Result<()> {
        loop {
            handle_feedback(self.track.poll().await, &self.frames)?;
            self.frames.changed.notify_one();
        }
    }
}

struct Group {
    state: Arc<State>,
    slots: [WindowSlot; SLOTS],
    foreground: AtomicUsize,
    changed: Arc<Notify>,
}

/// A group of independently captured windows on a single authenticated route.
/// The caller must authenticate both the offer and the answer.
pub struct WindowSender {
    group: Arc<Group>,
    transport: Transport,
    #[cfg(target_os = "macos")]
    on_error: WindowErrorCallback,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for WindowSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowSender")
            .field("closed", &self.transport.state.closed.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl WindowSender {
    pub async fn new(
        peer_address: SocketAddr,
        on_geometry: WindowGeometryCallback,
        on_error: WindowErrorCallback,
    ) -> Result<Self> {
        Self::open(crate::route::media_bind_address(peer_address)?, on_geometry, on_error).await
    }

    async fn open(
        bind: SocketAddr,
        on_geometry: WindowGeometryCallback,
        on_error: WindowErrorCallback,
    ) -> Result<Self> {
        let changed = Arc::new(Notify::new());
        let mut tracks = Vec::with_capacity(SLOTS);
        let mut observers = Vec::with_capacity(SLOTS);
        for index in 0..SLOTS {
            // The peer can identify a slot before any of the others have
            // sent media. Reserve the low two bits for the negotiated slot.
            let ssrc = (new_ssrc()?.max(4) & !3) | index as u32;
            let track = video_track(ssrc, format!("meldow-slot-{index}"))?;
            let lease = Arc::new(Mutex::new(Lease::default()));
            let current = Arc::clone(&lease);
            let notify = Arc::clone(&on_geometry);
            let frames = Arc::new(FrameQueue {
                changed: Arc::clone(&changed),
                ..Default::default()
            });
            let observer = ObservedTrack::new(
                ssrc,
                Arc::clone(&frames),
                Arc::new(move |geometry| {
                    // A minimize can race the first packet. Still announce its
                    // anchor so restoring a static window never needs a new revision.
                    if lock(&current).current(geometry.revision) {
                        notify(index, geometry);
                    }
                }),
            );
            tracks.push((
                lease,
                frames,
                track,
                ssrc,
                Arc::clone(&observer.markers),
                Arc::clone(&observer.playout_delay_id),
            ));
            observers.push(observer);
        }
        let fail = Arc::clone(&on_error);
        let transport = Transport::new(bind, Arc::new(move |error| fail(None, error)), observers).await?;
        let mut slots = Vec::with_capacity(SLOTS);
        for (lease, frames, track, ssrc, markers, playout_delay_id) in tracks {
            let transceiver = transport
                .connection
                .add_transceiver_from_track(
                    Arc::clone(&track) as Arc<dyn TrackLocal>,
                    Some(RTCRtpTransceiverInit {
                        direction: RTCRtpTransceiverDirection::Sendonly,
                        ..Default::default()
                    }),
                )
                .await?;
            let sender = transceiver.sender().await?.context("missing window video sender")?;
            slots.push(WindowSlot {
                control: Mutex::new(()),
                lease,
                frames,
                track,
                sender,
                ssrc,
                markers,
                playout_delay_id,
                capture: Arc::default(),
            });
        }
        // An idle app can produce exactly one IDR. A locally connected
        // transport can start before the peer's SRTP path is ready to
        // create its first track, in which case even PLI is unavailable.
        let ready = transport
            .connection
            .create_data_channel(WINDOW_READY_LABEL, None)
            .await?;
        let group = Arc::new(Group {
            state: Arc::clone(&transport.state),
            slots: slots.try_into().map_err(|_| anyhow!("incomplete window track set"))?,
            foreground: AtomicUsize::new(0),
            changed,
        });
        let worker = Arc::clone(&group);
        let task = tokio::spawn(async move {
            if let Err(error) = worker.run(ready).await {
                worker.state.fail(error.to_string());
            }
            for slot in &worker.slots {
                stop_capture(&slot.capture).await;
            }
        });
        Ok(Self {
            group,
            transport,
            #[cfg(target_os = "macos")]
            on_error,
            task: Mutex::new(Some(task)),
        })
    }

    pub async fn offer(&self) -> Result<String> {
        self.transport.offer().await
    }

    pub async fn answer(&self, sdp: String) -> Result<()> {
        self.transport.answer(sdp).await
    }

    fn slot(&self, index: usize) -> Result<&WindowSlot> {
        self.group.state.check_open()?;
        self.group.slots.get(index).context("invalid window slot")
    }

    /// Blocking: call away from the UI or media runtime thread.
    #[cfg(target_os = "macos")]
    pub fn start_slot(&self, index: usize, window: &WindowInfo, geometry: WindowGeometry) -> Result<()> {
        let slot = self.slot(index)?;
        let _control = lock(&slot.control);
        ensure!(window.valid(), "invalid window identity");
        lock(&slot.lease).open(geometry)?;
        slot.frames.restart();
        let lease = Arc::clone(&slot.lease);
        let notify_error = Arc::clone(&self.on_error);
        let token = geometry.revision;
        let failure: capture::ErrorCallback = Arc::new(move |error| {
            if lock(&lease).first == Some(token) {
                notify_error(Some(index), error);
            }
        });
        let notify_error = Arc::clone(&failure);
        let lease = Arc::clone(&slot.lease);
        let frames = Arc::clone(&slot.frames);
        let callback = Arc::new(move |frame: EncodedFrame| {
            let current = lock(&lease);
            if current.first == Some(token) && current.accepts(frame.geometry.revision) {
                let result = frames.push(frame);
                drop(current);
                if let Err(error) = result {
                    notify_error(error);
                }
            }
        });
        let result = capture::start_window(window, geometry, callback, failure);
        match result {
            Ok(session) => {
                let mut owner = lock(&slot.capture);
                self.group.state.check_open()?;
                *owner = Some(Arc::new(session));
                slot.frames.changed.notify_one();
                Ok(())
            }
            Err(error) => {
                lock(&slot.lease).first = None;
                slot.frames.restart();
                Err(error)
            }
        }
    }

    /// Only publish after the owner has rechecked consent and sent the
    /// new window identity on the reliable control stream. A static picture
    /// captured during startup stays queued until this point.
    pub fn publish_slot(&self, index: usize) {
        let Ok(slot) = self.slot(index) else { return };
        let mut lease = lock(&slot.lease);
        if lease.first.is_some() {
            lease.published = true;
            slot.frames.changed.notify_one();
        }
    }

    /// A stop withdraws the slot before draining its native callbacks.
    pub fn stop_slot(&self, index: usize) {
        if let Some(slot) = self.group.slots.get(index) {
            slot.stop();
        }
    }

    pub fn focus(&self, index: usize) {
        if let Some(slot) = self.group.slots.get(index) {
            self.group.foreground.store(index, Ordering::Release);
            slot.reduce_background(false);
        }
    }

    pub fn set_visible(&self, index: usize, visible: bool) {
        let Ok(slot) = self.slot(index) else { return };
        let _control = lock(&slot.control);
        let mut lease = lock(&slot.lease);
        if lease.first.is_none() || lease.visible == visible {
            return;
        }
        lease.visible = visible;
        slot.frames.recover();
        drop(lease);
        #[cfg(target_os = "macos")]
        if let Some(capture) = lock(&slot.capture).as_ref() {
            capture.set_window_visible(visible);
        }
    }

    #[cfg(target_os = "macos")]
    pub fn resize_slot(&self, index: usize, geometry: WindowGeometry) -> Result<()> {
        let slot = self.slot(index)?;
        let _control = lock(&slot.control);
        let mut lease = lock(&slot.lease);
        ensure!(
            lease.first.is_some() && geometry.valid() && geometry.revision > lease.revision,
            "invalid window resize revision"
        );
        let capture = lock(&slot.capture).clone().context("window is not being captured")?;
        // Retire the old geometry before allowing the native callback to
        // enqueue the new one. Serialize resize with removal, but do not
        // hold the callback's lease across a native operation.
        let previous = lease.revision;
        lease.revision = geometry.revision;
        slot.frames.recover();
        drop(lease);
        if let Err(error) = capture.resize(geometry) {
            lock(&slot.lease).revision = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn counters(&self, index: usize) -> Option<VideoCounters> {
        let slot = self.group.slots.get(index)?;
        Some(counters(&self.group.state, &slot.capture, &slot.frames))
    }

    pub async fn close(&self) {
        self.group.state.stop();
        let task = lock(&self.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        let _ = self.transport.connection.close().await;
    }

    /// Test fixtures use the same RTP senders, shared pacer and receiver
    /// feedback, without requiring screen recording or a physical display.
    #[cfg(feature = "test-support")]
    pub async fn from_encoded(on_geometry: WindowGeometryCallback, on_error: WindowErrorCallback) -> Result<Self> {
        Self::open(SocketAddr::from(([127, 0, 0, 1], 0)), on_geometry, on_error).await
    }

    #[cfg(feature = "test-support")]
    pub fn push_encoded(&self, index: usize, frame: EncodedFrame) -> Result<()> {
        let slot = self.slot(index)?;
        let mut lease = lock(&slot.lease);
        if lease.first.is_none() {
            lease.open(frame.geometry)?;
            lease.published = true;
        } else if frame.geometry.revision > lease.revision {
            lease.revision = frame.geometry.revision;
            slot.frames.recover();
        }
        if lease.accepts(frame.geometry.revision) {
            slot.frames.push(frame).map_err(|e| anyhow!(e))?;
        }
        Ok(())
    }
}

impl Drop for WindowSender {
    fn drop(&mut self) {
        self.group.state.stop();
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
        for slot in &self.group.slots {
            slot.frames.close();
        }
    }
}

async fn wait_ready(channel: &dyn DataChannel) -> Result<()> {
    while let Some(event) = channel.poll().await {
        match event {
            DataChannelEvent::OnMessage(message)
                if !message.is_string && message.data.as_ref() == WINDOW_READY_MESSAGE =>
            {
                return Ok(());
            }
            DataChannelEvent::OnClosing | DataChannelEvent::OnClose => break,
            _ => {}
        }
    }
    bail!("window video receiver closed before it was ready")
}

impl Group {
    async fn run(&self, ready: Arc<dyn DataChannel>) -> Result<()> {
        if !wait_connected(&self.state).await? {
            return Ok(());
        }
        tokio::select! {
            _ = self.state.closed() => return Ok(()),
            result = tokio::time::timeout(SIGNAL_TIMEOUT, wait_ready(ready.as_ref())) => {
                result.context("window video receiver readiness timed out")??;
            }
        }
        let mut payloads = [0; SLOTS];
        for (i, slot) in self.slots.iter().enumerate() {
            payloads[i] = negotiate_payload(&self.state, &slot.sender, &slot.playout_delay_id).await?;
        }
        let [a, b, c, d] = &self.slots;
        tokio::select! {
            _ = self.state.closed() => Ok(()),
            result = a.feedback() => result,
            result = b.feedback() => result,
            result = c.feedback() => result,
            result = d.feedback() => result,
            result = self.send(payloads) => result,
            result = self.monitor() => result,
        }
    }

    async fn send(&self, payloads: [u8; SLOTS]) -> Result<()> {
        loop {
            let first = self.foreground.load(Ordering::Acquire);
            let mut wrote = false;
            // Give the foreground first access to the shared pacer. One
            // frame per slot per pass keeps a busy editor from starving the rest.
            for offset in 0..SLOTS {
                let index = (first + offset) % SLOTS;
                let slot = &self.slots[index];
                if let Some(queued) = slot.next() {
                    slot.media(&self.state).write_frame(payloads[index], queued).await?;
                    wrote = true;
                }
            }
            if !wrote {
                self.changed.notified().await;
            }
        }
    }

    async fn monitor(&self) -> Result<()> {
        let mut last = [VideoCounters::default(); SLOTS];
        let mut previous = Instant::now();
        let mut load = GroupLoad::default();
        let mut budget = VideoBudget::new();
        loop {
            tokio::time::sleep(FEEDBACK_WINDOW).await;
            let current = Instant::now();
            let elapsed = current.duration_since(previous);
            previous = current;
            let mut totals = VideoCounters::default();
            let mut busy = false;
            for (index, slot) in self.slots.iter().enumerate() {
                let now = counters(&self.state, &slot.capture, &slot.frames);
                totals.packets += now.packets;
                totals.repairs += now.repairs;
                totals.sent_bytes += now.sent_bytes;
                totals.keyframe_requests += now.keyframe_requests;
                totals.overflows += now.overflows;
                let old = std::mem::replace(&mut last[index], now);
                let sent = now.sent.saturating_sub(old.sent);
                let requests = now.keyframe_requests.saturating_sub(old.keyframe_requests);
                let dropped = now.capture.encoder_dropped.saturating_sub(old.capture.encoder_dropped);
                let waited = now.capture.encoder_busy.saturating_sub(old.capture.encoder_busy);
                busy |= dropped >= 2 || waited >= 5;
                if sent != 0 || requests != 0 || dropped != 0 {
                    tracing::info!(
                        slot = index, foreground = index == self.foreground.load(Ordering::Acquire),
                        sent_fps = %format!("{:.1}", rate(old.sent, now.sent, elapsed)),
                        mbit_per_s = %format!("{:.2}", rate(old.sent_bytes, now.sent_bytes, elapsed)*8e-6),
                        idr = now.sent_keyframes.saturating_sub(old.sent_keyframes),
                        skipped = now.skipped.saturating_sub(old.skipped),
                        encoder_dropped = dropped, encoder_busy = waited,
                        repairs = now.repairs.saturating_sub(old.repairs),
                        target_fps = now.capture.target_fps, target_bps = now.capture.target_bps,
                        idle_repeats = now.capture.repeated.saturating_sub(old.capture.repeated),
                        mean_encode_us = mean_encode_us(old, now), requests, "independent window video"
                    );
                }
            }

            let previous = load.last;
            let pressure = budget.observe(previous, totals);
            let reduced = load.observe(totals, elapsed, busy || budget.percent < 100);
            for (index, slot) in self.slots.iter().enumerate() {
                let background = index != self.foreground.load(Ordering::Acquire);
                slot.reduce_background(reduced && background);
                if let Some(percent) = pressure
                    && let Some(capture) = lock(&slot.capture).as_ref()
                    && let Err(error) = capture.set_bitrate_percent(percent)
                {
                    tracing::warn!(%error, index, "independent window bitrate change rejected");
                }
            }
        }
    }
}

/// Apply the existing 4K60 desktop bitrate target to the aggregate traffic.
/// It is a sustained-load signal, not a hard limit or an idle per-slot charge.
#[derive(Default)]
struct GroupLoad {
    last: VideoCounters,
    stressed: u8,
    quiet: u8,
    reduced: bool,
}

impl GroupLoad {
    fn observe(&mut self, now: VideoCounters, elapsed: Duration, busy: bool) -> bool {
        let bps = rate(self.last.sent_bytes, now.sent_bytes, elapsed) * 8.0;
        self.last = now;
        if busy || bps > 45_000_000.0 {
            self.quiet = 0;
            self.stressed = self.stressed.saturating_add(1);
            if self.stressed >= 2 {
                self.reduced = true;
            }
        } else {
            self.stressed = 0;
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet >= 8 {
                self.reduced = false;
            }
        }
        self.reduced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oink_foundation::window_share::WindowRect;

    fn geometry(revision: u64) -> WindowGeometry {
        WindowGeometry {
            revision,
            rtp_timestamp: None,
            rect: WindowRect {
                x: 0.0,
                y: 0.0,
                width: 640.0,
                height: 360.0,
            },
            width: 640,
            height: 360,
        }
    }

    #[test]
    fn stale_capture_cannot_reopen_a_slot_or_publish_its_anchor() {
        let mut lease = Lease::default();
        lease.open(geometry(4)).unwrap();
        assert!(lease.accepts(4));
        assert!(lease.open(geometry(5)).is_err());
        lease.visible = false;
        assert!(!lease.accepts(4));
        assert!(lease.current(4), "a pending first anchor survives minimizing");
        lease.first = None;
        assert!(!lease.current(4));
        assert!(lease.open(geometry(4)).is_err());
        lease.open(geometry(5)).unwrap();
        assert!(!lease.accepts(4));
        assert!(lease.accepts(5));
    }

    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn early_static_frame_is_retained_and_minimized_slots_are_quiet() -> Result<()> {
        use crate::receiver::WindowReceiver;
        use tokio::sync::mpsc::unbounded_channel;

        let fixture = include_bytes!("../../../tests/fixtures/extended-display-640x360.h264");
        let end = fixture
            .windows(5)
            .enumerate()
            .find(|(i, bytes)| *i > 0 && *bytes == [0, 0, 0, 1, 9])
            .context("fixture needs a second access unit")?
            .0;
        let frame = |revision| EncodedFrame {
            data: fixture[6..end].to_vec(),
            timestamp: Instant::now(),
            duration: Duration::from_micros(16_667),
            geometry: geometry(revision),
        };
        let (anchors, mut points) = unbounded_channel();
        let (frames, mut pictures) = unbounded_channel();
        let sender = WindowSender::from_encoded(
            Arc::new(move |index, geometry| {
                let _ = anchors.send((index, geometry));
            }),
            Arc::new(|_, _| {}),
        )
        .await?;
        // An already open static window may have no later frame after ICE.
        lock(&sender.slot(3)?.lease).open(geometry(4))?;
        sender.push_encoded(3, frame(4))?;
        assert!(sender.slot(3)?.next().is_none(), "a pending window cannot send yet");
        sender.focus(3);
        let offer = sender.offer().await?;
        assert_eq!(offer.matches("a=sendonly").count(), SLOTS);
        let (receiver, answer) = WindowReceiver::answer(&offer, Arc::new(|_| {})).await?;
        let track = receiver.attach(
            3,
            None,
            Arc::new(move |picture| {
                let _ = frames.send(picture);
            }),
        )?;
        sender.answer(answer).await?;
        sender.publish_slot(3);
        let (index, first) = tokio::time::timeout(Duration::from_secs(5), points.recv())
            .await
            .with_context(|| {
                format!(
                    "no anchor; sender {:?}; receiver {:?}",
                    sender.counters(3),
                    track.counters()
                )
            })?
            .context("no anchor")?;
        assert_eq!((index, first.revision), (3, 4));
        track.update_anchor(first.rtp_timestamp.context("missing timestamp")?);
        let picture = tokio::time::timeout(Duration::from_secs(5), pictures.recv())
            .await
            .with_context(|| {
                format!(
                    "no static picture; sender {:?}; receiver {:?}",
                    sender.counters(3),
                    track.counters()
                )
            })?
            .context("no static picture")?;
        assert!(picture.keyframe);
        assert_eq!(Some(picture.rtp_timestamp), first.rtp_timestamp);

        sender.set_visible(3, false);
        sender.push_encoded(3, frame(4))?;
        assert_eq!(sender.counters(3).unwrap().queued, 1);
        sender.set_visible(3, true);
        sender.push_encoded(3, frame(4))?;
        let next = tokio::time::timeout(Duration::from_secs(5), pictures.recv())
            .await
            .with_context(|| {
                format!(
                    "no restored picture; sender {:?}; receiver {:?}",
                    sender.counters(3),
                    track.counters()
                )
            })?
            .context("no restored picture")?;
        assert!(next.keyframe);
        assert_ne!(next.rtp_timestamp, picture.rtp_timestamp);
        sender.stop_slot(3);
        assert!(sender.push_encoded(3, frame(4)).is_err());
        sender.close().await;
        receiver.close().await;
        Ok(())
    }

    #[test]
    fn one_keyframe_burst_does_not_lower_background_cadence() {
        let mut load = GroupLoad::default();
        let mut sample = VideoCounters::default();
        sample.sent_bytes += 6_000_000;
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        sample.sent_bytes += 6_000_000;
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        sample.sent_bytes += 6_000_000;
        assert!(load.observe(sample, FEEDBACK_WINDOW, false));
        for _ in 0..7 {
            assert!(load.observe(sample, FEEDBACK_WINDOW, false));
        }
        assert!(!load.observe(sample, FEEDBACK_WINDOW, false));
        assert!(!load.observe(sample, FEEDBACK_WINDOW, true));
        assert!(load.observe(sample, FEEDBACK_WINDOW, true));
    }
}

//! One thread per stream owns the graphics device, the decoder and the swap
//! chain. It decodes every frame it is given and presents the newest picture.

mod cursor;
mod decoder;
mod software;
mod surface;
mod window;

use crate::{CursorOverlay, Event, EventCallback, Frame, Rect, Stats};
use anyhow::{Context, Result, anyhow, bail};
use decoder::{Decoder, Picture, Pixels};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use surface::{Gpu, Output};
pub(crate) use window::PictureWindow;
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFShutdown, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};

/// How long the thread waits for a frame before checking the window size again.
const IDLE: Duration = Duration::from_millis(100);
/// More waiting frames than this, with no keyframe among them to jump to,
/// means decoding is behind the stream.
const MAX_BACKLOG: usize = 15;
/// Batches in a row that may be that far behind. One slow moment (the first
/// decode, a resize) is caught up by decoding; staying behind is not, and
/// the stream then resumes at a requested keyframe instead of showing ever
/// older pictures.
const MAX_BEHIND: u32 = 3;
/// A window smaller than this in either direction has nothing to draw into.
const MIN_WINDOW: u32 = 8;
/// Consecutive decoder failures, each after a fresh keyframe, before giving up.
const MAX_FAILURES: u32 = 5;
const START_TIMEOUT: Duration = Duration::from_secs(5);

enum Command {
    Frame(Frame),
    Repaint,
    Stop,
}

/// The picture window disappeared: its viewer is closing, which is no failure.
#[derive(Debug)]
struct WindowGone;

impl std::fmt::Display for WindowGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the picture window is gone")
    }
}

impl std::error::Error for WindowGone {}

pub(crate) struct Presenter {
    window: Arc<PictureWindow>,
    commands: mpsc::Sender<Command>,
    stats: Arc<Mutex<Stats>>,
    pub(super) software: bool,
}

impl Presenter {
    pub fn start(window: PictureWindow, on_event: EventCallback) -> Result<Self> {
        Self::start_with_fallback(window, on_event, false)
    }

    pub fn start_with_fallback(window: PictureWindow, on_event: EventCallback, allow_software: bool) -> Result<Self> {
        // SAFETY: reading the calling thread's identifier has no preconditions.
        if window.thread() == Some(unsafe { GetCurrentThreadId() }) {
            bail!("the presentation pipeline must not start on the picture window's own thread");
        }
        let window = Arc::new(window);
        let (commands, receiver) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let stats = Arc::new(Mutex::new(Stats::default()));
        // Detached: the thread ends by itself after `Stop`, releases the swap
        // chain and only then lets go of the window, which closes it.
        std::thread::Builder::new()
            .name("oink-present".into())
            .spawn({
                let window = Arc::clone(&window);
                let stats = Arc::clone(&stats);
                move || run(&window, &receiver, &on_event, &stats, &ready, allow_software)
            })
            .context("the presentation thread could not start")?;
        match started.recv_timeout(START_TIMEOUT) {
            Ok(Ok(software)) => {
                if !software {
                    // Attach only after successful startup. A timed-out worker
                    // must still see its command channel disconnect.
                    window.enable_gpu_repaint(commands.clone());
                }
                Ok(Self {
                    software,
                    window,
                    commands,
                    stats,
                })
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(anyhow!("the graphics device did not start in time")),
        }
    }

    pub fn submit(&self, frame: Frame) {
        let _ = self.commands.send(Command::Frame(frame));
    }

    pub fn set_refresh_hz(&self, hz: u32) {
        self.window.set_refresh_hz(hz);
    }

    pub fn refresh_hz(&self) -> u32 {
        self.window.refresh_hz()
    }

    pub fn cursor_available(&self) -> bool {
        self.window.cursor_available()
    }

    pub fn set_cursor(&self, cursor: Option<CursorOverlay>) {
        self.window.set_cursor(cursor);
    }

    pub fn place(&self, rect: Rect, visible: bool) {
        self.window.place(rect, visible);
    }

    pub fn clip_height(&self, height: Option<i32>) {
        self.window.clip_height(height);
    }

    pub fn hide(&self) {
        self.window.hide();
    }

    pub fn repaint(&self) {
        self.window.repaint();
    }

    pub fn take_stats(&self) -> Stats {
        std::mem::take(&mut *lock(&self.stats))
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        // Never waits: the owner may be the window's thread, which the
        // graphics system can message while the pipeline shuts down.
        self.window.hide();
        let _ = self.commands.send(Command::Stop);
    }
}

/// What travels through the decoder with each frame.
struct Meta {
    rtp_timestamp: u32,
    size: (u32, u32),
    first_packet: Instant,
    completed: Instant,
    decode_started: Instant,
}

struct Shown {
    picture: Picture<Meta>,
    window: (u32, u32),
}

struct Pipeline<'a> {
    window: &'a PictureWindow,
    on_event: &'a EventCallback,
    stats: &'a Mutex<Stats>,
    // Declared before the device so they are released first.
    last: Option<Shown>,
    decoder: Option<(Decoder<Meta>, (u32, u32))>,
    hardware: Option<(Output, Gpu)>,
    awaiting_keyframe: bool,
    failures: u32,
    /// Consecutive batches that exceeded the backlog limit.
    behind: u32,
}

fn run(
    window: &PictureWindow,
    commands: &mpsc::Receiver<Command>,
    on_event: &EventCallback,
    stats: &Mutex<Stats>,
    ready: &mpsc::SyncSender<Result<bool>>,
    allow_software: bool,
) {
    // SAFETY: this thread initializes COM and Media Foundation for itself and
    // balances both below, after every object created here is released.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if com.is_err() {
        let _ = ready.send(Err(anyhow!("COM could not be initialized ({com:?})")));
        return;
    }
    // SAFETY: as above.
    if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
        let _ = ready.send(Err(anyhow!("Media Foundation is unavailable: {error}")));
        // SAFETY: balances the successful initialization above.
        unsafe { CoUninitialize() };
        return;
    }
    match Pipeline::new(window, on_event, stats, allow_software) {
        Ok(mut pipeline) => {
            // Keep the GPU submission thread responsive. Several CPU decoders
            // and resamplers must not outrank the shared UI and input threads.
            if pipeline.hardware.is_some() {
                // SAFETY: adjusting this thread's own priority.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            }
            let _ = ready.send(Ok(pipeline.hardware.is_none()));
            if let Err(error) = pipeline.serve(commands)
                // A failure while the window disappears is the viewer closing.
                && !error.is::<WindowGone>()
                && window.client_size().is_some()
            {
                tracing::warn!(error = %format!("{error:#}"), "extended display presentation failed");
                on_event(Event::Failed(format!("{error:#}")));
            }
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    }
    // SAFETY: the pipeline and all its COM objects were dropped above.
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}

impl<'a> Pipeline<'a> {
    fn new(
        window: &'a PictureWindow,
        on_event: &'a EventCallback,
        stats: &'a Mutex<Stats>,
        allow_software: bool,
    ) -> Result<Self> {
        let size = window.client_size().ok_or(WindowGone)?;
        let hardware = (|| -> Result<_> {
            let gpu = Gpu::new()?;
            drop(Decoder::<Meta>::new(&gpu.manager, None)?);
            let output = Output::new(&gpu, window.handle(), size)?;
            Ok((output, gpu))
        })();
        let hardware = match hardware {
            Ok(gpu) => Some(gpu),
            Err(error) if allow_software => {
                // The independent windows share an answer and have no separate
                // page receiver. Reuse the native surface, timing and input path.
                drop(Decoder::<Meta>::software((640, 360)).context("software H.264 presenter startup failed")?);
                window.prepare_software_surface()?;
                tracing::warn!(%error, "using the software H.264 window presenter");
                None
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            window,
            on_event,
            stats,
            last: None,
            decoder: None,
            hardware,
            awaiting_keyframe: true,
            failures: 0,
            behind: 0,
        })
    }

    fn serve(&mut self, commands: &mpsc::Receiver<Command>) -> Result<()> {
        loop {
            let first = match commands.recv_timeout(IDLE) {
                Ok(command) => command,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
                Err(RecvTimeoutError::Timeout) => {
                    self.follow_window(false)?;
                    continue;
                }
            };
            // Repaints share the decoder's queue. A new picture in this batch
            // already satisfies the repaint, without presenting the old one first.
            let mut frames = Vec::new();
            let mut repaint = false;
            for command in std::iter::once(first).chain(commands.try_iter()) {
                match command {
                    Command::Frame(frame) => frames.push(frame),
                    Command::Stop => return Ok(()),
                    Command::Repaint => repaint = true,
                }
            }
            if repaint {
                self.window.take_gpu_repaint();
            }
            let presented = !frames.is_empty() && self.decode_and_show(frames)?;
            if repaint && !presented {
                self.follow_window(true)?;
            }
        }
    }

    fn decode_and_show(&mut self, mut frames: Vec<Frame>) -> Result<bool> {
        lock(self.stats).submitted += frames.len() as u64;
        // Only the newest picture is shown, and a keyframe depends on nothing
        // before it: start at the batch's last keyframe.
        if let Some(start) = frames.iter().rposition(|frame| frame.keyframe)
            && start > 0
        {
            lock(self.stats).dropped += start as u64;
            frames.drain(..start);
        }
        if frames.len() > MAX_BACKLOG {
            self.behind += 1;
        } else {
            self.behind = 0;
        }
        if self.behind >= MAX_BEHIND {
            tracing::warn!(
                waiting = frames.len(),
                "extended display decoding stays behind the stream"
            );
            lock(self.stats).dropped += frames.len() as u64;
            self.behind = 0;
            // The decoder stays: a keyframe resets it by itself.
            self.awaiting_keyframe = true;
            (self.on_event)(Event::KeyframeNeeded);
            return Ok(false);
        }
        let mut pictures = Vec::new();
        let mut newest: Option<Picture<Meta>> = None;
        for frame in frames {
            if self.awaiting_keyframe && !frame.keyframe {
                lock(self.stats).dropped += 1;
                continue;
            }
            let size = (frame.width, frame.height);
            if frame.keyframe && self.decoder.as_ref().is_none_or(|(_, decoding)| *decoding != size) {
                // A new picture size starts a new decoder; the last picture
                // shown belongs to the old one.
                self.last = None;
                self.decoder = None;
                let decoder = match &self.hardware {
                    Some((_, gpu)) => Decoder::new(&gpu.manager, Some(size))?,
                    None => Decoder::software(size).context("software H.264 decoder startup failed")?,
                };
                self.decoder = Some((decoder, size));
            }
            let Some((decoder, _)) = self.decoder.as_mut() else {
                bail!("a frame arrived without a decoder");
            };
            let meta = Meta {
                rtp_timestamp: frame.rtp_timestamp,
                size,
                first_packet: frame.first_packet,
                completed: frame.completed,
                decode_started: Instant::now(),
            };
            match decoder.decode(
                &frame.data,
                frame.rtp_timestamp,
                self.window.refresh_hz(),
                meta,
                &mut pictures,
            ) {
                Ok(()) => {
                    self.awaiting_keyframe = false;
                    let held = decoder.held() as u64;
                    let decoded = Instant::now();
                    for picture in pictures.drain(..) {
                        let started = picture.meta.decode_started;
                        // The replaced picture is released before the statistics are touched.
                        let superseded = newest.replace(picture).is_some();
                        let mut stats = lock(self.stats);
                        stats.decoded += 1;
                        stats.decode.add(started, decoded);
                        stats.superseded += u64::from(superseded);
                    }
                    let mut stats = lock(self.stats);
                    stats.decoder_held_max = stats.decoder_held_max.max(held);
                }
                Err(error) => {
                    self.failures += 1;
                    tracing::warn!(error = %format!("{error:#}"), failures = self.failures, "extended display frame could not be decoded");
                    if self.failures >= MAX_FAILURES {
                        return Err(error.context("the H.264 decoder keeps failing"));
                    }
                    pictures.clear();
                    newest = None;
                    self.restart();
                }
            }
        }
        if let Some(picture) = newest {
            self.show(picture)?;
            self.failures = 0;
            return Ok(true);
        }
        Ok(false)
    }

    /// Drops the decoder's state and asks for a keyframe to continue from.
    fn restart(&mut self) {
        self.decoder = None;
        self.awaiting_keyframe = true;
        (self.on_event)(Event::KeyframeNeeded);
    }

    fn present(
        hardware: &mut Option<(Output, Gpu)>,
        window: &PictureWindow,
        picture: &Picture<Meta>,
        size: (u32, u32),
    ) -> Result<()> {
        match (hardware, &picture.pixels) {
            (Some((output, gpu)), Pixels::Texture { texture, slice, .. }) => {
                output.present(gpu, texture, *slice, picture.meta.size, size, window.refresh_hz())
            }
            (None, Pixels::Memory { sample, layout }) => {
                window.publish(software::Bitmap::from_sample(sample, *layout, picture.meta.size, size)?)
            }
            _ => bail!("decoded picture does not match the presenter"),
        }
    }

    fn show(&mut self, picture: Picture<Meta>) -> Result<()> {
        let window = self.window.client_size().ok_or(WindowGone)?;
        let decoded = Instant::now();
        // A collapsed window is drawn into once it has a size again.
        let drawn = drawable(window);
        if drawn {
            Self::present(&mut self.hardware, self.window, &picture, window)?;
            let presented = Instant::now();
            let mut stats = lock(self.stats);
            stats.record_picture(picture.meta.size, window);
            stats.receive.add(picture.meta.first_packet, picture.meta.completed);
            stats.queue.add(picture.meta.completed, picture.meta.decode_started);
            stats.present.add(decoded, presented);
            stats.total.add(picture.meta.first_packet, presented);
            drop(stats);
            if self
                .last
                .as_ref()
                .is_none_or(|last| last.picture.meta.size != picture.meta.size || !drawable(last.window))
            {
                self.window.picture_size(picture.meta.size);
            }
        }
        (self.on_event)(Event::Presented {
            width: picture.meta.size.0,
            height: picture.meta.size.1,
            rtp_timestamp: picture.meta.rtp_timestamp,
        });
        self.last = Some(Shown {
            picture,
            window: if drawn { window } else { (0, 0) },
        });
        Ok(())
    }

    /// Keep the source sample alive for resize and same-size GPU surface
    /// loss. A replay is neither a new video frame nor an input-ready event.
    fn follow_window(&mut self, repaint: bool) -> Result<()> {
        let window = self.window.client_size().ok_or(WindowGone)?;
        if let Some(shown) = self.last.as_mut()
            && (repaint || shown.window != window)
            && drawable(window)
        {
            Self::present(&mut self.hardware, self.window, &shown.picture, window)?;
            shown.window = window;
            self.window.picture_size(shown.picture.meta.size);
        }
        Ok(())
    }
}

fn drawable(window: (u32, u32)) -> bool {
    window.0 >= MIN_WINDOW && window.1 >= MIN_WINDOW
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

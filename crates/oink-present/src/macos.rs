//! VideoToolbox decodes synchronously on one worker. The layer tree and
//! cursor are updated independently, including while the stream is still.

use crate::{
    CursorBitmap, CursorOverlay, Event, EventCallback, Frame, Rect, SampleClock, Stats, annex_b, cursor_origin, fit,
};
use anyhow::{Context, Result, anyhow, ensure};
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_BACKLOG: usize = 15;
const MAX_FAILURES: u32 = 5;
const EMPTY: Rect = Rect {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    viewport: Rect,
    video: Rect,
    cursor: Rect,
    visible: bool,
}

unsafe extern "C" {
    fn oink_present_create(parent: isize, initial: *mut Rect) -> *mut c_void;
    fn oink_present_close(surface: *mut c_void);
    fn oink_present_update(surface: *mut c_void, layout: Layout, pixels: *const u8, width: usize, height: usize);
    fn oink_present_supported() -> bool;
    fn oink_present_decoder(
        sps: *const u8,
        sps_len: usize,
        pps: *const u8,
        pps_len: usize,
        width: u32,
        height: u32,
        status: *mut i32,
    ) -> *mut c_void;
    fn oink_present_decoder_close(decoder: *mut c_void);
    fn oink_present_decode(decoder: *mut c_void, data: *const u8, length: usize, time: i64, duration: i64) -> i32;
    fn oink_present_enqueue(surface: *mut c_void, decoder: *mut c_void) -> i32;
    fn oink_present_status(surface: *mut c_void) -> i32;
}

struct Placement {
    area: Rect,
    visible: bool,
    clip: Option<i32>,
    picture: (u32, u32),
    cursor: Option<CursorOverlay>,
}

impl Placement {
    fn client(&self) -> (u32, u32) {
        (self.area.width.max(0) as u32, self.area.height.max(0) as u32)
    }

    fn layout(&self) -> Layout {
        let video = fit(self.picture, self.client());
        let mut viewport = self.area;
        viewport.height = self.clip.unwrap_or(viewport.height).clamp(0, viewport.height);
        let cursor = match &self.cursor {
            Some(cursor) if self.picture.0 > 0 && self.picture.1 > 0 => cursor_rect(cursor, video, self.picture),
            _ => EMPTY,
        };
        Layout {
            viewport,
            video,
            cursor,
            visible: self.visible,
        }
    }
}

fn valid_bitmap(bitmap: &CursorBitmap) -> bool {
    (1..=256).contains(&bitmap.width)
        && (1..=256).contains(&bitmap.height)
        && bitmap.hot_x < bitmap.width
        && bitmap.hot_y < bitmap.height
        && bitmap.bgra.len() == usize::from(bitmap.width) * usize::from(bitmap.height) * 4
}

fn cursor_rect(cursor: &CursorOverlay, video: Rect, picture: (u32, u32)) -> Rect {
    // As on Windows, scale both the bitmap and its hot spot with the picture.
    let scale = |length: u16, hot: u16, fitted: i32, source: u32| {
        let factor = f64::from(fitted) / f64::from(source);
        let pixels = (f64::from(length) * factor).round().clamp(1.0, 512.0);
        let offset = (f64::from(hot) * pixels / f64::from(length)).round().min(pixels - 1.0);
        (pixels as i32, offset as u16)
    };
    let bitmap = &cursor.bitmap;
    let (width, hot_x) = scale(bitmap.width, bitmap.hot_x, video.width, picture.0);
    let (height, hot_y) = scale(bitmap.height, bitmap.hot_y, video.height, picture.1);
    let (x, y) = cursor_origin(video, (cursor.x, cursor.y), (hot_x, hot_y));
    Rect { x, y, width, height }
}

pub(crate) struct PictureWindow {
    surface: NonNull<c_void>,
    placement: Mutex<Placement>,
    refresh_hz: AtomicU32,
}

// SAFETY: the retained surface is released on the main queue. Only the main
// thread touches AppKit and only the decoder thread touches the renderer.
unsafe impl Send for PictureWindow {}
// SAFETY: placement changes are serialized and copied before the native call
// returns. The surface coalesces them with backing-scale updates under its lock.
unsafe impl Sync for PictureWindow {}

impl PictureWindow {
    pub fn create(parent: isize) -> Result<Self> {
        let mut area = EMPTY;
        // SAFETY: the native side checks the thread and looks up the integer
        // among live windows. The output rectangle is writable for this call.
        let handle = unsafe { oink_present_create(parent, &mut area) };
        Ok(Self {
            surface: NonNull::new(handle).context("the viewer needs a live NSWindow on the main thread")?,
            placement: Mutex::new(Placement {
                area,
                visible: false,
                clip: None,
                picture: (0, 0),
                cursor: None,
            }),
            refresh_hz: AtomicU32::new(0),
        })
    }

    fn update(&self, change: impl FnOnce(&mut Placement)) -> (u32, u32) {
        let mut state = lock(&self.placement);
        let previous = state.layout();
        let old_shape = state.cursor.as_ref().map(|cursor| Arc::clone(&cursor.bitmap));
        change(&mut state);
        let layout = state.layout();
        let shape = state
            .cursor
            .as_ref()
            .map(|cursor| &cursor.bitmap)
            .filter(|new| old_shape.as_ref().is_none_or(|old| !Arc::ptr_eq(old, new)));
        if layout != previous || shape.is_some() {
            let (pixels, width, height) = shape.map_or((ptr::null(), 0, 0), |image| {
                (image.bgra.as_ptr(), usize::from(image.width), usize::from(image.height))
            });
            // SAFETY: the surface is live and the validated bitmap, if any,
            // is held by state until the native side has copied its pixels.
            unsafe { oink_present_update(self.surface.as_ptr(), layout, pixels, width, height) };
        }
        state.client()
    }
}

impl Drop for PictureWindow {
    fn drop(&mut self) {
        // SAFETY: transfers the sole retained reference to the main queue.
        unsafe { oink_present_close(self.surface.as_ptr()) };
    }
}

#[derive(Default)]
struct Inbox {
    frames: Vec<Frame>,
    lost: bool,
    stopped: bool,
    stats: Stats,
}

impl Inbox {
    fn push(&mut self, frame: Frame) {
        self.stats.submitted += 1;
        if frame.keyframe || self.frames.len() == MAX_BACKLOG {
            // A new keyframe supersedes all pending frames. Without one,
            // abandon a full queue and resume only from a fresh keyframe.
            self.stats.dropped += self.frames.len() as u64;
            self.frames.clear();
            self.lost = !frame.keyframe;
        }
        self.frames.push(frame);
    }
}

struct Shared {
    window: PictureWindow,
    inbox: Mutex<Inbox>,
    wake: Condvar,
}

pub(crate) struct Presenter(Arc<Shared>);

impl Presenter {
    pub fn start(window: PictureWindow, on_event: EventCallback) -> Result<Self> {
        // SAFETY: checks the calling thread and system hardware capability.
        let supported = unsafe { oink_present_supported() };
        ensure!(
            supported,
            "hardware H.264 presentation requires a worker thread and a supported decoder"
        );
        let shared = Arc::new(Shared {
            window,
            inbox: Mutex::default(),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("oink-present".into())
            .spawn(move || {
                let mut pipeline = Pipeline {
                    shared: &worker,
                    on_event,
                    decoder: None,
                    clock: SampleClock::default(),
                    failures: 0,
                };
                if let Err(error) = pipeline.run() {
                    lock(&worker.inbox).stopped = true;
                    (pipeline.on_event)(Event::Failed(format!("{error:#}")));
                }
            })
            .context("the presentation thread could not start")?;
        Ok(Self(shared))
    }

    pub fn submit(&self, frame: Frame) {
        let mut inbox = lock(&self.0.inbox);
        if !inbox.stopped {
            inbox.push(frame);
            self.0.wake.notify_one();
        }
    }

    pub fn set_refresh_hz(&self, hz: u32) {
        self.0.window.refresh_hz.store(hz, Ordering::Relaxed);
    }

    pub fn refresh_hz(&self) -> u32 {
        self.0.window.refresh_hz.load(Ordering::Relaxed)
    }

    pub fn cursor_available(&self) -> bool {
        true
    }

    pub fn set_cursor(&self, cursor: Option<CursorOverlay>) {
        self.0
            .window
            .update(|state| state.cursor = cursor.filter(|c| valid_bitmap(&c.bitmap)));
    }

    pub fn place(&self, rect: Rect, visible: bool) {
        self.0.window.update(|state| {
            let valid = rect.width > 0 && rect.height > 0;
            if valid {
                state.area = rect;
            }
            state.visible = valid && visible;
        });
    }

    pub fn clip_height(&self, height: Option<i32>) {
        self.0.window.update(|state| state.clip = height);
    }

    pub fn hide(&self) {
        self.0.window.update(|state| state.visible = false);
    }

    pub fn take_stats(&self) -> Stats {
        std::mem::take(&mut lock(&self.0.inbox).stats)
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.hide();
        lock(&self.0.inbox).stopped = true;
        self.0.wake.notify_one();
    }
}

struct Decoder {
    handle: NonNull<c_void>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    size: (u32, u32),
}

impl Decoder {
    fn new(sps: &[u8], pps: &[u8], size: (u32, u32)) -> Result<Self> {
        let mut status = 0;
        // SAFETY: CoreMedia copies both parameter sets into its format description.
        // The status pointer is writable and the returned session is thread-local.
        let handle = unsafe {
            oink_present_decoder(
                sps.as_ptr(),
                sps.len(),
                pps.as_ptr(),
                pps.len(),
                size.0,
                size.1,
                &mut status,
            )
        };
        Ok(Self {
            handle: NonNull::new(handle)
                .with_context(|| format!("VideoToolbox could not start the H.264 decoder ({status})"))?,
            sps: sps.to_vec(),
            pps: pps.to_vec(),
            size,
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the worker has finished all synchronous calls on this session.
        unsafe { oink_present_decoder_close(self.handle.as_ptr()) };
    }
}

struct Pipeline<'a> {
    shared: &'a Shared,
    on_event: EventCallback,
    decoder: Option<Decoder>,
    clock: SampleClock,
    failures: u32,
}

impl Pipeline<'_> {
    fn run(&mut self) -> Result<()> {
        loop {
            let (frames, lost) = {
                let mut inbox = self
                    .shared
                    .wake
                    .wait_timeout_while(lock(&self.shared.inbox), Duration::from_millis(250), |inbox| {
                        inbox.frames.is_empty() && !inbox.stopped
                    })
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
                if inbox.stopped {
                    return Ok(());
                }
                (std::mem::take(&mut inbox.frames), std::mem::take(&mut inbox.lost))
            };
            if lost {
                self.decoder = None;
                (self.on_event)(Event::KeyframeNeeded);
            }
            // An asynchronous renderer failure can arrive on a still desktop.
            if self.decoder.is_some() {
                // SAFETY: this worker is the only user of the retained renderer.
                match unsafe { oink_present_status(self.shared.window.surface.as_ptr()) } {
                    -1 => self.restart(anyhow!("the video renderer stopped displaying frames"))?,
                    1 => self.failures = 0,
                    _ => {} // The first sample is still pending.
                }
            }
            let count = frames.len();
            for (index, frame) in frames.into_iter().enumerate() {
                if !frame.keyframe && self.decoder.is_none() {
                    lock(&self.shared.inbox).stats.dropped += 1;
                    continue;
                }
                let start = Instant::now();
                if let Err(error) = self.decode(&frame) {
                    lock(&self.shared.inbox).stats.dropped += 1;
                    self.restart(error)?;
                    continue;
                }
                let decoded = Instant::now();
                {
                    let mut inbox = lock(&self.shared.inbox);
                    if inbox.stopped {
                        return Ok(());
                    }
                    inbox.stats.decoded += 1;
                    inbox.stats.decode.add(start, decoded);
                    if index + 1 < count {
                        inbox.stats.superseded += 1;
                        continue;
                    }
                }
                if let Err(error) = self.show(frame, start, decoded) {
                    lock(&self.shared.inbox).stats.superseded += 1;
                    self.restart(error)?;
                }
            }
        }
    }

    fn restart(&mut self, error: anyhow::Error) -> Result<()> {
        self.decoder = None;
        self.failures += 1;
        tracing::warn!(%error, failures = self.failures, "extended display frame could not be shown");
        if self.failures >= MAX_FAILURES {
            return Err(error.context("native H.264 presentation keeps failing"));
        }
        (self.on_event)(Event::KeyframeNeeded);
        Ok(())
    }

    fn decode(&mut self, frame: &Frame) -> Result<()> {
        let unit = annex_b::convert(&frame.data).context("invalid H.264 access unit")?;
        let size = (frame.width, frame.height);
        if frame.keyframe {
            let (sps, pps) = unit.sps.zip(unit.pps).context("missing H.264 parameter sets")?;
            if self
                .decoder
                .as_ref()
                .is_none_or(|d| d.sps != sps || d.pps != pps || d.size != size)
            {
                self.decoder = None;
                self.decoder = Some(Decoder::new(sps, pps, size)?);
            }
        }
        let decoder = self.decoder.as_ref().context("no H.264 decoder")?;
        ensure!(size == decoder.size, "the picture changed size without a keyframe");
        let hz = self.shared.window.refresh_hz.load(Ordering::Relaxed);
        let (time, duration) = self.clock.advance(frame.rtp_timestamp, hz);
        // SAFETY: the call and output callback complete before sample is dropped.
        let status = unsafe {
            oink_present_decode(
                decoder.handle.as_ptr(),
                unit.sample.as_ptr(),
                unit.sample.len(),
                time,
                duration,
            )
        };
        ensure!(status == 0, "VideoToolbox could not decode the picture ({status})");
        Ok(())
    }

    fn show(&mut self, frame: Frame, start: Instant, decoded: Instant) -> Result<()> {
        let window = &self.shared.window;
        let decoder = self.decoder.as_ref().context("missing decoded image")?;
        // SAFETY: both handles are live. The worker has just decoded the
        // picture and the renderer retains it independently of this session.
        let status = unsafe { oink_present_enqueue(window.surface.as_ptr(), decoder.handle.as_ptr()) };
        ensure!(status == 0, "the video renderer rejected a picture ({status})");
        let enqueued = Instant::now();
        let client = window.update(|state| {
            if state.picture != decoder.size {
                state.picture = decoder.size;
                state.cursor = None;
            }
        });
        {
            let mut inbox = lock(&self.shared.inbox);
            let stats = &mut inbox.stats;
            stats.record_picture(decoder.size, client);
            stats.receive.add(frame.first_packet, frame.completed);
            stats.queue.add(frame.completed, start);
            stats.present.add(decoded, enqueued);
            stats.total.add(frame.first_packet, enqueued);
        }
        (self.on_event)(Event::Presented {
            width: frame.width,
            height: frame.height,
            rtp_timestamp: frame.rtp_timestamp,
        });
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The C ABI for CGRect on 64-bit macOS is four consecutive doubles.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Points(f64, f64, f64, f64);

    unsafe extern "C" {
        fn oink_present_points(rect: Rect, parent_height: f64, scale: f64) -> Points;
        fn oink_present_pointer_area(clip: Points, video: Points, cursor: Points, visible: bool) -> Points;
    }

    #[test]
    fn remote_pointer_only_owns_the_visible_picture_while_the_cursor_is_in_view() {
        let clip = Points(20., 125., 640., 340.);
        let video = Points(0., -40., 640., 360.);
        let inside = Points(317., 120., 16., 24.);
        let empty = Points(0., 0., 0., 0.);
        // SAFETY: the helper only intersects and translates finite rectangles.
        unsafe {
            assert_eq!(
                oink_present_pointer_area(clip, video, inside, true),
                Points(20., 125., 640., 320.)
            );
            assert_eq!(oink_present_pointer_area(clip, video, inside, false), empty);
            for outside in [empty, Points(30., -30., 16., 24.), Points(20., 320., 8., 8.)] {
                assert_eq!(oink_present_pointer_area(clip, video, outside, true), empty);
            }
        }
    }

    #[test]
    fn placement_is_in_backing_pixels_and_clips_only_the_bottom() {
        let mut state = Placement {
            area: Rect {
                x: 40,
                y: 70,
                width: 1280,
                height: 800,
            },
            visible: true,
            clip: None,
            picture: (640, 360),
            cursor: Some(CursorOverlay {
                x: 32768,
                y: 32768,
                bitmap: Arc::new(CursorBitmap {
                    width: 16,
                    height: 24,
                    hot_x: 3,
                    hot_y: 4,
                    bgra: vec![255; 16 * 24 * 4].into(),
                }),
            }),
        };
        let full = state.layout();
        state.clip = Some(680);
        let clipped = state.layout();
        assert_eq!(full.video, clipped.video);
        assert_eq!(full.cursor, clipped.cursor);
        // SAFETY: pure coordinate conversion with finite positive scale.
        unsafe {
            assert_eq!(
                oink_present_points(full.viewport, 900., 1.),
                Points(40., 30., 1280., 800.)
            );
            assert_eq!(
                oink_present_points(full.viewport, 500., 2.),
                Points(20., 65., 640., 400.)
            );
            assert_eq!(
                oink_present_points(clipped.viewport, 500., 2.),
                Points(20., 125., 640., 340.)
            );
            assert_eq!(
                oink_present_points(clipped.video, 340., 2.),
                Points(0., -40., 640., 360.)
            );
            assert_eq!(
                oink_present_points(clipped.cursor, 340., 2.),
                Points(317., 120., 16., 24.)
            );
        }
        state.clip = Some(-1);
        assert_eq!(state.layout().viewport.height, 0);
        state.clip = Some(1000);
        assert_eq!(state.layout(), full);
    }

    #[test]
    fn a_backlog_never_grows_past_the_limit_and_a_keyframe_clears_the_gap() {
        let now = Instant::now();
        let frame = Frame {
            data: vec![],
            rtp_timestamp: 0,
            keyframe: false,
            width: 640,
            height: 360,
            first_packet: now,
            completed: now,
        };
        let mut inbox = Inbox::default();
        for _ in 0..=MAX_BACKLOG {
            inbox.push(frame.clone());
        }
        assert!(inbox.lost);
        assert_eq!(inbox.frames.len(), 1);
        assert_eq!(inbox.stats.dropped, MAX_BACKLOG as u64);
        inbox.push(Frame {
            keyframe: true,
            ..frame
        });
        assert!(!inbox.lost);
        assert_eq!(inbox.frames.len(), 1);
        assert!(inbox.frames[0].keyframe);
        assert_eq!(inbox.stats.submitted, inbox.stats.dropped + 1);
    }
}

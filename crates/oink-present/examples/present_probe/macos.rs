//! The main thread owns AppKit. Only the stream and the decoded frames
//! cross threads, as they do in the viewer.
use super::fixture::{FRAME, check, frames};
use anyhow::{Result, anyhow, ensure};
use oink_present::{CursorBitmap, CursorOverlay, Event, Frame, Presenter, Rect, Window};
use std::ffi::{CStr, c_char};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn oink_probe_open(width: *mut i32, height: *mut i32, hz: *mut u32) -> isize;
    fn oink_probe_close(parent: isize);
    fn oink_probe_pump(seconds: f64);
    fn oink_probe_mismatch(
        parent: isize,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        clip: i32,
        cursor: i32,
    ) -> *const c_char;
    fn oink_probe_detached(parent: isize) -> bool;
}

struct Host(isize);

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: the retained NSWindow is closed exactly once on its own thread.
        unsafe { oink_probe_close(self.0) };
    }
}

fn pump(time: Duration) {
    // SAFETY: the probe calls this only from the thread that opened the host.
    unsafe { oink_probe_pump(time.as_secs_f64()) };
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) -> Result<()> {
    let start = Instant::now();
    while !ready() {
        ensure!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        pump(Duration::from_millis(2));
    }
    Ok(())
}

impl Host {
    /// A zero clip means the entire picture should be hidden. Check the view
    /// hierarchy without capturing the desktop or synthesizing input.
    fn expect(&self, area: Rect, clip: i32, cursor: i32) -> Result<()> {
        let mut mismatch = "";
        wait_for("the presentation view", || {
            // SAFETY: this thread owns the live NSWindow. Any error is a static C string.
            unsafe {
                let error = oink_probe_mismatch(self.0, area.x, area.y, area.width, area.height, clip, cursor);
                if error.is_null() {
                    return true;
                }
                mismatch = CStr::from_ptr(error).to_str().unwrap_or("unknown layer error");
                false
            }
        })
        .map_err(|error| error.context(mismatch))
    }
}

struct Stream {
    presenter: Presenter,
    events: Arc<Mutex<Vec<Event>>>,
    timestamp: u32,
}

impl Stream {
    fn start(host: &Host) -> Result<Self> {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let window = Window::create(host.0)?;
        let starting = std::thread::spawn(move || {
            Presenter::start(window, Arc::new(move |event| sink.lock().unwrap().push(event)))
        });
        wait_for("the presenter to start", || starting.is_finished())?;
        let presenter = starting.join().map_err(|_| anyhow!("the pipeline start panicked"))??;
        ensure!(presenter.cursor_available(), "the cursor layer is unavailable");
        Ok(Self {
            presenter,
            events,
            timestamp: 0,
        })
    }

    fn submit(&mut self, data: &[u8], keyframe: bool) {
        let now = Instant::now();
        self.timestamp = self.timestamp.wrapping_add(1500);
        self.presenter.submit(Frame {
            data: data.to_vec(),
            rtp_timestamp: self.timestamp,
            keyframe,
            width: 640,
            height: 360,
            first_packet: now,
            completed: now,
        });
    }

    fn play(&mut self, name: &str, frames: &[Vec<u8>], seconds: u32) -> Result<()> {
        let start = Instant::now();
        let sent = seconds * 60;
        for index in 0..sent {
            let frame = index as usize % frames.len();
            self.submit(&frames[frame], frame == 0);
            pump((FRAME * (index + 1)).saturating_sub(start.elapsed()));
        }
        wait_for("the last picture", || {
            self.events.lock().unwrap().iter().any(|event| match event {
                Event::Presented { rtp_timestamp, .. } => *rtp_timestamp == self.timestamp,
                _ => true, // Report the actual decoder error below.
            })
        })?;
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        let stats = self.presenter.take_stats();
        let held = check(name, sent, u64::from(seconds), &stats, &events)?;
        ensure!(
            stats.submitted == u64::from(sent) && held == 0,
            "{name}: pending pictures"
        );
        Ok(())
    }

    fn expect_event(&self, expected: Event) -> Result<()> {
        wait_for("a decoder event", || !self.events.lock().unwrap().is_empty())?;
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        ensure!(events == [expected], "unexpected decoder events {events:?}");
        Ok(())
    }

    fn recovery(&mut self, frames: &[Vec<u8>]) -> Result<()> {
        // Pass a truncated slice through to VideoToolbox first. Some decoders
        // conceal damage. In that case truncate the NAL header too so that the
        // same recovery path is always exercised.
        self.submit(&frames[1][..6], false);
        wait_for("the truncated slice", || !self.events.lock().unwrap().is_empty())?;
        let concealed = matches!(self.events.lock().unwrap().as_slice(), [Event::Presented { .. }]);
        if concealed {
            println!("VideoToolbox concealed the truncated slice, testing a truncated NAL header");
            self.events.lock().unwrap().clear();
            self.submit(&frames[1][..4], false);
        }
        self.expect_event(Event::KeyframeNeeded)?;
        ensure!(
            self.presenter.take_stats().dropped == 1,
            "damaged frame was not counted"
        );

        // Do not queue the keyframe until the intervening delta has actually
        // been discarded. A batch starting at the newest keyframe hides bugs.
        self.submit(&frames[2], false);
        wait_for("discarding a delta before recovery", || {
            self.presenter.take_stats().dropped == 1
        })?;
        for (index, frame) in frames.iter().take(2).enumerate() {
            self.submit(frame, index == 0);
            self.expect_event(Event::Presented {
                width: 640,
                height: 360,
                rtp_timestamp: self.timestamp,
            })?;
        }
        let stats = self.presenter.take_stats();
        ensure!(
            (stats.decoded, stats.presented, stats.dropped) == (2, 2, 0),
            "recovery failed"
        );
        println!("truncated frame requested a keyframe, skipped a delta, then presented a keyframe and a delta");
        Ok(())
    }
}

/// A contrasting cross with the hot spot in its centre.
fn cursor(position: u16) -> CursorOverlay {
    let mut pixels = vec![0_u8; 24 * 24 * 4];
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if (10..14).contains(&(i % 24)) || (10..14).contains(&(i / 24)) {
            pixel.copy_from_slice(&[0xff, 0xfa, 0x00, 0xff]);
        }
    }
    CursorOverlay {
        x: position,
        y: position,
        bitmap: Arc::new(CursorBitmap {
            width: 24,
            height: 24,
            hot_x: 12,
            hot_y: 12,
            bgra: pixels.into(),
        }),
    }
}

pub(super) fn run() -> Result<()> {
    let (mut width, mut height, mut hz) = (0, 0, 0);
    // SAFETY: this is the main thread and the out-pointers are writable.
    let host = Host(unsafe { oink_probe_open(&mut width, &mut height, &mut hz) });
    ensure!(host.0 != 0, "the probe window could not be opened");
    let full = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let inset = Rect {
        x: width / 8,
        y: height / 12,
        width: width * 3 / 4,
        height: height * 3 / 4,
    };
    let received = frames(true)?;
    let mut stream = Stream::start(&host)?;
    stream.presenter.set_refresh_hz(hz);
    ensure!(
        stream.presenter.refresh_hz() == hz,
        "monitor refresh did not reach the presenter"
    );
    // A still desktop might send just one picture. As in the viewer, start
    // hidden, then reveal it without waiting for a second picture.
    let encoded = frames(false)?;
    stream.presenter.place(full, false);
    stream.submit(&encoded[0], true);
    stream.expect_event(Event::Presented {
        width: 640,
        height: 360,
        rtp_timestamp: stream.timestamp,
    })?;
    host.expect(full, 0, 0)?;
    stream.presenter.place(full, true);
    host.expect(full, height, 0)?;
    ensure!(stream.presenter.take_stats().presented == 1, "missing first picture");
    stream.play("as encoded", &encoded, 1)?;
    host.expect(full, height, 0)?;

    // Switching to the received SPS exercises format changes in one stream.
    stream.play("as received", &received, 2)?;
    stream.presenter.place(inset, true);
    stream.presenter.set_cursor(Some(cursor(32768)));
    host.expect(inset, inset.height, 2)?;
    stream.play("inset with cursor", &received, 2)?;

    let clip = inset.height * 3 / 4;
    stream.presenter.clip_height(Some(clip));
    stream.presenter.set_cursor(Some(cursor(16384)));
    host.expect(inset, clip, 1)?;
    stream.play("clipped", &received, 2)?;

    stream.presenter.hide();
    host.expect(inset, 0, 0)?;
    pump(Duration::from_millis(250));
    stream.presenter.set_cursor(None);
    stream.presenter.clip_height(None);
    stream.presenter.place(full, true);
    host.expect(full, height, 0)?;
    stream.play("restored", &received, 1)?;
    stream.recovery(&received)?;

    // Repeatedly answering requests with damaged keyframes must terminate
    // the stream instead of leaving a frozen picture indefinitely.
    for _ in 0..4 {
        stream.submit(&received[0][..4], true);
        stream.expect_event(Event::KeyframeNeeded)?;
    }
    stream.submit(&received[0][..4], true);
    wait_for("terminal decoder failure", || !stream.events.lock().unwrap().is_empty())?;
    ensure!(
        matches!(stream.events.lock().unwrap().as_slice(), [Event::Failed(_)]),
        "repeatedly damaged keyframes did not end presentation"
    );
    println!("repeated damaged keyframes ended presentation");

    drop(stream);
    wait_for("the presentation view to detach", || {
        // SAFETY: the host is still live on this thread.
        unsafe { oink_probe_detached(host.0) }
    })?;
    println!("placement, clip, cursor, hide, hit testing and teardown ok");
    Ok(())
}

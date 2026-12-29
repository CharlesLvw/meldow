//! The picture of a single window of another program. It leaves when it has
//! changed or when the viewer needs it again. A still window sends nothing.
use super::super::{
    duplication::Dpi,
    wgc::Capture,
    window::{UNAVAILABLE, frame, owned, window_still_exists},
};
use super::*;
use oink_foundation::window_share::WindowInfo;
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Direct3D11::D3D11_BOX,
        Dwm::{
            DWM_WINDOW_CORNER_PREFERENCE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND,
            DwmGetWindowAttribute, DwmSetWindowAttribute,
        },
    },
};

const WINDOW: &str = "the shared window";
/// New settings are noticed within this time.
const PACE: Duration = Duration::from_millis(10);
/// A resize is over by then. A size that still differs is the window's own.
const SETTLED: Duration = Duration::from_millis(500);

/// Windows 11 rounds the corners of a window, and they would be black in its
/// picture. Older systems know neither the corners nor the attribute.
struct SquareCorners {
    window: HWND,
    before: DWM_WINDOW_CORNER_PREFERENCE,
}

impl SquareCorners {
    fn of(window: HWND) -> Self {
        let mut before = DWMWCP_DEFAULT;
        // SAFETY: the attribute is this enumeration, the size of the output
        // buffer. Where it cannot be read, the default stays.
        let _ = unsafe {
            DwmGetWindowAttribute(
                window,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::from_mut(&mut before).cast(),
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            )
        };
        prefer_corners(window, DWMWCP_DONOTROUND);
        Self { window, before }
    }
}

impl Drop for SquareCorners {
    fn drop(&mut self) {
        prefer_corners(self.window, self.before);
    }
}

fn prefer_corners(window: HWND, preference: DWM_WINDOW_CORNER_PREFERENCE) {
    // SAFETY: the attribute is this enumeration, and the call copies it. A
    // window that has gone fails the call.
    let _ = unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&preference).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
}

/// H.264 takes even sides only. Leaving out an odd last row or column keeps
/// all other pixels as they are, scaling would blur them.
fn even((width, height): (u32, u32)) -> (u32, u32) {
    (width & !1, height & !1)
}

fn open(window: &WindowInfo) -> Result<(ID3D11Device, Capture)> {
    let hwnd = owned(window).context(UNAVAILABLE)?;
    let device = duplication::window_graphics(hwnd)?;
    let capture = Capture::open_window(&device, hwnd)?;
    Ok((device, capture))
}

struct Picture {
    texture: ID3D11Texture2D,
    /// The window's size, of which the texture has the even part.
    size: (u32, u32),
}

struct WindowWorker {
    window: WindowInfo,
    shared: Arc<Shared>,
    publisher: Publisher,
    capture: Option<Capture>,
    latest: Option<Picture>,
    /// The latest picture has not been encoded yet.
    fresh: bool,
    /// The sizes that `fits` compared last, and since when it has seen them.
    sizes: ((f64, f64), (f64, f64)),
    since: Instant,
    _corners: SquareCorners,
    _dpi: Dpi,
}

impl WindowWorker {
    fn new(shared: Arc<Shared>, window: WindowInfo, on_frame: FrameCallback) -> Result<Self> {
        let dpi = Dpi::enter()?;
        let corners = SquareCorners::of(owned(&window).context(UNAVAILABLE)?);
        let (device, capture) = open(&window)?;
        Ok(Self {
            window,
            publisher: Publisher::new(shared.clone(), on_frame, device, even(capture.size()), false),
            shared,
            capture: Some(capture),
            latest: None,
            fresh: false,
            sizes: Default::default(),
            since: Instant::now(),
            _corners: corners,
            _dpi: dpi,
        })
    }

    /// The next picture comes from a new capture, which begins with one.
    fn close(&mut self) {
        self.capture = None;
        self.latest = None;
    }

    /// Takes over the newest picture. False when there is none within `wait`.
    fn receive(&mut self, wait: Duration) -> Result<bool> {
        let capture = match &mut self.capture {
            Some(capture) => capture,
            None => {
                let (device, capture) = open(&self.window)?;
                self.publisher.pipeline = None;
                self.publisher.device = device;
                self.publisher.input = even(capture.size());
                self.capture.insert(capture)
            }
        };
        let Some((image, count)) = capture.next(wait)? else {
            ensure!(!capture.closed(), "the window can no longer be captured");
            return Ok(false);
        };
        let size = image.size()?;
        if size.0 < 2 || size.1 < 2 {
            return Ok(false);
        }
        if !image.is_whole()? {
            capture.make_room(size)?;
            self.latest = None;
            return Ok(false);
        }
        let input = even(size);
        if self.publisher.input != input {
            self.publisher.pipeline = None;
            self.publisher.input = input;
        }
        let device = &self.publisher.device;
        let texture = match self.latest.take() {
            Some(last) if even(last.size) == input => last.texture,
            _ => duplication::picture_texture(device, input)?,
        };
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: input.0,
            bottom: input.1,
            back: 1,
        };
        // SAFETY: both are BGRA textures of this device and have room for the
        // region. The copy is submitted before the image returns to its pool.
        unsafe {
            device.GetImmediateContext()?.CopySubresourceRegion(
                &texture,
                0,
                0,
                0,
                0,
                &image.texture()?,
                0,
                Some(&region),
            );
        }
        self.latest = Some(Picture { texture, size });
        self.fresh = true;
        count_picture(&mut lock(&self.shared.counters), count, self.publisher.encoder_late);
        Ok(true)
    }

    /// Whether the latest picture shows the window at the size that the viewer
    /// was told. The pictures of a resize come before that.
    fn fits(&mut self, told: WindowRect) -> bool {
        let Some(picture) = &self.latest else {
            return false;
        };
        let told = (told.width, told.height);
        let shown = (f64::from(picture.size.0), f64::from(picture.size.1));
        if self.sizes != (shown, told) {
            self.sizes = (shown, told);
            self.since = Instant::now();
        }
        // Windows enlarges a program that does not know the scale of its
        // monitor, and its pictures can have the size from before that.
        let has_own_scale = || {
            let now = owned(&self.window).and_then(frame);
            now.is_some_and(|now| (now.width, now.height) == told)
        };
        shown == told || (self.since.elapsed() >= SETTLED && has_own_scale())
    }

    fn run(&mut self) -> Result<()> {
        let mut poll = Instant::now();
        let mut due = poll;
        let mut unlocked = true;
        let mut waiting = PictureWait::default();
        while !self.shared.stopped.load(Ordering::Acquire) {
            let now = Instant::now();
            if now >= poll {
                // The agent notices by itself that the window has gone.
                if !window_still_exists(&self.window) {
                    return Ok(());
                }
                unlocked = duplication::desktop_state() == DesktopState::Unlocked;
                poll = now + DESKTOP_POLL;
            }
            let config = *lock(&self.shared.settings);
            let visible = unlocked && config.visible;
            if !unlocked {
                self.close();
            }
            if !visible {
                waiting = PictureWait::default();
                // Nothing is opened again for a window that cannot be sent.
                if self.capture.is_none() {
                    std::thread::sleep(Duration::from_millis(35));
                    continue;
                }
            }
            let force = self.shared.keyframe.load(Ordering::Acquire);
            let ready = visible && (force || self.fresh) && self.fits(config.geometry.rect);
            let wait = match (ready, force) {
                (true, true) => Duration::ZERO,
                (true, false) => due.saturating_duration_since(now).min(PACE),
                (false, _) => PACE,
            };
            match self.receive(wait) {
                Ok(true) => {
                    waiting = PictureWait::default();
                    continue;
                }
                Ok(false) => {}
                Err(error) => {
                    self.close();
                    if !window_still_exists(&self.window) {
                        return Ok(());
                    }
                    if visible {
                        waiting.retry(Instant::now(), WINDOW).context(error)?;
                    }
                    std::thread::sleep(Duration::from_millis(70));
                    continue;
                }
            }
            let Some(picture) = &self.latest else {
                if visible && waiting.retry(Instant::now(), WINDOW)? {
                    self.close();
                }
                continue;
            };
            let started = Instant::now();
            if !ready || (!force && started < due) {
                continue;
            }
            let encoded = self
                .publisher
                .encode(config, Some(&picture.texture), None, !self.fresh)?;
            self.fresh = false;
            due = next_due(due, started, encoded.interval);
            // The desktop can be locked while the encoder works.
            if !duplication::receiving_input().unwrap_or(false)
                || (encoded.elapsed >= DESKTOP_POLL && duplication::desktop_state() != DesktopState::Unlocked)
            {
                self.shared.keyframe.store(true, Ordering::Release);
                poll = started;
                continue;
            }
            self.publisher.publish(config, encoded, false);
        }
        Ok(())
    }
}

fn settings(geometry: WindowGeometry) -> Config {
    Config {
        geometry,
        fps: 60,
        percent: 100,
        embedded: false,
        visible: true,
    }
}

/// Capture one application window without its shadow or the system cursor. The
/// pictures end without an error when the window closes.
pub fn start_window(
    window: &WindowInfo,
    geometry: WindowGeometry,
    on_frame: FrameCallback,
    on_error: ErrorCallback,
) -> Result<CaptureSession> {
    ensure!(
        window.valid() && geometry.rect == window.rect,
        "invalid window capture request"
    );
    let config = settings(geometry);
    let window = window.clone();
    let open = move |shared: Arc<Shared>| -> Result<WindowWorker> {
        let mut worker = WindowWorker::new(shared, window, on_frame)?;
        worker.publisher.prepare(config)?;
        Ok(worker)
    };
    start("window", config, on_error, open, WindowWorker::run)
}

#[cfg(test)]
mod tests {
    use super::super::super::{
        test_window::{TestWindow, desktop, note},
        wgc::captures_menus,
        window::{normal_frame, resize_window, wait, window_geometry, window_info},
    };
    use super::*;
    use anyhow::bail;
    use windows::{
        Graphics::Capture::GraphicsCaptureSession,
        Win32::{
            Foundation::REGDB_E_CLASSNOTREG,
            Graphics::{
                Direct3D11::{
                    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
                    D3D11_USAGE_STAGING,
                },
                Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
            },
        },
    };

    const LIMIT: Duration = Duration::from_secs(10);
    // As much red as blue: GDI and a texture store them in opposite order.
    const GREEN: u32 = 0x10a010;
    const PURPLE: u32 = 0xa010a0;

    fn can_capture(test: &str) -> bool {
        if !desktop(test) {
            return false;
        }
        let supported = GraphicsCaptureSession::IsSupported();
        if !matches!(supported, Ok(true)) {
            note(&format!("SKIP: {test}: no graphics capture here: {supported:?}"));
            return false;
        }
        true
    }

    /// What is known of the window once it stands on the screen.
    fn shown(test: &TestWindow) -> WindowInfo {
        let _dpi = Dpi::enter().expect("physical pixels");
        normal_frame(test.hwnd()).expect("a window on the screen");
        window_info(&test.info()).expect("a live window")
    }

    /// One pixel of the latest picture, without its alpha.
    fn pixel(worker: &WindowWorker, x: u32, y: u32) -> Result<u32> {
        let picture = worker.latest.as_ref().context("no picture")?;
        let device = &worker.publisher.device;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let region = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + 1,
            bottom: y + 1,
            back: 1,
        };
        let mut copy = None;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures belong to this device, and the pixel lies in
        // the picture. The four bytes are read while they are mapped.
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut copy))?;
            let copy = copy.context("missing staging texture")?;
            let context = device.GetImmediateContext()?;
            context.CopySubresourceRegion(&copy, 0, 0, 0, 0, &picture.texture, 0, Some(&region));
            context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let value = mapped.pData.cast::<u32>().read();
            context.Unmap(&copy, 0);
            Ok(value & 0xffffff)
        }
    }

    /// Until a picture has the size of the window and its colour in the middle
    /// and near the lower right corner.
    fn receive_until(worker: &mut WindowWorker, window: WindowRect, colour: u32) -> Result<()> {
        let started = Instant::now();
        let mut last = String::from("none");
        while started.elapsed() < LIMIT {
            if !worker.receive(PACE)? {
                continue;
            }
            let (width, height) = worker.latest.as_ref().context("no picture")?.size;
            let middle = pixel(worker, width / 2, height / 2)?;
            let corner = pixel(worker, width - 12, height - 12)?;
            if (f64::from(width), f64::from(height), middle, corner) == (window.width, window.height, colour, colour) {
                return Ok(());
            }
            last = format!("{width}x{height}, {middle:#x} and {corner:#x}");
        }
        bail!("no picture of {window:?} in {colour:#x}, the last one: {last}")
    }

    #[test]
    fn the_texture_shows_the_window_and_grows_with_it() -> Result<()> {
        const NAME: &str = "the texture of a window";
        if !can_capture(NAME) {
            return Ok(());
        }
        let _media = Media::start()?;
        let test = TestWindow::open(200, 160, 360, 240);
        let window = shown(&test);
        let geometry = window_geometry(&window, 1).context("no geometry")?;
        let shared = Arc::new(Shared::new(settings(geometry)));
        let mut worker = WindowWorker::new(shared, window.clone(), Arc::new(|_| {}))?;
        test.paint(GREEN);
        receive_until(&mut worker, window.rect, GREEN)?;
        assert!(worker.fits(window.rect));

        assert!(resize_window(
            &window,
            window.rect.width + 61.,
            window.rect.height + 41.
        ));
        let larger = window_info(&window).context("the window is gone")?.rect;
        test.paint(PURPLE);
        receive_until(&mut worker, larger, PURPLE)?;
        // The viewer still expects the old size.
        assert!(!worker.fits(window.rect) && worker.fits(larger));
        note(&format!("RAN: {NAME}"));
        Ok(())
    }

    #[test]
    fn a_window_leaves_in_a_known_size_only_and_not_while_it_is_hidden() -> Result<()> {
        const NAME: &str = "the video of a window";
        if !can_capture(NAME) {
            return Ok(());
        }
        let mut test = TestWindow::open(200, 160, 360, 240);
        let window = shown(&test);
        let geometry = |revision| {
            let now = window_info(&window).context("the window is gone")?;
            window_geometry(&now, revision).context("no geometry")
        };
        let (send, frames) = mpsc::channel();
        let (report, errors) = mpsc::channel();
        let started = start_window(
            &window,
            geometry(1)?,
            Arc::new(move |frame| {
                let _ = send.send(frame);
            }),
            Arc::new(move |error| {
                let _ = report.send(error);
            }),
        );
        let session = match started {
            Err(error)
                if error
                    .downcast_ref::<windows::core::Error>()
                    .is_some_and(|e| e.code() == REGDB_E_CLASSNOTREG) =>
            {
                note(&format!("SKIP: {NAME}: {error:#}"));
                return Ok(());
            }
            other => other?,
        };
        // The first picture with this geometry has to be a keyframe.
        let keyframe = |wanted: WindowGeometry| -> Result<()> {
            loop {
                let frame: EncodedFrame = frames
                    .recv_timeout(LIMIT)
                    .with_context(|| format!("no picture for {wanted:?}: {:?}", errors.try_recv()))?;
                if frame.geometry == wanted {
                    ensure!(encoder::sps_level(&frame.data).is_some(), "not a keyframe: {wanted:?}");
                    return Ok(());
                }
            }
        };
        // Another colour, until its picture has reached the worker.
        let repaint = |colour| {
            let before = session.counters().screen_frames;
            test.paint(colour);
            wait(500, || session.counters().screen_frames > before)
        };
        let nothing_leaves = || -> Result<()> {
            for colour in [GREEN, PURPLE, GREEN] {
                ensure!(repaint(colour), "no picture arrived: {:?}", errors.try_recv());
            }
            // These were still on their way.
            while frames.try_recv().is_ok() {}
            for colour in [PURPLE, GREEN, PURPLE] {
                ensure!(repaint(colour), "no picture arrived: {:?}", errors.try_recv());
            }
            let left = frames.try_recv().ok().map(|frame| frame.geometry);
            ensure!(left.is_none(), "a picture left with {left:?}");
            Ok(())
        };

        keyframe(geometry(1)?)?;
        assert!(resize_window(
            &window,
            window.rect.width + 60.,
            window.rect.height + 40.
        ));
        nothing_leaves().context("in a size that the viewer does not know")?;
        session.resize(geometry(2)?)?;
        keyframe(geometry(2)?)?;
        // Only the revision is new.
        session.resize(geometry(3)?)?;
        keyframe(geometry(3)?)?;

        session.set_window_visible(false);
        nothing_leaves().context("while the window was hidden")?;
        session.set_window_visible(true);
        keyframe(geometry(3)?)?;

        // A window that grows and then stands still must not have to wait for
        // its next change. The time shows how the larger picture came.
        assert!(resize_window(
            &window,
            window.rect.width + 120.,
            window.rect.height + 80.
        ));
        let grown = Instant::now();
        session.resize(geometry(4)?)?;
        keyframe(geometry(4)?)?;
        let grown = grown.elapsed();

        test.close();
        lock(&session.done)
            .recv_timeout(LIMIT)
            .context("the capture outlives its window")?;
        assert_eq!(errors.try_recv().ok(), None);
        note(&format!(
            "RAN: {NAME}: {} ms for a larger size, menus {}",
            grown.as_millis(),
            captures_menus()
        ));
        Ok(())
    }
}

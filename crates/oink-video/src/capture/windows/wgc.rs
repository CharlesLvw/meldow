//! Exclude the system pointer at capture time. Desktop Duplication can
//! deliver pixels that already contain it, even on an indirect display
//! configured for a hardware cursor. Only the leased monitor, a window that the
//! person shares and the monitor on which that window stands are eligible.
use anyhow::{Result, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    time::Duration,
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureAccess, GraphicsCaptureAccessKind,
            GraphicsCaptureItem, GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus,
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{Error, Interface, factory},
};

const BUFFERS: i32 = 2;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

fn interop() -> Result<IGraphicsCaptureItemInterop> {
    ensure!(GraphicsCaptureSession::IsSupported()?, "graphics capture unavailable");
    Ok(factory::<GraphicsCaptureItem, _>()?)
}

/// A window on its way to the taskbar can report an empty or a negative size.
fn pixels(size: SizeInt32) -> (u32, u32) {
    (size.Width.max(0) as u32, size.Height.max(0) as u32)
}

pub(super) struct Capture {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    ready: Receiver<()>,
    closed: Arc<AtomicBool>,
    arrived_token: i64,
    closed_token: i64,
    device: IDirect3DDevice,
    size: SizeInt32,
    /// Its pictures can have another size than `size`, those of a monitor not.
    window: bool,
    marked: bool,
}

impl Capture {
    pub(super) fn open(device: &ID3D11Device, monitor: HMONITOR, width: u32, height: u32) -> Result<Self> {
        let factory = interop()?;
        // SAFETY: the caller verified the monitor, against the lease or by the
        // place of the shared window. No picker, nearest monitor or
        // desktop-wide capture is involved.
        let item: GraphicsCaptureItem = unsafe { factory.CreateForMonitor(monitor)? };
        let size = SizeInt32 {
            Width: width.try_into()?,
            Height: height.try_into()?,
        };
        ensure!(item.Size()? == size, "unexpected graphics capture size");
        Self::start(device, item, size, false)
    }

    /// The window can change its size at any time, see [`Self::make_room`].
    pub(super) fn open_window(device: &ID3D11Device, window: HWND) -> Result<Self> {
        let factory = interop()?;
        // SAFETY: a window that has gone by now fails the call.
        let item: GraphicsCaptureItem = unsafe { factory.CreateForWindow(window)? };
        let size = item.Size()?;
        // The session accepts the wish for no line in any case, so only this answer tells. Windows 10
        // does not know the question.
        let access = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless);
        let access = access.and_then(|request| request.join());
        let mut capture = Self::start(device, item, size, true)?;
        capture.marked = access.ok() != Some(AppCapabilityAccessStatus::Allowed);
        Ok(capture)
    }

    fn start(device: &ID3D11Device, item: GraphicsCaptureItem, size: SizeInt32, window: bool) -> Result<Self> {
        let dxgi = device.cast::<IDXGIDevice>()?;
        // SAFETY: the DXGI device belongs to the adapter selected for this output.
        let direct: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&direct, FORMAT, BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        ensure!(
            !session.IsCursorCaptureEnabled()?,
            "could not exclude the system pointer"
        );
        // On newer Windows, let the capture worker pace displays faster than 60 Hz.
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 0 });
        let _ = session.SetIsBorderRequired(false);

        // Coalesce wakes, never queue pictures on a callback thread or block
        // it on the encoder. Neither callback retains its event source.
        let (send, ready) = mpsc::sync_channel(1);
        let closed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed);
        let closed_token = item.Closed(&TypedEventHandler::new(move |_, _| {
            flag.store(true, Ordering::Release);
            Ok(())
        }))?;
        let arrived_token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = send.try_send(());
            Ok(())
        }))?;
        let capture = Self {
            item,
            pool,
            session,
            ready,
            closed,
            arrived_token,
            closed_token,
            device: direct,
            size,
            window,
            marked: false,
        };
        capture.session.StartCapture()?;
        Ok(capture)
    }

    pub(super) fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Whether Windows draws a line along the edge of the captured window. Its own pictures do not
    /// have it, those of its monitor do.
    pub(super) fn marked(&self) -> bool {
        self.marked
    }

    /// The largest picture there is room for. At first that is the window.
    pub(super) fn size(&self) -> (u32, u32) {
        pixels(self.size)
    }

    /// For a window that has grown to this size. Pictures from before that can
    /// still follow, see [`Frame::is_whole`].
    pub(super) fn make_room(&mut self, (width, height): (u32, u32)) -> Result<()> {
        let room = SizeInt32 {
            Width: self.size.Width.max(width.try_into()?),
            Height: self.size.Height.max(height.try_into()?),
        };
        if room != self.size {
            self.pool.Recreate(&self.device, FORMAT, BUFFERS, room)?;
            self.size = room;
        }
        Ok(())
    }

    pub(super) fn next(&self, timeout: Duration) -> Result<Option<(Frame, u32)>> {
        match self.ready.recv_timeout(timeout) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        // Discard superseded pictures when the encoder fell behind. An
        // already drained notification can legitimately yield no frame.
        let mut latest = None;
        for count in 1..=BUFFERS {
            let frame = match self.pool.TryGetNextFrame() {
                Ok(frame) => Frame(frame),
                // windows-rs represents a successful null COM output this way.
                Err(error) if error == Error::empty() => break,
                Err(error) => return Err(error.into()),
            };
            ensure!(
                self.window || frame.0.ContentSize()? == self.size,
                "the extended display changed size"
            );
            latest = Some((frame, count as u32));
        }
        Ok(latest)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

pub(super) struct Frame(Direct3D11CaptureFrame);

impl Frame {
    /// The size of the monitor or the window. What the texture has beyond it
    /// is undefined.
    pub(super) fn size(&self) -> Result<(u32, u32)> {
        Ok(pixels(self.0.ContentSize()?))
    }

    /// False when the window is larger than the texture. To copy from beyond
    /// its border costs the graphics device, and that ends the whole process.
    pub(super) fn is_whole(&self) -> Result<bool> {
        let picture = self.0.ContentSize()?;
        let texture = self.0.Surface()?.Description()?;
        Ok(picture.Width <= texture.Width && picture.Height <= texture.Height)
    }

    pub(super) fn texture(&self) -> Result<ID3D11Texture2D> {
        let access = self.0.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?;
        // SAFETY: the surface is from our BGRA frame pool. The caller copies
        // the texture on that device before returning this frame to the pool.
        Ok(unsafe { access.GetInterface()? })
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

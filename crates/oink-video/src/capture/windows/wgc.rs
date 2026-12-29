//! Exclude the system pointer at capture time. Desktop Duplication can
//! deliver pixels that already contain it, even on an indirect display
//! configured for a hardware cursor. Only the leased monitor is eligible.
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
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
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

pub(super) struct Capture {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    ready: Receiver<()>,
    closed: Arc<AtomicBool>,
    arrived_token: i64,
    closed_token: i64,
    size: SizeInt32,
}

impl Capture {
    pub(super) fn open(device: &ID3D11Device, monitor: HMONITOR, width: u32, height: u32) -> Result<Self> {
        ensure!(GraphicsCaptureSession::IsSupported()?, "graphics capture unavailable");
        let factory: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
        // SAFETY: the caller verified the non-primary monitor against the lease.
        // No picker, nearest monitor or desktop-wide capture is involved.
        let item: GraphicsCaptureItem = unsafe { factory.CreateForMonitor(monitor)? };
        let size = SizeInt32 {
            Width: width.try_into()?,
            Height: height.try_into()?,
        };
        ensure!(item.Size()? == size, "unexpected graphics capture size");
        let dxgi = device.cast::<IDXGIDevice>()?;
        // SAFETY: the DXGI device belongs to the adapter selected for this output.
        let direct: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &direct,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            BUFFERS,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        ensure!(
            !session.IsCursorCaptureEnabled()?,
            "could not exclude the system pointer"
        );
        // On newer Windows, let the capture worker pace displays faster than 60 Hz.
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 0 });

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
            size,
        };
        capture.session.StartCapture()?;
        Ok(capture)
    }

    pub(super) fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(super) fn next(&self, timeout_ms: u32) -> Result<Option<(Frame, u32)>> {
        match self.ready.recv_timeout(Duration::from_millis(timeout_ms.into())) {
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
            ensure!(frame.0.ContentSize()? == self.size, "the extended display changed size");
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

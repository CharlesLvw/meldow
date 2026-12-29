//! Capture exactly one already verified, leased monitor. Both capture
//! APIs are tied to the same verified output. Never fall back
//! to capturing a primary display, the whole desktop, or a different desktop.
use super::{ACTIVE, Binding, target, wgc};
use anyhow::{Context, Result, bail, ensure};
use oink_vdisplay::topology::Target;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
                ID3D11Texture2D,
            },
            Dxgi::{
                Common::{
                    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
                    DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
                DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1, IDXGIOutput5,
                IDXGIOutputDuplication,
            },
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow},
        },
        System::{
            RemoteDesktop::{
                WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK, WTSActive, WTSFreeMemory, WTSINFOEXW,
                WTSQuerySessionInformationW, WTSSessionInfoEx,
            },
            StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_IO, UOI_NAME},
            Threading::GetCurrentThreadId,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::MONITORINFOF_PRIMARY,
        },
    },
    core::{BOOL, Interface, PWSTR},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopState {
    Unlocked,
    Locked,
    Secure,
}

/// The server can lock or disconnect a session without destroying the
/// application's windows. Treat an unknown session as locked. No user or
/// machine information from the query is retained.
fn unlocked_session() -> bool {
    let mut buffer = PWSTR::null();
    let mut bytes = 0;
    // SAFETY: query just this session, with two live output parameters.
    // The result is an owned WTS allocation. Only access level 1 after
    // validating its size and tag, then release it exactly once.
    unsafe {
        if WTSQuerySessionInformationW(None, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes).is_err()
            || buffer.is_null()
        {
            return false;
        }
        let unlocked = if bytes as usize >= size_of::<WTSINFOEXW>() {
            let info = &*buffer.0.cast::<WTSINFOEXW>();
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionState == WTSActive
                && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_UNLOCK
        } else {
            false
        };
        WTSFreeMemory(buffer.0.cast());
        unlocked
    }
}

/// Check only the worker's borrowed desktop. In particular, never open or
/// switch to the desktop on which a UAC prompt or the lock screen is running.
pub(super) fn receiving_input() -> windows::core::Result<bool> {
    let mut name = [0u16; 32];
    let mut input = BOOL::default();
    // SAFETY: GetThreadDesktop returns a borrowed handle belonging to this
    // thread. The buffers and their byte counts match the requested fields.
    unsafe {
        let desktop = HANDLE(GetThreadDesktop(GetCurrentThreadId())?.0);
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        )?;
        GetUserObjectInformationW(
            desktop,
            UOI_IO,
            Some(std::ptr::from_mut(&mut input).cast()),
            size_of_val(&input) as u32,
            None,
        )?;
    }
    Ok(input.as_bool() && same_name(&name, "Default"))
}

pub(super) fn desktop_state() -> DesktopState {
    if !unlocked_session() {
        return DesktopState::Locked;
    }
    match receiving_input() {
        Ok(true) => DesktopState::Unlocked,
        Ok(false) => DesktopState::Secure,
        Err(_) => DesktopState::Locked,
    }
}

fn same_name(wide: &[u16], expected: &str) -> bool {
    !expected.is_empty()
        && expected.is_ascii()
        && wide.get(expected.len()) == Some(&0)
        && wide
            .iter()
            .zip(expected.bytes())
            .all(|(&unit, byte)| u8::try_from(unit).is_ok_and(|c| c.eq_ignore_ascii_case(&byte)))
}

pub(super) struct Dpi(DPI_AWARENESS_CONTEXT);

impl Dpi {
    pub(super) fn enter() -> Result<Self> {
        // SAFETY: a predefined context for this thread only. A return value
        // of -1 is the valid DPI-unaware context, only NULL means failure.
        let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        ensure!(!previous.0.is_null(), "physical desktop coordinates unavailable");
        Ok(Self(previous))
    }
}

impl Drop for Dpi {
    fn drop(&mut self) {
        // SAFETY: the old context is restored on the same worker.
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

fn matches_rect(bounds: RECT, expected: &Target) -> bool {
    bounds.left == expected.x
        && bounds.top == expected.y
        && bounds
            .right
            .checked_sub(bounds.left)
            .and_then(|v| u32::try_from(v).ok())
            == Some(expected.width)
        && bounds
            .bottom
            .checked_sub(bounds.top)
            .and_then(|v| u32::try_from(v).ok())
            == Some(expected.height)
}

fn matches_monitor(output: &DXGI_OUTPUT_DESC, expected: &Target) -> bool {
    let mut monitor = MONITORINFOEXW::default();
    monitor.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: the monitor handle comes from DXGI. Its disappearance fails
    // this query. The embedded MONITORINFO heads a full MONITORINFOEXW.
    let ok = unsafe { GetMonitorInfoW(output.Monitor, &mut monitor.monitorInfo) };
    ok.as_bool()
        && monitor.monitorInfo.dwFlags & MONITORINFOF_PRIMARY == 0
        && matches_rect(monitor.monitorInfo.rcMonitor, expected)
        && same_name(&monitor.szDevice, &expected.gdi_name)
}

fn find_output(expected: &Target) -> Result<(IDXGIAdapter1, IDXGIOutput, DXGI_OUTPUT_DESC)> {
    // An indirect monitor can be exposed by a rendering adapter different
    // from the CCD source's adapter. Match its exact GDI name and area.
    // SAFETY: the factory owns the enumeration and COM results live until
    // the caller releases them. End-of-list does not select another screen.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for i in 0.. {
            let adapter = match factory.EnumAdapters1(i) {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            for j in 0.. {
                let output = match adapter.EnumOutputs(j) {
                    Ok(output) => output,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                let desc = output.GetDesc()?;
                if desc.AttachedToDesktop.as_bool()
                    && same_name(&desc.DeviceName, &expected.gdi_name)
                    && matches_rect(desc.DesktopCoordinates, expected)
                    && matches_monitor(&desc, expected)
                {
                    return Ok((adapter, output, desc));
                }
            }
        }
    }
    bail!("the extended display has no matching DXGI output")
}

fn graphics(adapter: &IDXGIAdapter1, flags: D3D11_CREATE_DEVICE_FLAG) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    // SAFETY: explicit adapter requires UNKNOWN. The outputs live through
    // device creation. Media Foundation may access the context concurrently.
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.context("missing D3D11 device")?;
        let context = context.context("missing D3D11 context")?;
        let protection = context.cast::<ID3D11Multithread>()?;
        let _ = protection.SetMultithreadProtected(true);
        ensure!(
            protection.GetMultithreadProtected().as_bool(),
            "D3D11 context is not protected"
        );
        Ok((device, context))
    }
}

/// With colour conversion on the graphics card where the adapter has that.
fn capture_graphics(adapter: &IDXGIAdapter1) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    graphics(
        adapter,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    )
    .or_else(|_| graphics(adapter, D3D11_CREATE_DEVICE_BGRA_SUPPORT))
}

/// The device for a single window: on the adapter that shows its monitor,
/// otherwise on the first one.
pub(super) fn window_graphics(window: HWND) -> Result<ID3D11Device> {
    // SAFETY: the factory owns the enumeration. The end of a list or an
    // adapter without outputs only ends the search.
    let adapter = unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let shows = |adapter: &IDXGIAdapter1| {
            (0..)
                .map_while(|i| adapter.EnumOutputs(i).ok())
                .any(|output| output.GetDesc().is_ok_and(|desc| desc.Monitor == monitor))
        };
        let shown = (0..).map_while(|i| factory.EnumAdapters1(i).ok()).find(shows);
        match shown {
            Some(adapter) => adapter,
            None => factory.EnumAdapters1(0)?,
        }
    };
    Ok(capture_graphics(&adapter)?.0)
}

/// A texture for the last picture. The caller fills it before its first use.
pub(super) fn picture_texture(device: &ID3D11Device, (width, height): (u32, u32)) -> Result<ID3D11Texture2D> {
    let texture = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
        ..Default::default()
    };
    let mut picture = None;
    // SAFETY: one texture with no initial data and a live out parameter.
    unsafe { device.CreateTexture2D(&texture, None, Some(&mut picture))? };
    picture.context("missing capture texture")
}

enum Frames {
    CursorFree(wgc::Capture),
    Duplication(IDXGIOutputDuplication),
}

pub(super) struct Desktop {
    // A cached frame must not prolong the lifetime of the display. The
    // watchdog can also revoke the lease independently of its Rust owner.
    binding: Weak<Binding>,
    cancelled: Arc<AtomicBool>,
    frames: Frames,
    output: DXGI_OUTPUT_DESC,
    source: Target,
    picture: ID3D11Texture2D,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    have_picture: bool,
    separate_pointer: bool,
}

impl Desktop {
    pub(super) fn open(display: u32, first_frame_timeout: bool) -> Result<Self> {
        let _dpi = Dpi::enter()?;
        ensure!(
            desktop_state() == DesktopState::Unlocked,
            "interactive desktop unavailable"
        );
        let binding = ACTIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let cancelled = binding
            .upgrade()
            .filter(|current| current.id == display)
            .context("the extended display is no longer active")?
            .lease
            .cancelled();
        let source = target(display)?;
        let (adapter, output, desc) = find_output(&source)?;
        let (device, context) = capture_graphics(&adapter)?;
        let verify = || -> Result<()> {
            ensure!(
                target(display)? == source && matches_monitor(&desc, &source) && receiving_input()?,
                "the extended display changed while binding capture"
            );
            Ok(())
        };
        verify()?;
        let cursor_free = if first_frame_timeout {
            Err(anyhow::anyhow!("no first frame from graphics capture"))
        } else {
            wgc::Capture::open(&device, desc.Monitor, source.width, source.height)
        };
        let frames = match cursor_free {
            Ok(capture) => {
                tracing::info!("capturing the extended display without the system pointer");
                Frames::CursorFree(capture)
            }
            Err(error) => {
                // Keep the original path for drivers without graphics capture.
                // Never retry a permission denial through another capture API.
                if error
                    .downcast_ref::<windows::core::Error>()
                    .is_some_and(|e| e.code() == windows::Win32::Foundation::E_ACCESSDENIED)
                {
                    return Err(error);
                }
                tracing::warn!(%error, "using desktop duplication; the driver may include the system pointer");
                verify()?;
                // SAFETY: both duplication calls use the device created on this
                // very output's adapter. The only requested format is 8-bit BGRA.
                let duplication = unsafe {
                    output
                        .cast::<IDXGIOutput5>()
                        .and_then(|v5| v5.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]))
                }
                .or_else(|_| -> Result<_> {
                    verify()?;
                    // SAFETY: same device, same revalidated output. The original
                    // DuplicateOutput interface always supplies 8-bit BGRA.
                    Ok(unsafe { output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)? })
                })?;
                verify()?;
                // SAFETY: read-only description of the newly bound duplication.
                let mode = unsafe { duplication.GetDesc() };
                ensure!(
                    matches!(
                        mode.Rotation,
                        DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED
                    ) && (mode.ModeDesc.Width, mode.ModeDesc.Height) == (source.width, source.height),
                    "unexpected desktop duplication mode"
                );
                Frames::Duplication(duplication)
            }
        };
        verify()?;
        // It is never returned before CopyResource has filled it with
        // verified image data.
        let picture = picture_texture(&device, (source.width, source.height))?;
        Ok(Self {
            binding,
            cancelled,
            frames,
            output: desc,
            source,
            picture,
            context,
            device,
            have_picture: false,
            separate_pointer: false,
        })
    }

    pub(super) fn waiting_for_graphics_capture(&self) -> bool {
        !self.have_picture && matches!(&self.frames, Frames::CursorFree(capture) if !capture.closed())
    }

    pub(super) fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub(super) fn size(&self) -> (u32, u32) {
        (self.source.width, self.source.height)
    }

    fn check_surface(&self) -> Result<()> {
        ensure!(
            self.binding
                .upgrade()
                .is_some_and(|b| !b.closed.load(Ordering::Acquire))
                && !self.cancelled.load(Ordering::Acquire)
                && !matches!(&self.frames, Frames::CursorFree(capture) if capture.closed())
                && receiving_input()?
                && matches_monitor(&self.output, &self.source),
            "the extended display is no longer available"
        );
        Ok(())
    }

    /// A lock, mode switch or lease cancellation can overtake the encoder.
    pub(super) fn can_publish(&self) -> bool {
        let Ok(_dpi) = Dpi::enter() else { return false };
        self.check_surface().is_ok()
    }

    fn publish_pointer(&self, separate: bool) {
        if let Some(binding) = self.binding.upgrade() {
            *binding.cursor.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                separate.then(|| super::CursorOutput {
                    rect: super::rect(&self.source),
                    monitor: self.output.Monitor.0 as usize,
                    seen: std::time::Instant::now(),
                });
        }
    }

    /// The returned texture remains the last picture until the next update.
    /// The worker tracks pointer changes separately from desktop changes.
    pub(super) fn next(&mut self, timeout_ms: u32) -> Result<Option<(ID3D11Texture2D, u32)>> {
        let _dpi = Dpi::enter()?;
        self.check_surface()?;
        let duplication = match &self.frames {
            Frames::CursorFree(capture) => {
                let picture = match capture.next(std::time::Duration::from_millis(timeout_ms.into()))? {
                    Some((frame, count)) => Some((self.copy_picture(frame.texture()?)?, count)),
                    None => {
                        self.check_surface()?;
                        None
                    }
                };
                self.have_picture |= picture.is_some();
                self.publish_pointer(self.have_picture);
                return Ok(picture);
            }
            Frames::Duplication(duplication) => duplication,
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: both outputs are valid. Acquisition uses a finite timeout
        // and the worker never holds a previous frame across this call.
        let acquired = unsafe { duplication.AcquireNextFrame(timeout_ms.min(100), &mut info, &mut resource) };
        if let Err(error) = acquired {
            if error.code() == DXGI_ERROR_WAIT_TIMEOUT {
                // A keyframe request may still reuse the previous image.
                self.check_surface()?;
                self.publish_pointer(self.separate_pointer);
                return Ok(None);
            }
            return Err(error.into());
        }
        let copy = if self.have_picture && info.LastPresentTime == 0 {
            self.check_surface().map(|_| None)
        } else {
            resource
                .context("missing desktop image")
                .and_then(|r| Ok(r.cast::<ID3D11Texture2D>()?))
                .and_then(|image| self.copy_picture(image))
                .map(Some)
        };
        // SAFETY: exactly one release per successful acquisition, even if
        // the image or its monitor failed validation. No borrowed texture
        // is used after this point.
        unsafe { duplication.ReleaseFrame()? };
        if copy.as_ref().is_ok_and(Option::is_some) {
            self.have_picture = true;
        }
        // Only a nonzero mouse timestamp carries a new visibility flag.
        // Some adapters composite the desktop pointer into the image.
        // Drawing the same cursor again would leave a second pointer behind.
        if info.LastMouseUpdateTime != 0 {
            self.separate_pointer = info.PointerPosition.Visible.as_bool();
        }
        self.publish_pointer(copy.is_ok() && self.separate_pointer);
        Ok(copy?.map(|texture| (texture, info.AccumulatedFrames.max(1))))
    }

    fn copy_picture(&self, image: ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the resource belongs to the frame still held by next().
        unsafe { image.GetDesc(&mut desc) };
        ensure!(
            (desc.Width, desc.Height) == self.size()
                && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
                && desc.ArraySize == 1
                && desc.MipLevels == 1
                && desc.SampleDesc.Count == 1,
            "unexpected desktop image format or dimensions"
        );
        self.check_surface()?;
        // SAFETY: both textures are single-sample, same format, dimensions
        // and device. The copy is submitted before releasing the frame.
        unsafe { self.context.CopyResource(&self.picture, &image) };
        Ok(self.picture.clone())
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.publish_pointer(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_identity_is_exact_even_when_numbers_share_a_prefix() {
        let name: Vec<_> = r"\\.\DISPLAY12".encode_utf16().chain([0]).collect();
        assert!(same_name(&name, r"\\.\display12"));
        assert!(!same_name(&name, r"\\.\DISPLAY1"));
        assert!(!same_name(&name[..name.len() - 1], r"\\.\DISPLAY12"));
    }

    #[test]
    fn physical_bounds_must_match_the_verified_target_on_both_axes() {
        let expected = Target {
            key: String::new(),
            gdi_name: String::new(),
            x: -1600,
            y: 40,
            width: 1600,
            height: 900,
            hz: 60,
        };
        let bounds = RECT {
            left: -1600,
            top: 40,
            right: 0,
            bottom: 940,
        };
        assert!(matches_rect(bounds, &expected));
        assert!(!matches_rect(
            RECT {
                top: 0,
                bottom: 900,
                ..bounds
            },
            &expected
        ));
        assert!(!matches_rect(RECT { left: -800, ..bounds }, &expected));
    }
}

//! Position queries stay on the sampling thread. Only the borrowed handle's
//! numeric identity and an owned bitmap travel between samples.
mod pixels;

use super::{
    cursor_monitor,
    duplication::{Dpi, receiving_input},
};
use crate::{
    capture::normalized_cursor,
    cursor::{CursorBitmap, CursorSample},
};
use oink_foundation::window_share::{WindowGeometry, WindowRect};
use std::sync::Arc;
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits,
        GetMonitorInfoW, GetObjectW, HBITMAP, HDC, HGDIOBJ, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
        RGBQUAD,
    },
    UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSOR_SUPPRESSED, CURSORINFO, GetCursorInfo, GetIconInfo, HCURSOR, HICON, ICONINFO,
        MONITORINFOF_PRIMARY,
    },
};

struct Shape {
    handle: usize,
    scale: f64,
    bitmap: Option<Arc<CursorBitmap>>,
}

pub(crate) struct CursorSampler {
    display: u32,
    shape: Option<Shape>,
}

impl CursorSampler {
    pub(crate) fn new(display: u32) -> Self {
        Self { display, shape: None }
    }

    pub(crate) fn sample(&mut self, geometry: WindowGeometry) -> Option<CursorSample> {
        // Hidden explicitly retires a previous image. Returning None would
        // disable the independent cursor for the entire session.
        match self.visible(geometry) {
            Some(sample) => Some(sample),
            None => {
                self.shape = None;
                Some(CursorSample::Hidden)
            }
        }
    }

    fn visible(&mut self, geometry: WindowGeometry) -> Option<CursorSample> {
        if self.display == 0 || !geometry.valid() {
            return None;
        }
        let _dpi = Dpi::enter().ok()?;
        let (cursor, mut x, mut y) = self.position(geometry.rect)?;
        let handle = cursor.0 as usize;
        let scale =
            (f64::from(geometry.width) / geometry.rect.width).min(f64::from(geometry.height) / geometry.rect.height);
        if self
            .shape
            .as_ref()
            .is_none_or(|shape| shape.handle != handle || shape.scale != scale)
        {
            let bitmap = read_shape(cursor, scale)?;
            // The pointer can move onto another monitor or change shape
            // while GDI is handing us the image. Discard the stale sample.
            let (current, next_x, next_y) = self.position(geometry.rect)?;
            if current != cursor {
                return None;
            }
            (x, y) = (next_x, next_y);
            let bitmap = pixels::has_alpha(&bitmap.bgra).then(|| Arc::new(bitmap));
            self.shape = Some(Shape { handle, scale, bitmap });
        }
        Some(match self.shape.as_ref()?.bitmap.as_ref() {
            Some(bitmap) => CursorSample::Visible {
                x,
                y,
                bitmap: Arc::clone(bitmap),
            },
            None => CursorSample::Hidden,
        })
    }

    fn position(&self, rect: WindowRect) -> Option<(HCURSOR, u16, u16)> {
        let monitor = cursor_monitor(self.display, rect)?;
        if !receiving_input().ok()? {
            return None;
        }
        let mut info = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: GetCursorInfo writes only to this initialized stack record.
        unsafe { GetCursorInfo(&mut info) }.ok()?;
        if info.flags.0 & (CURSOR_SHOWING.0 | CURSOR_SUPPRESSED.0) != CURSOR_SHOWING.0 || info.hCursor.is_invalid() {
            return None;
        }
        let point = info.ptScreenPos;
        let (x, y) = normalized_cursor(rect, f64::from(point.x), f64::from(point.y))?;
        on_extension(point, rect, monitor).then_some((info.hCursor, x, y))
    }
}

/// Recheck the live monitor under the hot spot, even on an idle desktop
/// between two captures. A removed display can leave a stale rectangle.
fn on_extension(point: POINT, rect: WindowRect, expected: usize) -> bool {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: no nearest-monitor fallback. The output structure has the
    // expected byte count and a vanished monitor simply fails the query.
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() || monitor.0 as usize != expected || !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
    }
    let bounds = info.rcMonitor;
    info.dwFlags & MONITORINFOF_PRIMARY == 0
        && f64::from(bounds.left) == rect.x
        && f64::from(bounds.top) == rect.y
        && f64::from(bounds.right) == rect.x + rect.width
        && f64::from(bounds.bottom) == rect.y + rect.height
}

struct Icon(ICONINFO);

impl Drop for Icon {
    fn drop(&mut self) {
        for handle in [self.0.hbmColor, self.0.hbmMask] {
            if !handle.is_invalid() {
                // SAFETY: the two bitmaps belong to this successful GetIconInfo
                // call. The cursor itself belongs to the system.
                let _ = unsafe { DeleteObject(HGDIOBJ(handle.0)) };
            }
        }
    }
}

struct MemoryDC(HDC);

impl Drop for MemoryDC {
    fn drop(&mut self) {
        // SAFETY: this thread created the memory DC and never shared it.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

fn describe(bitmap: HBITMAP) -> Option<BITMAP> {
    let mut desc = BITMAP::default();
    // SAFETY: GetObjectW can write at most the size of this BITMAP.
    let n = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            size_of::<BITMAP>() as i32,
            Some(std::ptr::from_mut(&mut desc).cast()),
        )
    };
    (n == size_of::<BITMAP>() as i32).then_some(desc)
}

// BITMAPINFO has a trailing variable-size palette. A 1-bit request needs
// storage for both entries, even when the source is already monochrome.
#[repr(C)]
struct DibInfo {
    header: BITMAPINFOHEADER,
    colors: [RGBQUAD; 2],
}

fn read_dib(dc: &MemoryDC, bitmap: HBITMAP, width: usize, height: usize, monochrome: bool) -> Option<Vec<u8>> {
    let stride = if monochrome {
        pixels::mask_stride(width)
    } else {
        width * 4
    };
    let mut data = vec![0u8; height * stride];
    let mut info = DibInfo {
        header: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: if monochrome { 1 } else { 32 },
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        colors: [RGBQUAD::default(); 2],
    };
    // SAFETY: dimensions were checked against the icon and allocation limit.
    // GetDIBits writes DWORD-aligned rows and at most two palette entries.
    // These bitmaps have never been selected into any DC.
    let rows = unsafe {
        GetDIBits(
            dc.0,
            bitmap,
            0,
            height as u32,
            Some(data.as_mut_ptr().cast()),
            std::ptr::from_mut(&mut info).cast(),
            DIB_RGB_COLORS,
        )
    };
    if rows != height as i32 {
        return None;
    }
    if monochrome && info.colors[0].rgbRed > info.colors[1].rgbRed {
        for byte in &mut data {
            *byte = !*byte;
        }
    }
    Some(data)
}

fn read_shape(cursor: HCURSOR, scale: f64) -> Option<CursorBitmap> {
    let mut info = ICONINFO::default();
    // SAFETY: GetIconInfo accepts a borrowed cursor as an HICON and returns
    // newly allocated bitmap handles. Icon releases them on all paths.
    unsafe { GetIconInfo(HICON(cursor.0), &mut info) }.ok()?;
    let icon = Icon(info);
    let mono = icon.0.hbmColor.is_invalid();
    let mask = describe(icon.0.hbmMask)?;
    let width = usize::try_from(mask.bmWidth).ok()?;
    let mask_height = usize::try_from(mask.bmHeight).ok()?;
    let height = if mono { mask_height / 2 } else { mask_height };
    if !(1..=pixels::MAX_SOURCE_SIDE).contains(&width)
        || !(1..=pixels::MAX_SOURCE_SIDE).contains(&height)
        || (mono && !mask_height.is_multiple_of(2))
    {
        return None;
    }
    // SAFETY: a compatible memory DC is used solely to convert the two
    // cursor bitmaps. It never reads pixels from a display.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    let dc = MemoryDC(dc);
    let color = if mono {
        None
    } else {
        let desc = describe(icon.0.hbmColor)?;
        if desc.bmWidth != mask.bmWidth || desc.bmHeight != mask.bmHeight {
            return None;
        }
        let mut data = read_dib(&dc, icon.0.hbmColor, width, height, false)?;
        // Converting a lower-depth bitmap to 32-bit RGB does not give it
        // an alpha channel. The AND mask determines opacity in that case.
        if desc.bmBitsPixel != 32 {
            for p in data.as_chunks_mut::<4>().0 {
                p[3] = 0;
            }
        }
        Some(data)
    };
    let bits = if color.as_deref().is_some_and(pixels::has_alpha) {
        Vec::new()
    } else {
        read_dib(&dc, icon.0.hbmMask, width, mask_height, true)?
    };
    pixels::bitmap((width, height), (icon.0.xHotspot, icon.0.yHotspot), scale, color, &bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, IDC_IBEAM, IDC_SIZEWE, LoadCursorW};

    #[test]
    fn windows_arrow_text_and_resize_shapes_are_distinct_and_visible() {
        let mut shapes = Vec::new();
        for name in [IDC_ARROW, IDC_IBEAM, IDC_SIZEWE] {
            // SAFETY: load a shared, predefined system resource only. No
            // window is opened and the current cursor is never changed.
            let handle = unsafe { LoadCursorW(None, name) }.unwrap();
            let bitmap = read_shape(handle, 2. / 3.).unwrap();
            assert!(pixels::has_alpha(&bitmap.bgra));
            assert!(
                bitmap
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[..3].iter().all(|c| *c <= p[3]))
            );
            assert!(!shapes.contains(&bitmap));
            shapes.push(bitmap);
        }
    }
}

//! A CPU-only presentation path for independent windows on adapters that
//! cannot create a D3D11 video device. Media Foundation still decodes H.264.
//! Its NV12 output can include coded padding below the last visible line.
use crate::{fit, nv12};
use anyhow::{Context, Result, ensure};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLACKNESS, DIB_RGB_COLORS, HALFTONE, HDC, PatBlt, SRCCOPY, SetBrushOrgEx,
    SetStretchBltMode, StretchDIBits,
};
use windows::Win32::Media::MediaFoundation::{
    IMFSample, IMFTransform, MF_64_BYTE_ALIGNMENT, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MFCreateAlignedMemoryBuffer,
    MFCreateSample, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
};

#[derive(Clone, Copy)]
pub(super) struct Layout {
    stride: usize,
    rows: usize,
    provide: Option<u32>,
}

impl Layout {
    pub(super) fn current(transform: &IMFTransform) -> Result<Self> {
        // SAFETY: stream 0 has an accepted NV12 output type on the owner thread.
        unsafe {
            let media = transform
                .GetOutputCurrentType(0)
                .context("software H.264 decoder has no output type")?;
            let size = media
                .GetUINT64(&MF_MT_FRAME_SIZE)
                .context("software H.264 decoder has no output size")?;
            let width = (size >> 32) as u32;
            let rows = size as u32;
            let stride = media.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width);
            ensure!(
                width != 0 && rows != 0 && rows <= 4096 && width <= stride && stride <= 8192,
                "invalid NV12 output dimensions"
            );
            let info = transform
                .GetOutputStreamInfo(0)
                .context("software H.264 output requirements unavailable")?;
            let flags = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
            let bytes = info.cbSize.max(stride * (rows + rows.div_ceil(2)));
            ensure!(bytes <= 64 * 1024 * 1024, "invalid NV12 output allocation");
            Ok(Self {
                stride: stride as usize,
                rows: rows as usize,
                provide: (info.dwFlags & flags as u32 == 0).then_some(bytes),
            })
        }
    }

    pub(super) fn sample(self) -> Result<Option<IMFSample>> {
        let Some(bytes) = self.provide else { return Ok(None) };
        // SAFETY: the transform needs a caller-supplied, aligned output sample.
        unsafe {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateAlignedMemoryBuffer(bytes, MF_64_BYTE_ALIGNMENT)?)?;
            Ok(Some(sample))
        }
    }
}

pub(super) struct Bitmap {
    size: (u32, u32),
    pixels: Vec<u32>,
}

impl Bitmap {
    pub(super) fn from_sample(
        sample: &IMFSample,
        layout: Layout,
        size: (u32, u32),
        client: (u32, u32),
    ) -> Result<Self> {
        // SAFETY: Lock yields exactly the readable sample length. No borrow of
        // these bytes escapes conversion, and every successful Lock is balanced.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut length = 0u32;
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let result = if data.is_null() || length == 0 {
                Err(anyhow::anyhow!("the H.264 decoder returned an empty surface"))
            } else {
                Self::convert(std::slice::from_raw_parts(data, length as usize), layout, size, client)
            };
            buffer.Unlock().context("could not release the decoded surface")?;
            result
        }
    }

    fn convert(nv12: &[u8], layout: Layout, size: (u32, u32), client: (u32, u32)) -> Result<Self> {
        let (w, h) = (size.0 as usize, size.1 as usize);
        let Layout { stride, rows, .. } = layout;
        ensure!(
            w > 0
                && h > 0
                && w <= 4096
                && h <= 4096
                && w * h <= 3840 * 2160
                && w.next_multiple_of(2) <= stride
                && h <= rows
                && nv12.len() >= stride * (rows + h.div_ceil(2)),
            "truncated or inconsistent NV12 image"
        );
        let (y, uv) = nv12.split_at(stride * rows);
        let target = fit(size, client);
        let dst = (target.width as usize, target.height as usize);
        // Stronger downscales need a wider filter. Retain GDI halftoning
        // for those, for magnification, and while a resize is in flight.
        if dst != (w, h) && dst.0 <= w && dst.1 <= h && 2 * dst.0 >= w && 2 * dst.1 >= h {
            return Ok(Self {
                size: (dst.0 as u32, dst.1 as u32),
                pixels: nv12::reduce(y, uv, stride, (w, h), dst),
            });
        }
        let mut pixels = vec![0u32; w * h];
        for (row, output) in pixels.chunks_exact_mut(w).enumerate() {
            let y = &y[row * stride..][..w];
            let uv = &uv[row / 2 * stride..];
            for (i, p) in output.iter_mut().enumerate() {
                *p = nv12::xrgb(y[i].into(), uv[i & !1].into(), uv[i | 1].into());
            }
        }
        Ok(Self { size, pixels })
    }

    pub(super) fn paint(&self, dc: HDC, client: (u32, u32)) {
        let target = fit(self.size, client);
        let (w, h) = (self.size.0 as i32, self.size.1 as i32);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the owner thread supplied this live paint DC. The header
        // describes exactly the contiguous BGRA pixels held by this bitmap.
        unsafe {
            if (target.width as u32, target.height as u32) != client {
                let _ = PatBlt(dc, 0, 0, client.0 as i32, client.1 as i32, BLACKNESS);
            }
            if (w, h) != (target.width, target.height) {
                SetStretchBltMode(dc, HALFTONE);
                let _ = SetBrushOrgEx(dc, 0, 0, None);
            }
            StretchDIBits(
                dc,
                target.x,
                target.y,
                target.width,
                target.height,
                0,
                0,
                w,
                h,
                Some(self.pixels.as_ptr().cast()),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn software_pixels_ignore_padding_and_require_the_chroma_plane() {
        let layout = Layout {
            stride: 4,
            rows: 4,
            provide: None,
        };
        let mut data = [0u8; 20];
        data[..2].copy_from_slice(&[16, 235]);
        data[4..6].copy_from_slice(&[235, 16]);
        data[16..18].fill(128);
        let image = Bitmap::convert(&data, layout, (2, 2), (2, 2)).unwrap();
        assert_eq!(image.pixels, [0, 0xffffff, 0xffffff, 0]);
        assert!(Bitmap::convert(&data[..17], layout, (2, 2), (2, 2)).is_err());
    }
}

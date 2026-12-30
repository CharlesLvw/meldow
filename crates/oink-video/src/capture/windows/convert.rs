//! Convert and scale an owned desktop texture before passing it to Media
//! Foundation. Hardware encoders receive the NV12 surface itself. A software
//! encoder can still use the video processor and read back just the NV12 data.
mod overlay;
mod pixels;

use crate::cursor::{CursorSample, MAX_BITMAP_SIDE};
use anyhow::{Context, Result, ensure};
use overlay::Overlay;
use std::{
    mem::ManuallyDrop,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, DXGI_ERROR_WAS_STILL_DRAWING},
        },
        Media::MediaFoundation::{
            IMF2DBuffer, IMFMediaBuffer, IMFSample, MF_64_BYTE_ALIGNMENT, MFCreateAlignedMemoryBuffer,
            MFCreateDXGISurfaceBuffer, MFCreateSample,
        },
    },
    core::Interface,
};

type Size = (u32, u32);
const SURFACES: usize = 4;

pub(super) struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    source: Size,
    output: Size,
    hardware: bool,
    path: Path,
    nv12: Vec<u8>,
}

enum Path {
    Video {
        processor: Processor,
        readback: Option<Staging>,
        composite: Option<Composite>,
    },
    Cpu {
        readback: Staging,
        bgra: Vec<u8>,
        scaler: pixels::Scaler,
    },
}

impl Path {
    fn cpu(device: &ID3D11Device, source: Size, output: Size) -> Result<Self> {
        let readback = Staging::new(device, source, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        let bgra = vec![0; readback.row * readback.rows];
        Ok(Self::Cpu {
            readback,
            bgra,
            scaler: pixels::Scaler::new(source, output)?,
        })
    }

    fn video(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: Size,
        output: Size,
        hardware: bool,
    ) -> Result<Self> {
        let processor = Processor::new(device, context, source, output, hardware)?;
        let readback = if hardware {
            None
        } else {
            Some(Staging::new(device, output, DXGI_FORMAT_NV12)?)
        };
        Ok(Self::Video {
            processor,
            readback,
            composite: None,
        })
    }
}

impl Converter {
    pub(super) fn new(device: &ID3D11Device, source: Size, output: Size, hardware: bool) -> Result<Self> {
        ensure!(
            (1..=16384).contains(&source.0) && (1..=16384).contains(&source.1),
            "invalid desktop texture size"
        );
        let length = pixels::bytes(output)?;
        // SAFETY: the capture worker owns this device and its immediate context.
        let context = unsafe { device.GetImmediateContext()? };
        let path = match Path::video(device, &context, source, output, hardware) {
            Ok(path) => path,
            Err(error) if !hardware => {
                tracing::info!(%error, "using CPU desktop colour conversion");
                Path::cpu(device, source, output)?
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            device: device.clone(),
            context,
            source,
            output,
            hardware,
            path,
            nv12: if hardware { Vec::new() } else { vec![0; length] },
        })
    }

    pub(super) fn sample(&mut self, input: Option<&ID3D11Texture2D>) -> Result<IMFSample> {
        self.convert(input, None)
    }

    pub(super) fn sample_with_cursor(
        &mut self,
        input: Option<&ID3D11Texture2D>,
        cursor: Option<&CursorSample>,
    ) -> Result<IMFSample> {
        let Some(overlay) = cursor.and_then(|sample| Overlay::new(sample, self.source)) else {
            return self.sample(input);
        };
        self.convert(input, Some(&overlay))
    }

    fn convert(&mut self, input: Option<&ID3D11Texture2D>, overlay: Option<&Overlay<'_>>) -> Result<IMFSample> {
        let Some(input) = input else {
            // Never blit or read back an earlier desktop while locked. Supply
            // a separate, initialized image that contains only video black.
            self.nv12.resize(pixels::bytes(self.output)?, 0);
            pixels::black(&mut self.nv12);
            if self.hardware {
                return surface_sample(&nv12_texture(&self.device, self.output, true, Some(&self.nv12))?);
            }
            return memory_sample(&self.nv12);
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the supplied texture is live. Check the entire copy shape
        // and owning device before using CopyResource, which returns no status.
        let owner = unsafe {
            input.GetDesc(&mut desc);
            input.GetDevice()?
        };
        ensure!(
            owner == self.device
                && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
                && (desc.Width, desc.Height) == self.source
                && desc.MipLevels == 1
                && desc.ArraySize == 1
                && desc.SampleDesc.Count == 1,
            "desktop texture changed during conversion"
        );

        if let Path::Video {
            processor,
            readback,
            composite,
        } = &mut self.path
        {
            let converted = (|| {
                let picture = if let Some(overlay) = overlay {
                    let scratch = match composite {
                        Some(scratch) => scratch,
                        None => composite.insert(Composite::new(&self.device, self.source)?),
                    };
                    scratch.draw(&self.context, input, overlay)?
                } else {
                    input
                };
                let texture = processor.convert(picture)?;
                if let Some(staging) = readback {
                    staging.copy(&self.context, texture, &mut self.nv12)?;
                    memory_sample(&self.nv12)
                } else {
                    surface_sample(texture)
                }
            })();
            match converted {
                Err(error) if !self.hardware => {
                    tracing::warn!(%error, "video conversion failed, retrying in software");
                    self.path = Path::cpu(&self.device, self.source, self.output)?;
                }
                result => return result,
            }
        }

        let Path::Cpu { readback, bgra, scaler } = &mut self.path else {
            anyhow::bail!("no desktop colour converter");
        };
        readback.copy(&self.context, input, bgra)?;
        if let Some(overlay) = overlay {
            let origin = overlay.y as usize * readback.row + overlay.x as usize * 4;
            overlay.blend(&mut bgra[origin..], readback.row);
        }
        scaler.convert(bgra, readback.row, &mut self.nv12)?;
        memory_sample(&self.nv12)
    }
}

fn description((width, height): Size, format: DXGI_FORMAT) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        Format: format,
        MipLevels: 1,
        ArraySize: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        ..Default::default()
    }
}

fn nv12_texture(device: &ID3D11Device, size: Size, hardware: bool, bytes: Option<&[u8]>) -> Result<ID3D11Texture2D> {
    let mut desc = description(size, DXGI_FORMAT_NV12);
    desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
    if hardware {
        desc.BindFlags |= D3D11_BIND_VIDEO_ENCODER.0 as u32;
    }
    let initial = if let Some(bytes) = bytes {
        ensure!(bytes.len() == pixels::bytes(size)?, "invalid NV12 image length");
        Some(D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr().cast(),
            SysMemPitch: size.0,
            SysMemSlicePitch: bytes.len() as u32,
        })
    } else {
        None
    };
    let mut texture = None;
    // SAFETY: the sole subresource, if supplied, contains height luma rows
    // and height/2 interleaved chroma rows, each with the given pitch.
    unsafe { device.CreateTexture2D(&desc, initial.as_ref().map(std::ptr::from_ref), Some(&mut texture))? };
    texture.context("no NV12 texture")
}

struct Surface {
    texture: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
}

struct Processor {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    surfaces: Vec<Surface>,
    next: usize,
}

impl Processor {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: Size,
        output: Size,
        hardware: bool,
    ) -> Result<Self> {
        let video = device.cast::<ID3D11VideoDevice>()?;
        let context = context.cast::<ID3D11VideoContext>()?;
        // Progressive one-in/one-out conversion only. No temporal processing
        // or rate conversion: the capture worker determines the actual cadence.
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: source.0,
            InputHeight: source.1,
            OutputFrameRate: rate,
            OutputWidth: output.0,
            OutputHeight: output.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let rect = |(width, height): Size| RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        // SAFETY: all interfaces come from this protected capture device.
        // Rectangles match the validated input and output extents.
        unsafe {
            let enumerator = video.CreateVideoProcessorEnumerator(&content)?;
            let bgra = DXGI_FORMAT_B8G8R8A8_UNORM;
            let nv12 = DXGI_FORMAT_NV12;
            let rgb = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
            let yuv = DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709;
            ensure!(
                enumerator.CheckVideoProcessorFormat(bgra)? & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 != 0
                    && enumerator.CheckVideoProcessorFormat(nv12)?
                        & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32
                        != 0,
                "the video processor cannot convert BGRA to NV12"
            );
            if let Ok(formats) = enumerator.cast::<ID3D11VideoProcessorEnumerator1>() {
                ensure!(
                    formats
                        .CheckVideoProcessorFormatConversion(bgra, rgb, nv12, yuv)?
                        .as_bool(),
                    "the video processor cannot output BT.709 studio range"
                );
            }
            let processor = video.CreateVideoProcessor(&enumerator, 0)?;
            context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&rect(source)));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&rect(output)));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&rect(output)));
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            if let Ok(colors) = context.cast::<ID3D11VideoContext1>() {
                colors.VideoProcessorSetStreamColorSpace1(&processor, 0, rgb);
                colors.VideoProcessorSetOutputColorSpace1(&processor, yuv);
            } else {
                let full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
                // YCbCr_Matrix = BT.709, Nominal_Range = 16..235.
                let studio = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: 1 << 2 | 1 << 4,
                };
                context.VideoProcessorSetStreamColorSpace(&processor, 0, &full);
                context.VideoProcessorSetOutputColorSpace(&processor, &studio);
            }

            // Hardware MFTs can retain submitted surfaces after ProcessInput.
            // The software path instead completes its copy before returning.
            let count = if hardware { SURFACES } else { 1 };
            let mut surfaces = Vec::with_capacity(count);
            for _ in 0..count {
                let texture = nv12_texture(device, output, hardware, None)?;
                let mut view = None;
                video.CreateVideoProcessorOutputView(&texture, &enumerator, &view_desc, Some(&mut view))?;
                surfaces.push(Surface {
                    texture,
                    view: view.context("no NV12 output view")?,
                });
            }
            Ok(Self {
                device: video,
                context,
                enumerator,
                processor,
                surfaces,
                next: 0,
            })
        }
    }

    fn convert(&mut self, bgra: &ID3D11Texture2D) -> Result<&ID3D11Texture2D> {
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let surface = &self.surfaces[self.next];
        // SAFETY: the view refers to the live BGRA texture. The stream owns
        // the input view until the blit returns and releases it on either result.
        unsafe {
            let mut view = None;
            self.device
                .CreateVideoProcessorInputView(bgra, &self.enumerator, &desc, Some(&mut view))?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(view.context("no desktop input view")?)),
                ..Default::default()
            };
            let result =
                self.context
                    .VideoProcessorBlt(&self.processor, &surface.view, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
        }
        self.next = (self.next + 1) % self.surfaces.len();
        Ok(&surface.texture)
    }
}

/// The capture worker can reuse its most recent desktop for cursor-only
/// updates. Always draw onto a fresh copy, never onto that cached desktop.
struct Composite {
    picture: ID3D11Texture2D,
    tile: Staging,
    pixels: Vec<u8>,
}

impl Composite {
    fn new(device: &ID3D11Device, size: Size) -> Result<Self> {
        let mut desc = description(size, DXGI_FORMAT_B8G8R8A8_UNORM);
        desc.BindFlags = (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32;
        let mut picture = None;
        // SAFETY: a single GPU-only BGRA subresource, filled before use.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut picture))? };
        let side = u32::from(MAX_BITMAP_SIDE);
        let tile = Staging::new(device, (side, side), DXGI_FORMAT_B8G8R8A8_UNORM)?;
        Ok(Self {
            picture: picture.context("no desktop composite texture")?,
            pixels: vec![0; tile.row * tile.rows],
            tile,
        })
    }

    fn draw(
        &mut self,
        context: &ID3D11DeviceContext,
        input: &ID3D11Texture2D,
        overlay: &Overlay<'_>,
    ) -> Result<&ID3D11Texture2D> {
        let region = D3D11_BOX {
            left: overlay.x,
            top: overlay.y,
            front: 0,
            right: overlay.x + overlay.width,
            bottom: overlay.y + overlay.height,
            back: 1,
        };
        // SAFETY: all three textures are single-sampled BGRA on this device.
        // The clipped region fits both the source and the fixed-size tile.
        unsafe {
            context.CopySubresourceRegion(&self.tile.texture, 0, 0, 0, 0, input, 0, Some(&region));
            context.CopyResource(&self.picture, input);
        }
        let pitch = overlay.width as usize * 4;
        let pixels = &mut self.pixels[..pitch * overlay.height as usize];
        self.tile.read(context, pixels, pitch)?;
        overlay.blend(pixels, pitch);
        // SAFETY: only the initialized rows in the clipped region are sent
        // back. UpdateSubresource copies them before returning.
        unsafe {
            context.UpdateSubresource(&self.picture, 0, Some(&region), pixels.as_ptr().cast(), pitch as u32, 0);
        }
        Ok(&self.picture)
    }
}

struct Staging {
    texture: ID3D11Texture2D,
    row: usize,
    rows: usize,
}

impl Staging {
    fn new(device: &ID3D11Device, size: Size, format: DXGI_FORMAT) -> Result<Self> {
        let mut desc = description(size, format);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut texture = None;
        // SAFETY: the descriptor requests a single CPU-readable subresource.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let (w, h) = (size.0 as usize, size.1 as usize);
        let (row, rows) = if format == DXGI_FORMAT_NV12 {
            (w, h + h / 2)
        } else {
            (w * 4, h)
        };
        Ok(Self {
            texture: texture.context("no readback texture")?,
            row,
            rows,
        })
    }

    fn copy(&self, context: &ID3D11DeviceContext, source: &ID3D11Texture2D, packed: &mut [u8]) -> Result<()> {
        ensure!(packed.len() == self.row * self.rows, "unexpected readback buffer size");
        // SAFETY: the staging texture has the source's device, format and dimensions.
        unsafe { context.CopyResource(&self.texture, source) };
        self.read(context, packed, self.row)
    }

    fn read(&self, context: &ID3D11DeviceContext, packed: &mut [u8], row_bytes: usize) -> Result<()> {
        ensure!(
            (1..=self.row).contains(&row_bytes)
                && packed.len().is_multiple_of(row_bytes)
                && packed.len() / row_bytes <= self.rows,
            "invalid desktop readback region"
        );
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let deadline = Instant::now() + Duration::from_millis(350);
        // SAFETY: a successful map covers row_pitch * rows, including the
        // UV plane of NV12. Skip row padding and any unused part of a tile.
        unsafe {
            context.Flush();
            loop {
                match context.Map(
                    &self.texture,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&mut mapped),
                ) {
                    Ok(()) => break,
                    Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING && Instant::now() < deadline => {
                        std::thread::yield_now();
                    }
                    Err(error) => return Err(error).context("desktop texture readback failed"),
                }
            }
            let pitch = mapped.RowPitch as usize;
            let valid = !mapped.pData.is_null() && pitch >= self.row && pitch <= isize::MAX as usize / self.rows;
            if valid {
                let bytes = mapped.pData.cast::<u8>();
                if pitch == row_bytes {
                    std::ptr::copy_nonoverlapping(bytes, packed.as_mut_ptr(), packed.len());
                } else {
                    for (index, row) in packed.chunks_exact_mut(row_bytes).enumerate() {
                        std::ptr::copy_nonoverlapping(bytes.add(index * pitch), row.as_mut_ptr(), row_bytes);
                    }
                }
            }
            context.Unmap(&self.texture, 0);
            ensure!(valid, "invalid desktop readback pitch");
        }
        Ok(())
    }
}

fn as_sample(buffer: &IMFMediaBuffer) -> Result<IMFSample> {
    // SAFETY: the buffer is fully initialized. The fresh sample takes its own
    // reference, including any texture retained by the buffer.
    unsafe {
        let sample = MFCreateSample()?;
        sample.AddBuffer(buffer)?;
        Ok(sample)
    }
}

fn surface_sample(texture: &ID3D11Texture2D) -> Result<IMFSample> {
    // SAFETY: subresource zero is the only NV12 surface of this texture.
    unsafe {
        let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
        let length = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
        buffer.SetCurrentLength(length)?;
        as_sample(&buffer)
    }
}

fn memory_sample(nv12: &[u8]) -> Result<IMFSample> {
    let length = u32::try_from(nv12.len())?;
    // SAFETY: the fresh buffer has room for exactly length bytes. Its pointer
    // is used only while locked and no other owner has access to the storage.
    unsafe {
        let buffer = MFCreateAlignedMemoryBuffer(length, MF_64_BYTE_ALIGNMENT)?;
        let mut target = std::ptr::null_mut();
        buffer.Lock(&mut target, None, None)?;
        std::ptr::copy_nonoverlapping(nv12.as_ptr(), target, nv12.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(length)?;
        as_sample(&buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capture::platform::session::Media, cursor::CursorBitmap};
    use std::sync::Arc;
    use windows::Win32::{Foundation::HMODULE, Graphics::Direct3D::D3D_DRIVER_TYPE_WARP};

    fn contents(sample: &IMFSample) -> Result<Vec<u8>> {
        // SAFETY: the sample owns its populated, contiguous memory buffer.
        // Copy only its reported length before releasing the lock.
        unsafe {
            let buffer = sample.GetBufferByIndex(0)?;
            let mut data = std::ptr::null_mut();
            let mut length = 0;
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let bytes = std::slice::from_raw_parts(data, length as usize).to_vec();
            buffer.Unlock()?;
            Ok(bytes)
        }
    }

    fn red_desktop(source: Size) -> Result<(ID3D11Device, ID3D11Texture2D)> {
        let red = [0u8, 0, 255, 255].repeat((source.0 * source.1) as usize);
        let mut desc = description(source, DXGI_FORMAT_B8G8R8A8_UNORM);
        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: red.as_ptr().cast(),
            SysMemPitch: source.0 * 4,
            SysMemSlicePitch: red.len() as u32,
        };
        let mut device = None;
        let mut texture = None;
        // SAFETY: WARP uses the null adapter, and the BGRA array contains
        // every row of this single-subresource texture.
        let device = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device = device.context("missing WARP device")?;
            device.CreateTexture2D(&desc, Some(&initial), Some(&mut texture))?;
            device
        };
        Ok((device, texture.context("missing synthetic surface")?))
    }

    #[test]
    fn synthetic_windows_cursor_moves_clips_and_disappears_without_changing_the_desktop() -> Result<()> {
        let _media = Media::start()?;
        let size = (64, 48);
        let (device, desktop) = red_desktop(size)?;
        let mut converter = Converter::new(&device, size, size, false)?;
        // Exercise both the GPU scratch path and the CPU path even on WARP
        // systems without any video processor.
        converter.path = Path::cpu(&device, size, size)?;
        let mut scratch = Composite::new(&device, size)?;
        let readback = Staging::new(&device, size, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        let mut bgra = vec![0; readback.row * readback.rows];
        let pristine = contents(&converter.sample(Some(&desktop))?)?;
        let green = [0u8, 255, 0, 255];
        let red = [0u8, 0, 255, 255];
        let bitmap = Arc::new(CursorBitmap {
            width: 8,
            height: 8,
            hot_x: 2,
            hot_y: 2,
            bgra: green.repeat(64).into(),
        });
        for (point, xs, ys) in [(32768, 30..38, 22..30), (0, 0..6, 0..6), (u16::MAX, 61..64, 45..48)] {
            let cursor = CursorSample::Visible {
                x: point,
                y: point,
                bitmap: bitmap.clone(),
            };
            let image = Overlay::new(&cursor, size).unwrap();
            let picture = scratch.draw(&converter.context, &desktop, &image)?;
            readback.copy(&converter.context, picture, &mut bgra)?;
            let frame = contents(&converter.sample_with_cursor(Some(&desktop), Some(&cursor))?)?;
            for (index, pixel) in bgra.as_chunks::<4>().0.iter().enumerate() {
                let covered = xs.contains(&(index % 64)) && ys.contains(&(index / 64));
                assert_eq!(*pixel, if covered { green } else { red });
                assert_eq!(frame[index], if covered { 173 } else { 63 });
            }
            let locked = contents(&converter.sample_with_cursor(None, Some(&cursor))?)?;
            assert_eq!(locked, contents(&converter.sample(None)?)?);
        }
        let hidden = converter.sample_with_cursor(Some(&desktop), Some(&CursorSample::Hidden))?;
        assert_eq!(contents(&hidden)?, pristine);
        assert_eq!(
            contents(&converter.sample_with_cursor(Some(&desktop), None)?)?,
            pristine
        );
        readback.copy(&converter.context, &desktop, &mut bgra)?;
        assert_eq!(bgra, red.repeat(64 * 48));
        Ok(())
    }

    #[test]
    fn synthetic_windows_surface_clears_the_entire_frame_on_lock() -> Result<()> {
        let _media = Media::start()?;
        // Use a width unlikely to match the driver's copy pitch. This test
        // exercises staging and scaling without ever opening a desktop.
        let source = (638, 358);
        let output = (320, 180);
        let (device, texture) = red_desktop(source)?;
        let mut converter = Converter::new(&device, source, output, false)?;
        let before = converter.sample(Some(&texture))?;
        let locked = converter.sample(None)?;
        let after = converter.sample(Some(&texture))?;

        // Read all three only after the converter has reused its scratch
        // space. Each outstanding MF sample must still own the right image.
        let frame = contents(&before)?;
        let luma = (output.0 * output.1) as usize;
        assert_eq!(frame.len(), pixels::bytes(output)?);
        assert!(frame[..luma].iter().all(|y| y.abs_diff(63) <= 1));
        assert!(
            frame[luma..]
                .as_chunks::<2>()
                .0
                .iter()
                .all(|[u, v]| u.abs_diff(102) <= 1 && v.abs_diff(240) <= 1)
        );
        assert_eq!(contents(&after)?, frame);
        let black = contents(&locked)?;
        assert_eq!(black.len(), frame.len());
        assert!(black[..luma].iter().all(|y| *y == 16));
        assert!(black[luma..].iter().all(|uv| *uv == 128));
        Ok(())
    }
}

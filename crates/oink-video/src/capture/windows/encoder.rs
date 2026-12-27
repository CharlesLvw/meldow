//! H.264 in decoding order, one input and one complete output per call.
//! A transform that needs a future picture would also delay recovery on a
//! still desktop, so fail that transform and let capture retry in software.
mod bitstream;

use anyhow::{Context, Result, bail, ensure};
use bitstream::Headers;
pub(super) use bitstream::sps_level;
use std::{
    mem::ManuallyDrop,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Graphics::{Direct3D11::ID3D11Device, Dxgi::IDXGIDevice},
        Media::MediaFoundation::*,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
            Variant::VARIANT,
        },
    },
    core::{GUID, Interface},
};

/// The first picture can include hardware startup. Never wait indefinitely
/// for an asynchronous transform to request input or to produce a picture.
const EVENT_TIMEOUT: Duration = Duration::from_millis(500);
const TICKS_PER_SECOND: i64 = 10_000_000;
const MAX_HEADER: u32 = 65536;

/// Only adapters backing the *capture device* are eligible. An indirect
/// monitor's display-config adapter can have an entirely different LUID.
fn hardware_encoders(device: &ID3D11Device) -> Result<Vec<IMFActivate>> {
    let mut activations = std::ptr::null_mut();
    let mut count = 0;
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    // SAFETY: the D3D device and attributes live for the enumeration. The
    // LUID blob is the Windows in-memory layout of its low and high words.
    unsafe {
        let luid = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.AdapterLuid;
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
        bytes[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("missing adapter attributes")?;
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &bytes)?;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output),
            &attributes,
            &mut activations,
            &mut count,
        )?;
    }
    if activations.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: MFTEnum2 returns count owned interface references in one COM
    // allocation. Move each reference into Rust before freeing the array.
    unsafe {
        let list = std::slice::from_raw_parts_mut(activations, count as usize);
        let owned = list.iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(activations.cast()));
        Ok(owned)
    }
}

struct Hardware {
    activation: IMFActivate,
    events: IMFMediaEventGenerator,
    // The transform continues to use the manager for its entire lifetime.
    _manager: IMFDXGIDeviceManager,
    pending_inputs: u32,
}

impl Hardware {
    fn configure(transform: &IMFTransform, device: &ID3D11Device, activation: &IMFActivate) -> Result<Self> {
        // SAFETY: COM and MF are initialized on the capture thread. The
        // transform, manager and device remain alive throughout streaming.
        unsafe {
            let attrs = transform.GetAttributes()?;
            ensure!(
                attrs.GetUINT32(&MF_TRANSFORM_ASYNC)? != 0,
                "expected an asynchronous hardware encoder"
            );
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            ensure!(
                attrs.GetUINT32(&MF_SA_D3D11_AWARE)? != 0,
                "encoder cannot accept D3D11 samples"
            );
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("missing DXGI device manager")?;
            manager.ResetDevice(device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            Ok(Self {
                activation: activation.clone(),
                events: transform.cast()?,
                _manager: manager,
                pending_inputs: 0,
            })
        }
    }

    /// Each NeedInput authorizes exactly one ProcessInput. A transform may
    /// request several inputs while the previous frame is being encoded.
    fn wait(&mut self, for_input: bool) -> Result<()> {
        let end = Instant::now() + EVENT_TIMEOUT;
        loop {
            if for_input && self.pending_inputs > 0 {
                self.pending_inputs -= 1;
                return Ok(());
            }
            ensure!(Instant::now() < end, "hardware H.264 encoder event timed out");
            // SAFETY: only this thread consumes events. The nonblocking flag
            // lets the worker terminate even when the device stops responding.
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => event,
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    std::thread::sleep(Duration::from_micros(200));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            // SAFETY: the event is live and belongs to the active transform.
            let kind = unsafe {
                event.GetStatus()?.ok()?;
                MF_EVENT_TYPE(event.GetType()? as i32)
            };
            if kind == METransformNeedInput {
                self.pending_inputs += 1;
            } else if kind == METransformHaveOutput {
                ensure!(!for_input, "unexpected delayed H.264 output");
                return Ok(());
            } else if kind == MEError {
                bail!("hardware H.264 encoder failed");
            }
        }
    }
}

fn set(codec: &ICodecAPI, property: &GUID, value: impl Into<VARIANT>) -> windows::core::Result<()> {
    // SAFETY: scalar VT_UI4/VT_BOOL values remain live through SetValue.
    unsafe { codec.SetValue(property, &value.into()) }
}

fn media_type(subtype: &GUID, (width, height): (u32, u32), fps: u32) -> Result<IMFMediaType> {
    let pair = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    // SAFETY: setting scalar fields on a newly allocated MF media type.
    unsafe {
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        ty.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
        ty.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        ty.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        ty.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_sRGB.0 as u32)?;
        Ok(ty)
    }
}

pub(super) struct Encoder {
    transform: IMFTransform,
    codec: ICodecAPI,
    hardware: Option<Hardware>,
    output: MFT_OUTPUT_STREAM_INFO,
    headers: Headers,
    fps: i64,
    frame: i64,
}

impl Encoder {
    pub(super) fn new(device: &ID3D11Device, size: (u32, u32), fps: u32, bps: u32, hardware: bool) -> Result<Self> {
        let (width, height) = size;
        ensure!(
            width >= 2
                && height >= 2
                && width.is_multiple_of(2)
                && height.is_multiple_of(2)
                && width <= 4096
                && height <= 4096
                && width * height <= 3840 * 2160
                && (30..=240).contains(&fps)
                && bps != 0,
            "invalid H.264 encoder configuration"
        );
        if !hardware {
            // SAFETY: the calling worker has initialized COM for its own thread.
            let transform: IMFTransform =
                unsafe { CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) }
                    .context("the system H.264 encoder is unavailable")?;
            return Self::start(transform, None, size, fps, bps);
        }

        for activation in hardware_encoders(device)? {
            // SAFETY: the activation came from adapter-filtered MFTEnum2.
            let Ok(transform) = (unsafe { activation.ActivateObject::<IMFTransform>() }) else {
                continue;
            };
            let result = Hardware::configure(&transform, device, &activation)
                .and_then(|hw| Self::start(transform, Some(hw), size, fps, bps));
            match result {
                Ok(encoder) => return Ok(encoder),
                Err(error) => {
                    tracing::debug!(%error, "skipping an incompatible hardware H.264 encoder");
                    // SAFETY: the rejected transform is no longer in use.
                    let _ = unsafe { activation.ShutdownObject() };
                }
            }
        }
        bail!("no compatible H.264 hardware encoder on the capture adapter")
    }

    fn start(
        transform: IMFTransform,
        hardware: Option<Hardware>,
        size: (u32, u32),
        fps: u32,
        bps: u32,
    ) -> Result<Self> {
        let codec: ICodecAPI = transform.cast()?;
        // Both flags must be set before the media types. In particular the
        // software MFT can otherwise hold the first four desktop pictures.
        // SAFETY: these attributes belong to the still-unconfigured transform.
        unsafe { transform.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)? };
        set(&codec, &CODECAPI_AVLowLatencyMode, true)?;
        set(
            &codec,
            &CODECAPI_AVEncCommonRateControlMode,
            eAVEncCommonRateControlMode_CBR.0 as u32,
        )?;
        // Baseline itself prohibits B frames. Some hardware does not expose
        // this redundant option; the actual SPS is validated before sending.
        let _ = set(&codec, &CODECAPI_AVEncMPVDefaultBPictureCount, 0u32);
        set(&codec, &CODECAPI_AVEncMPVGOPSize, i32::MAX as u32)
            .or_else(|_| set(&codec, &CODECAPI_AVEncMPVGOPSize, u32::MAX))?;
        // MF_MT_AVG_BITRATE below is authoritative at startup. Some codecs
        // only accept their live rate property once streaming has begun.
        let _ = set(&codec, &CODECAPI_AVEncCommonMeanBitRate, bps);

        let out = media_type(&MFVideoFormat_H264, size, fps)?;
        let input = media_type(&MFVideoFormat_NV12, size, fps)?;
        // SAFETY: H.264 accepts an output type before its input type. Both
        // are live, and this single-stream transform uses stream zero.
        let output = unsafe {
            out.SetUINT32(&MF_MT_AVG_BITRATE, bps)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            transform
                .SetOutputType(0, &out, 0)
                .context("H.264 output type rejected")?;
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, size.0)?;
            input.SetUINT32(&MF_MT_SAMPLE_SIZE, size.0 * size.1 * 3 / 2)?;
            transform
                .SetInputType(0, &input, 0)
                .context("NV12 input type rejected")?;
            let info = transform.GetOutputStreamInfo(0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            info
        };
        tracing::info!(
            hardware = hardware.is_some(),
            width = size.0,
            height = size.1,
            fps,
            bps,
            "H.264 encoder started"
        );
        Ok(Self {
            transform,
            codec,
            hardware,
            output,
            headers: Headers::default(),
            fps: fps.into(),
            frame: 0,
        })
    }

    pub(super) fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        ensure!(bps != 0, "invalid H.264 bitrate");
        set(&self.codec, &CODECAPI_AVEncCommonMeanBitRate, bps).context("live H.264 bitrate change rejected")
    }

    pub(super) fn encode(&mut self, sample: &IMFSample, force_keyframe: bool) -> Result<Vec<u8>> {
        if let Some(hw) = self.hardware.as_mut() {
            hw.wait(true)?;
        }
        let first = self.frame == 0;
        // The first frame always starts a fresh chain, even on encoders
        // which do not accept ForceKeyFrame before the first input.
        if force_keyframe && !first {
            set(&self.codec, &CODECAPI_AVEncVideoForceKeyFrame, 1u32).context("keyframe request rejected")?;
        }
        let time = self.frame * TICKS_PER_SECOND / self.fps;
        let end = (self.frame + 1) * TICKS_PER_SECOND / self.fps;
        // SAFETY: the caller supplies a live NV12 sample for this stream.
        unsafe {
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(end - time)?;
            self.transform
                .ProcessInput(0, sample, 0)
                .context("H.264 input rejected")?;
        }
        let output = self.picture()?;
        if first {
            self.read_headers()?;
        }
        // SAFETY: the contiguous buffer remains locked and live throughout
        // parsing. Only its initialized bytes are borrowed; output owns a copy.
        let data = unsafe {
            let buffer = output.ConvertToContiguousBuffer()?;
            let (mut raw, mut length) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut raw, None, Some(&mut length))?;
            let result = if raw.is_null() || length == 0 {
                Err(anyhow::anyhow!("empty H.264 output"))
            } else {
                let bytes = std::slice::from_raw_parts(raw, length as usize);
                self.headers.access_unit(bytes, first || force_keyframe)
            };
            buffer.Unlock()?;
            result?
        };
        self.frame += 1;
        Ok(data)
    }

    fn read_headers(&mut self) -> Result<()> {
        // SAFETY: query the configured output. GetBlob receives exactly the
        // requested buffer length, checked before allocation.
        unsafe {
            let ty = self.transform.GetOutputCurrentType(0)?;
            match ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                Ok(0) => {}
                Ok(len) => {
                    ensure!(len <= MAX_HEADER, "oversized H.264 sequence header");
                    let mut blob = vec![0; len as usize];
                    ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)?;
                    self.headers.sequence_header(&blob)?;
                }
                Err(e) if e.code() == MF_E_ATTRIBUTENOTFOUND => {} // Inline SPS and PPS.
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn picture(&mut self) -> Result<IMFSample> {
        if let Some(hw) = self.hardware.as_mut() {
            hw.wait(false)?;
        }
        let info = &self.output;
        let supplied = if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0 {
            None
        } else {
            // cbAlignment may be a size or an MF alignment mask. Round up
            // to a power of two and pass the corresponding minus-one mask.
            let alignment = info
                .cbAlignment
                .max(64)
                .checked_next_power_of_two()
                .context("invalid encoder alignment")?;
            let capacity = info.cbSize.max(1024 * 1024);
            // SAFETY: only the codec writes to this fresh aligned buffer.
            unsafe {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateAlignedMemoryBuffer(capacity, alignment - 1)?)?;
                Some(sample)
            }
        };
        let mut slots = [MFT_OUTPUT_DATA_BUFFER {
            pSample: ManuallyDrop::new(supplied),
            ..Default::default()
        }];
        let mut status = 0;
        // SAFETY: one live slot for stream zero. Take both COM references
        // exactly once even when ProcessOutput reports a failure.
        let (result, sample, _events) = unsafe {
            let result = self.transform.ProcessOutput(0, &mut slots, &mut status);
            (
                result,
                ManuallyDrop::take(&mut slots[0].pSample),
                ManuallyDrop::take(&mut slots[0].pEvents),
            )
        };
        result.context("H.264 encoder failed to return the current frame")?;
        let flags = slots[0].dwStatus;
        let no_sample = MFT_OUTPUT_DATA_BUFFER_NO_SAMPLE.0 as u32;
        ensure!(
            flags & no_sample != no_sample && flags & MFT_OUTPUT_DATA_BUFFER_INCOMPLETE.0 as u32 == 0,
            "incomplete H.264 output sample"
        );
        sample.context("missing H.264 output sample")
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the owning worker still has COM and Media Foundation
        // initialized. No queued frames may cross a resize or session end.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(hw) = &self.hardware {
                let _ = hw.activation.ShutdownObject();
            }
        }
    }
}

//! Zero-copy Windows GPU BGRA8 -> NV12 VideoProcessor + Media Foundation H.264 Hardware MFT.
//!
//! Feeds WGC's D3D11 GPU textures directly through a D3D11 VideoProcessor (GPU color-space
//! conversion + high-quality GPU downscaling) into a Windows Media Foundation hardware H.264
//! encoder bound via `IMFDXGIDeviceManager` (automatically selecting NVIDIA NVENC, Intel
//! QuickSync, or AMD AMF matching the capture D3D11 adapter).
//!
//! Produces WebRTC-ready H.264 Constrained Baseline Annex-B access units with guaranteed
//! SPS+PPS before every IDR keyframe, zero B-frames, and low-latency CBR rate control—ready
//! to fan out across multiple `PeerConnection`s via `libwebrtc`'s `PassthroughVideoEncoder`.

use std::mem::ManuallyDrop;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{IUnknown, Interface, GUID, PCWSTR};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Resource,
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_ConstrainedBase,
    ICodecAPI, IMFActivate,
    IMFMediaEventGenerator, IMFMediaType, IMFShutdown, IMFTransform,
    IMFDXGIDeviceManager, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSampleExtension_CleanPoint,
    MFStartup, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, METransformHaveOutput,
    METransformNeedInput, MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_EVENT_FLAG_NO_WAIT,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoIncrementMTAUsage, CoTaskMemFree};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

struct HighResPollTimer(Option<HANDLE>);

// Safety: `HANDLE` is a kernel waitable timer handle only accessed behind `&self` after creation
// and closed once in `Drop`.
unsafe impl Send for HighResPollTimer {}

impl HighResPollTimer {
    fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        Self(handle)
    }

    fn wait_1ms(&self) {
        if let Some(h) = self.0 {
            let due_time: i64 = -10_000; // 1 ms relative in 100-ns units
            let ok = unsafe { SetWaitableTimer(h, &due_time, 0, None, None, false) }.is_ok();
            if ok {
                unsafe {
                    let _ = WaitForSingleObject(h, 5);
                }
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Drop for HighResPollTimer {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

const NV12_RING_LEN: usize = 4;
const ASYNC_POLL_TIMEOUT: Duration = Duration::from_millis(60);

fn ensure_media_foundation_started() -> Result<(), String> {
    static INIT: Once = Once::new();
    static INIT_OK: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.call_once(|| {
        let res = unsafe {
            let _ = CoIncrementMTAUsage();
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| format!("MFStartup failed: {e}"))
        };
        let _ = INIT_OK.set(res);
    });
    INIT_OK
        .get()
        .cloned()
        .unwrap_or_else(|| Err("Media Foundation failed to initialize".to_string()))
}

#[inline]
fn pack_u64(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

/// Information about the probed Windows Media Foundation Hardware H.264 encoder.
#[derive(Debug, Clone)]
pub(crate) struct HwProbeResult {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) friendly_name: String,
    pub(crate) short_badge: String,
}

/// Produces a concise encoder badge from a Windows Media Foundation MFT friendly name.
pub(crate) fn format_hw_encoder_badge(friendly_name: &str) -> String {
    let lower = friendly_name.to_ascii_lowercase();
    if lower.contains("nvidia") || lower.contains("nvenc") {
        "NVENC H.264".to_string()
    } else if lower.contains("intel") || lower.contains("quick sync") || lower.contains("qsv") {
        "QSV H.264".to_string()
    } else if lower.contains("amd") || lower.contains("amf") || lower.contains("radeon") {
        "AMF H.264".to_string()
    } else if friendly_name.trim().is_empty() {
        "H.264 HW".to_string()
    } else {
        friendly_name.trim().to_string()
    }
}

/// A single encoded H.264 Annex-B access unit produced by the hardware encoder.
#[derive(Debug, Clone)]
pub(crate) struct EncodedAccessUnit {
    pub(crate) data: Vec<u8>,
    pub(crate) is_keyframe: bool,
    pub(crate) timestamp_us: i64,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// Output of a single hardware encode attempt, indicating whether the input frame was
/// actually submitted to the MFT (so callers do not consume keyframe/pacer flags on timeout).
pub(crate) struct EncodeOutcome {
    pub(crate) units: Vec<EncodedAccessUnit>,
    pub(crate) submitted: bool,
}

// ---------------------------------------------------------------------------
// H.264 Annex-B NALU parser & SPS/PPS keyframe sanitizer
// ---------------------------------------------------------------------------

/// Tracks the latest H.264 SPS (NALU type 7) and PPS (NALU type 8) parameter sets so every IDR
/// keyframe (NALU type 5) is guaranteed to carry in-band SPS+PPS for late joiners, PLI recovery,
/// and Full<->Light tier switches across Chrome, Edge, Firefox, and Safari decoders.
#[derive(Default)]
pub(crate) struct H264ParameterSetCache {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl H264ParameterSetCache {
    pub(crate) fn clear(&mut self) {
        self.sps = None;
        self.pps = None;
    }

    /// Seeds cached SPS/PPS from an Annex-B byte blob (e.g. `MF_MT_MPEG_SEQUENCE_HEADER`).
    pub(crate) fn ingest_annex_b(&mut self, bytes: &[u8]) {
        for nalu in iter_annex_b_nalus(bytes) {
            if nalu.is_empty() {
                continue;
            }
            match nalu[0] & 0x1F {
                7 => self.sps = Some(nalu.to_vec()),
                8 => self.pps = Some(nalu.to_vec()),
                _ => {}
            }
        }
    }

    /// Inspects an Annex-B access unit, caches any SPS/PPS found, detects IDR frames, and
    /// prepends cached SPS+PPS before any IDR frame that omitted them.
    /// Returns `(final_payload, is_keyframe)`.
    pub(crate) fn normalize_access_unit(
        &mut self,
        payload: Vec<u8>,
        mf_clean_point: bool,
    ) -> (Vec<u8>, bool) {
        let mut has_sps = false;
        let mut has_pps = false;
        let mut has_idr = false;

        for nalu in iter_annex_b_nalus(&payload) {
            if nalu.is_empty() {
                continue;
            }
            match nalu[0] & 0x1F {
                7 => {
                    has_sps = true;
                    self.sps = Some(nalu.to_vec());
                }
                8 => {
                    has_pps = true;
                    self.pps = Some(nalu.to_vec());
                }
                5 => {
                    has_idr = true;
                }
                _ => {}
            }
        }

        let is_keyframe = has_idr || mf_clean_point;
        if is_keyframe && (!has_sps || !has_pps) {
            if let (Some(sps), Some(pps)) = (&self.sps, &self.pps) {
                let mut out = Vec::with_capacity(8 + sps.len() + pps.len() + payload.len());
                if !has_sps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(sps);
                }
                if !has_pps {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(pps);
                }
                out.extend_from_slice(&payload);
                return (out, true);
            }
        }

        (payload, is_keyframe)
    }
}

/// Yields raw NALU slices (without start-code prefixes) from an H.264 Annex-B byte stream.
pub(crate) fn iter_annex_b_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }

    let mut nalus = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (_, payload_start) = starts[idx];
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if payload_start < payload_end {
            nalus.push(&data[payload_start..payload_end]);
        }
    }
    nalus
}

// ---------------------------------------------------------------------------
// D3D11 VideoProcessor: zero-copy GPU BGRA8 -> NV12 + GPU scaling
// ---------------------------------------------------------------------------

struct Nv12SurfaceSlot {
    texture: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
}

/// Converts BGRA8 D3D11 capture textures directly to NV12 D3D11 textures on the GPU
/// (including hardware-accelerated scaling), maintaining a 4-surface ring buffer so the
/// async Media Foundation MFT never races with the next frame's `VideoProcessorBlt`.
pub(crate) struct D3D11Nv12Converter {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    ring: Vec<Nv12SurfaceSlot>,
    next_slot: usize,
    last_slot: Option<usize>,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
}

impl D3D11Nv12Converter {
    pub(crate) fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Self, String> {
        let video_device: ID3D11VideoDevice = device
            .cast()
            .map_err(|e| format!("ID3D11VideoDevice unavailable on capture device: {e}"))?;
        let video_context: ID3D11VideoContext = context
            .cast()
            .map_err(|e| format!("ID3D11VideoContext unavailable on capture context: {e}"))?;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: dst_w,
            OutputHeight: dst_h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };

        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }
            .map_err(|e| format!("CreateVideoProcessorEnumerator failed: {e}"))?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| format!("CreateVideoProcessor failed: {e}"))?;

        // Configure explicit BT.709 RGB-full -> YCbCr-studio color spaces when ID3D11VideoContext1
        // is available so encoded colors match Chrome/Edge/Firefox WebRTC decoders accurately.
        if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
            unsafe {
                vc1.VideoProcessorSetStreamColorSpace1(
                    &processor,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                vc1.VideoProcessorSetOutputColorSpace1(
                    &processor,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
            }
        }

        let src_rect = RECT {
            left: 0,
            top: 0,
            right: src_w as i32,
            bottom: src_h as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: dst_w as i32,
            bottom: dst_h as i32,
        };
        unsafe {
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));
        }

        let nv12_desc = D3D11_TEXTURE2D_DESC {
            Width: dst_w,
            Height: dst_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };

        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };

        let mut ring = Vec::with_capacity(NV12_RING_LEN);
        for _ in 0..NV12_RING_LEN {
            let mut tex: Option<ID3D11Texture2D> = None;
            unsafe { device.CreateTexture2D(&nv12_desc, None, Some(&mut tex)) }
                .map_err(|e| format!("CreateTexture2D(NV12) failed: {e}"))?;
            let texture = tex.ok_or_else(|| "CreateTexture2D(NV12) returned null".to_string())?;
            let resource: ID3D11Resource = texture
                .cast()
                .map_err(|e| format!("NV12 texture cast to ID3D11Resource failed: {e}"))?;
            let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
            unsafe {
                video_device.CreateVideoProcessorOutputView(
                    &resource,
                    &enumerator,
                    &out_view_desc,
                    Some(&mut output_view),
                )
            }
            .map_err(|e| format!("CreateVideoProcessorOutputView failed: {e}"))?;
            let output_view = output_view
                .ok_or_else(|| "CreateVideoProcessorOutputView returned null".to_string())?;
            ring.push(Nv12SurfaceSlot {
                texture,
                output_view,
            });
        }

        Ok(Self {
            video_device,
            video_context,
            enumerator,
            processor,
            ring,
            next_slot: 0,
            last_slot: None,
            src_w,
            src_h,
            dst_w,
            dst_h,
        })
    }

    pub(crate) fn matches(&self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> bool {
        self.src_w == src_w && self.src_h == src_h && self.dst_w == dst_w && self.dst_h == dst_h
    }

    /// Blits `bgra_texture` directly into the next NV12 GPU ring surface and returns a clone of
    /// that NV12 `ID3D11Texture2D` (zero CPU readback).
    pub(crate) fn convert(
        &mut self,
        bgra_texture: &ID3D11Texture2D,
    ) -> Result<ID3D11Texture2D, String> {
        let src_resource: ID3D11Resource = bgra_texture
            .cast()
            .map_err(|e| format!("BGRA texture cast to ID3D11Resource failed: {e}"))?;

        let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };

        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                &src_resource,
                &self.enumerator,
                &in_view_desc,
                Some(&mut input_view),
            )
        }
        .map_err(|e| format!("CreateVideoProcessorInputView failed: {e}"))?;
        let input_view = input_view
            .ok_or_else(|| "CreateVideoProcessorInputView returned null".to_string())?;

        let slot_idx = self.next_slot;
        self.next_slot = (self.next_slot + 1) % self.ring.len();
        let slot = &self.ring[slot_idx];

        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };

        let blt_res = unsafe {
            self.video_context.VideoProcessorBlt(
                &self.processor,
                &slot.output_view,
                0,
                std::slice::from_ref(&stream),
            )
        };

        // Release the ManuallyDrop<Option<ID3D11VideoProcessorInputView>> COM reference explicitly.
        unsafe {
            ManuallyDrop::drop(&mut stream.pInputSurface);
            ManuallyDrop::drop(&mut stream.pInputSurfaceRight);
        }

        blt_res.map_err(|e| format!("VideoProcessorBlt failed: {e}"))?;
        self.last_slot = Some(slot_idx);
        Ok(slot.texture.clone())
    }

    pub(crate) fn last_nv12_texture(&self) -> Option<ID3D11Texture2D> {
        self.last_slot
            .and_then(|idx| self.ring.get(idx))
            .map(|slot| slot.texture.clone())
    }
}

// ---------------------------------------------------------------------------
// Media Foundation Hardware H.264 MFT Encoder
// ---------------------------------------------------------------------------

struct CandidateActivate {
    activate: IMFActivate,
    friendly_name: String,
    matches_luid: bool,
}

fn device_adapter_luid(device: &ID3D11Device) -> Option<u64> {
    let dxgi_device: IDXGIDevice = device.cast().ok()?;
    let adapter = unsafe { dxgi_device.GetAdapter() }.ok()?;
    let desc = unsafe { adapter.GetDesc() }.ok()?;
    Some(pack_u64(desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart))
}

fn read_activate_friendly_name(activate: &IMFActivate) -> String {
    unsafe {
        let Ok(len) = activate.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) else {
            return String::new();
        };
        if len == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        if activate
            .GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None)
            .is_err()
        {
            return String::new();
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }
}

fn enumerate_hw_h264_activates(preferred_luid: Option<u64>) -> Result<Vec<CandidateActivate>, String> {
    ensure_media_foundation_started()?;

    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };

    let mut raw_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&out_info),
            &mut raw_ptr,
            &mut count,
        )
    }
    .map_err(|e| format!("MFTEnumEx(H264 HW) failed: {e}"))?;

    let mut candidates = Vec::with_capacity(count as usize);
    if !raw_ptr.is_null() && count > 0 {
        unsafe {
            let slice = std::slice::from_raw_parts_mut(raw_ptr, count as usize);
            for slot in slice.iter_mut() {
                if let Some(activate) = slot.take() {
                    let friendly_name = read_activate_friendly_name(&activate);
                    let mft_luid = activate.GetUINT64(&MFT_ENUM_ADAPTER_LUID).ok();
                    let matches_luid = matches!(
                        (preferred_luid, mft_luid),
                        (Some(pref), Some(mft)) if pref == mft
                    );
                    candidates.push(CandidateActivate {
                        activate,
                        friendly_name,
                        matches_luid,
                    });
                }
            }
            CoTaskMemFree(Some(raw_ptr.cast()));
        }
    }

    // Prefer hardware MFTs bound to the exact same GPU adapter LUID as the WGC D3D11 device.
    candidates.sort_by_key(|c| !c.matches_luid);
    Ok(candidates)
}

fn set_codec_api_u32(api: &ICodecAPI, key: &GUID, val: u32) {
    let variant = VARIANT::from(val);
    unsafe {
        let _ = api.SetValue(key, &variant);
    }
}

fn set_codec_api_bool(api: &ICodecAPI, key: &GUID, val: bool) {
    let variant = VARIANT::from(val);
    unsafe {
        let _ = api.SetValue(key, &variant);
    }
}

pub(crate) struct MfHwH264Encoder {
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    _dxgi_manager: IMFDXGIDeviceManager,
    mft_provides_samples: bool,
    output_sample_size: u32,
    need_input_count: usize,
    pending_frames: usize,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    friendly_name: String,
    param_cache: H264ParameterSetCache,
    poll_timer: HighResPollTimer,
    shut_down: bool,
}

impl MfHwH264Encoder {
    pub(crate) fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        ensure_media_foundation_started()?;

        // Media Foundation DXGI MFTs require multithread protection on the D3D11 immediate context.
        if let Ok(mt) = context
            .cast::<ID3D11Multithread>()
            .or_else(|_| device.cast::<ID3D11Multithread>())
        {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let preferred_luid = device_adapter_luid(device);
        let candidates = enumerate_hw_h264_activates(preferred_luid)?;
        if candidates.is_empty() {
            return Err("No Windows Media Foundation hardware H.264 encoder MFT found.".to_string());
        }

        let mut last_err = String::from("No compatible hardware H.264 MFT accepted configuration.");
        for cand in candidates {
            match Self::try_open_candidate(
                &cand.activate,
                &cand.friendly_name,
                device,
                width,
                height,
                fps,
                bitrate_bps,
            ) {
                Ok(enc) => return Ok(enc),
                Err(e) => {
                    last_err = format!("{} ({})", cand.friendly_name, e);
                }
            }
        }

        Err(last_err)
    }

    fn try_open_candidate(
        activate: &IMFActivate,
        friendly_name: &str,
        device: &ID3D11Device,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        let mut reset_token: u32 = 0;
        let mut dxgi_manager: Option<IMFDXGIDeviceManager> = None;
        unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager) }
            .map_err(|e| format!("MFCreateDXGIDeviceManager failed: {e}"))?;
        let dxgi_manager = dxgi_manager
            .ok_or_else(|| "MFCreateDXGIDeviceManager returned null".to_string())?;
        let device_unk: IUnknown = device.cast().map_err(|e| format!("device IUnknown: {e}"))?;
        unsafe { dxgi_manager.ResetDevice(&device_unk, reset_token) }
            .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))?;

        let mft: IMFTransform = unsafe { activate.ActivateObject() }
            .map_err(|e| format!("IMFActivate::ActivateObject failed: {e}"))?;

        // Check and unlock asynchronous MFT mode before D3D manager binding.
        let is_async = unsafe {
            mft.GetAttributes()
                .ok()
                .and_then(|attrs| attrs.GetUINT32(&MF_TRANSFORM_ASYNC).ok())
                .unwrap_or(0)
                != 0
        };
        if is_async {
            if let Ok(attrs) = unsafe { mft.GetAttributes() } {
                unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }
                    .map_err(|e| format!("MF_TRANSFORM_ASYNC_UNLOCK failed: {e}"))?;
            }
        }

        let event_gen = if is_async {
            Some(
                mft.cast::<IMFMediaEventGenerator>()
                    .map_err(|e| format!("Async MFT missing IMFMediaEventGenerator: {e}"))?,
            )
        } else {
            None
        };

        // Bind the shared D3D11 DXGI device manager so the MFT encodes directly from VRAM.
        let mgr_raw = dxgi_manager.as_raw() as usize;
        unsafe { mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr_raw) }
            .map_err(|e| format!("MFT_MESSAGE_SET_D3D_MANAGER failed: {e}"))?;

        let codec_api = mft.cast::<ICodecAPI>().ok();
        let clamped_fps = fps.clamp(1, 120);
        let clamped_bps = bitrate_bps.clamp(300_000, 30_000_000);

        // Pre-configure low-latency zero-B-frame settings before media-type negotiation
        // (some NVENC / Intel QSV drivers require LowLatency + B-frame=0 before SetOutputType).
        if let Some(ref api) = codec_api {
            set_codec_api_bool(api, &CODECAPI_AVLowLatencyMode, true);
            set_codec_api_u32(
                api,
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_CBR.0 as u32,
            );
            set_codec_api_u32(api, &CODECAPI_AVEncCommonMeanBitRate, clamped_bps);
            set_codec_api_u32(
                api,
                &CODECAPI_AVEncCommonMaxBitRate,
                (clamped_bps.saturating_mul(3) / 2).min(30_000_000),
            );
            set_codec_api_u32(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            set_codec_api_u32(api, &CODECAPI_AVEncMPVGOPSize, clamped_fps.saturating_mul(4));
            set_codec_api_u32(api, &CODECAPI_AVEncCommonQualityVsSpeed, 33);
        }

        // 1. Set H.264 Output Type FIRST (required by MF H.264 encoders).
        let out_type: IMFMediaType =
            unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType(out): {e}"))?;
        unsafe {
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("out MAJOR_TYPE: {e}"))?;
            out_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(|e| format!("out SUBTYPE: {e}"))?;
            out_type
                .SetUINT32(&MF_MT_AVG_BITRATE, clamped_bps)
                .map_err(|e| format!("out AVG_BITRATE: {e}"))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
                .map_err(|e| format!("out FRAME_SIZE: {e}"))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(clamped_fps, 1))
                .map_err(|e| format!("out FRAME_RATE: {e}"))?;
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| format!("out INTERLACE_MODE: {e}"))?;
            out_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .map_err(|e| format!("out PAR: {e}"))?;
            let _ = out_type.SetUINT32(
                &MF_MT_MPEG2_PROFILE,
                eAVEncH264VProfile_ConstrainedBase.0 as u32,
            );
            if mft.SetOutputType(0, &out_type, 0).is_err() {
                let _ = out_type.SetUINT32(
                    &MF_MT_MPEG2_PROFILE,
                    eAVEncH264VProfile_Base.0 as u32,
                );
                mft.SetOutputType(0, &out_type, 0)
                    .map_err(|e| format!("SetOutputType(H264) failed: {e}"))?;
            }
        }

        // 2. Set NV12 Input Type SECOND.
        let in_type: IMFMediaType =
            unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType(in): {e}"))?;
        unsafe {
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("in MAJOR_TYPE: {e}"))?;
            in_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| format!("in SUBTYPE: {e}"))?;
            in_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
                .map_err(|e| format!("in FRAME_SIZE: {e}"))?;
            in_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(clamped_fps, 1))
                .map_err(|e| format!("in FRAME_RATE: {e}"))?;
            in_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| format!("in INTERLACE_MODE: {e}"))?;
            in_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .map_err(|e| format!("in PAR: {e}"))?;
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("SetInputType(NV12) failed: {e}"))?;
        }

        // Re-apply key ICodecAPI knobs post-media-type (some Intel/AMD MFTs reset them on SetInputType).
        if let Some(ref api) = codec_api {
            set_codec_api_bool(api, &CODECAPI_AVLowLatencyMode, true);
            set_codec_api_u32(api, &CODECAPI_AVEncCommonMeanBitRate, clamped_bps);
            set_codec_api_u32(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
        }

        let stream_info = unsafe { mft.GetOutputStreamInfo(0) }
            .map_err(|e| format!("GetOutputStreamInfo failed: {e}"))?;
        let provide_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_samples = (stream_info.dwFlags & provide_mask) != 0;
        let output_sample_size = stream_info.cbSize.max(1_048_576);

        let mut param_cache = H264ParameterSetCache::default();
        if let Ok(cur_out) = unsafe { mft.GetOutputCurrentType(0) } {
            if let Ok(len) = unsafe { cur_out.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) } {
                if len > 0 {
                    let mut seq = vec![0u8; len as usize];
                    if unsafe { cur_out.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut seq, None) }
                        .is_ok()
                    {
                        param_cache.ingest_annex_b(&seq);
                    }
                }
            }
        }

        unsafe {
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| format!("NOTIFY_BEGIN_STREAMING failed: {e}"))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| format!("NOTIFY_START_OF_STREAM failed: {e}"))?;
        }

        Ok(Self {
            mft,
            event_gen,
            codec_api,
            _dxgi_manager: dxgi_manager,
            mft_provides_samples,
            output_sample_size,
            need_input_count: 0,
            pending_frames: 0,
            width,
            height,
            fps: clamped_fps,
            bitrate_bps: clamped_bps,
            friendly_name: friendly_name.to_string(),
            param_cache,
            poll_timer: HighResPollTimer::new(),
            shut_down: false,
        })
    }

    fn wait_poll_step(&self, started: Instant) {
        if started.elapsed() < Duration::from_micros(1500) {
            std::thread::yield_now();
        } else {
            self.poll_timer.wait_1ms();
        }
    }

    pub(crate) fn friendly_name(&self) -> &str {
        &self.friendly_name
    }

    pub(crate) fn matches(&self, width: u32, height: u32, fps: u32) -> bool {
        self.width == width && self.height == height && self.fps == fps.clamp(1, 120)
    }

    /// Dynamically updates target CBR bitrate via `ICodecAPI` without recreating the encoder.
    pub(crate) fn set_bitrate_bps(&mut self, bitrate_bps: u32) {
        let clamped = bitrate_bps.clamp(300_000, 30_000_000);
        // Ignore tiny fluctuations (< 5%) to avoid thrashing the GPU rate controller.
        let diff = clamped.abs_diff(self.bitrate_bps);
        if diff < self.bitrate_bps / 20 {
            return;
        }
        self.bitrate_bps = clamped;
        if let Some(ref api) = self.codec_api {
            set_codec_api_u32(api, &CODECAPI_AVEncCommonMeanBitRate, clamped);
            set_codec_api_u32(
                api,
                &CODECAPI_AVEncCommonMaxBitRate,
                (clamped.saturating_mul(3) / 2).min(30_000_000),
            );
        }
    }

    fn pull_one_output(&mut self, fallback_ts_us: i64) -> Result<Option<EncodedAccessUnit>, String> {
        let mut sample_opt = None;
        for attempt in 0..2 {
            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(if self.mft_provides_samples {
                    None
                } else {
                    let sample = unsafe { MFCreateSample() }
                        .map_err(|e| format!("MFCreateSample(out) failed: {e}"))?;
                    let mem = unsafe { MFCreateMemoryBuffer(self.output_sample_size) }
                        .map_err(|e| format!("MFCreateMemoryBuffer failed: {e}"))?;
                    unsafe { sample.AddBuffer(&mem) }
                        .map_err(|e| format!("AddBuffer(out) failed: {e}"))?;
                    Some(sample)
                }),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };

            let mut status: u32 = 0;
            let res = unsafe {
                self.mft
                    .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status)
            };

            // Always take ownership of ManuallyDrop COM handles so nothing leaks on any path.
            let taken_sample = unsafe { ManuallyDrop::take(&mut out_buf.pSample) };
            let _events_opt = unsafe { ManuallyDrop::take(&mut out_buf.pEvents) };

            match res {
                Ok(()) => {
                    sample_opt = taken_sample;
                    break;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    return Ok(None);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let new_out = unsafe { self.mft.GetOutputAvailableType(0, 0) }
                        .or_else(|_| unsafe { self.mft.GetOutputCurrentType(0) });
                    if let Ok(out_type) = new_out {
                        let _ = unsafe { self.mft.SetOutputType(0, &out_type, 0) };
                        if let Ok(stream_info) = unsafe { self.mft.GetOutputStreamInfo(0) } {
                            let provide_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                                as u32;
                            self.mft_provides_samples = (stream_info.dwFlags & provide_mask) != 0;
                            self.output_sample_size = stream_info.cbSize.max(1_048_576);
                        }
                        let seq_type = unsafe { self.mft.GetOutputCurrentType(0) }.unwrap_or(out_type);
                        if let Ok(len) = unsafe { seq_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) } {
                            if len > 0 {
                                let mut seq = vec![0u8; len as usize];
                                if unsafe {
                                    seq_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut seq, None)
                                }
                                .is_ok()
                                {
                                    self.param_cache.ingest_annex_b(&seq);
                                }
                            }
                        }
                    }
                    if attempt == 0 {
                        continue;
                    }
                    return Ok(None);
                }
                Err(e) => return Err(format!("ProcessOutput failed: {e}")),
            }
        }

        let Some(sample) = sample_opt else {
            return Ok(None);
        };

        let buf = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| format!("ConvertToContiguousBuffer failed: {e}"))?;

        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut cur_len: u32 = 0;
        unsafe { buf.Lock(&mut ptr, None, Some(&mut cur_len)) }
            .map_err(|e| format!("IMFMediaBuffer::Lock failed: {e}"))?;

        let payload = if !ptr.is_null() && cur_len > 0 {
            unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec()
        } else {
            Vec::new()
        };
        let _ = unsafe { buf.Unlock() };

        if payload.is_empty() {
            return Ok(None);
        }

        let mf_clean_point = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }
            .map(|v| v != 0)
            .unwrap_or(false);
        let ts_us = unsafe { sample.GetSampleTime() }
            .map(|t100ns| t100ns / 10)
            .unwrap_or(fallback_ts_us);

        let (normalized, is_keyframe) = self
            .param_cache
            .normalize_access_unit(payload, mf_clean_point);

        self.pending_frames = self.pending_frames.saturating_sub(1);
        Ok(Some(EncodedAccessUnit {
            data: normalized,
            is_keyframe,
            timestamp_us: ts_us,
            width: self.width,
            height: self.height,
        }))
    }

    fn drain_async_events_nonblocking(
        &mut self,
        fallback_ts_us: i64,
        out: &mut Vec<EncodedAccessUnit>,
    ) -> Result<(), String> {
        let Some(event_gen) = self.event_gen.clone() else {
            return Ok(());
        };
        loop {
            let ev = match unsafe { event_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(e) => return Err(format!("IMFMediaEventGenerator::GetEvent failed: {e}")),
            };
            let ev_type = unsafe { ev.GetType() }.map_err(|e| format!("GetType failed: {e}"))?;
            if ev_type == METransformNeedInput.0 as u32 {
                self.need_input_count += 1;
            } else if ev_type == METransformHaveOutput.0 as u32 {
                if let Some(unit) = self.pull_one_output(fallback_ts_us)? {
                    out.push(unit);
                }
            }
        }
        Ok(())
    }

    /// Drains pending async events and waits until the MFT can accept a new input frame
    /// without exceeding `NV12_RING_LEN` in-flight surfaces.
    fn wait_ready_for_input(
        &mut self,
        fallback_ts_us: i64,
        out: &mut Vec<EncodedAccessUnit>,
    ) -> Result<bool, String> {
        if self.event_gen.is_none() {
            return Ok(true);
        }
        self.drain_async_events_nonblocking(fallback_ts_us, out)?;

        let started = Instant::now();
        let deadline = started + ASYNC_POLL_TIMEOUT;
        while self.need_input_count == 0 || self.pending_frames >= NV12_RING_LEN {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            self.wait_poll_step(started);
            self.drain_async_events_nonblocking(fallback_ts_us, out)?;
        }
        Ok(true)
    }

    fn submit_and_collect(
        &mut self,
        nv12_texture: &ID3D11Texture2D,
        timestamp_us: i64,
        force_keyframe: bool,
        mut produced: Vec<EncodedAccessUnit>,
    ) -> Result<Vec<EncodedAccessUnit>, String> {
        if force_keyframe {
            if let Some(ref api) = self.codec_api {
                set_codec_api_u32(api, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }

        let tex_unk: IUnknown = nv12_texture
            .cast()
            .map_err(|e| format!("NV12 texture IUnknown cast failed: {e}"))?;
        let dxgi_buf =
            unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &tex_unk, 0, false) }
                .map_err(|e| format!("MFCreateDXGISurfaceBuffer failed: {e}"))?;

        let sample =
            unsafe { MFCreateSample() }.map_err(|e| format!("MFCreateSample(in) failed: {e}"))?;
        let dur_100ns = 10_000_000i64 / i64::from(self.fps.max(1));
        unsafe {
            sample
                .AddBuffer(&dxgi_buf)
                .map_err(|e| format!("IMFSample::AddBuffer failed: {e}"))?;
            sample
                .SetSampleTime(timestamp_us.saturating_mul(10))
                .map_err(|e| format!("IMFSample::SetSampleTime failed: {e}"))?;
            sample
                .SetSampleDuration(dur_100ns)
                .map_err(|e| format!("IMFSample::SetSampleDuration failed: {e}"))?;
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("IMFTransform::ProcessInput failed: {e}"))?;
        }

        if self.event_gen.is_some() {
            self.need_input_count = self.need_input_count.saturating_sub(1);
            self.pending_frames += 1;

            // Low-latency HW MFTs usually emit METransformHaveOutput within 1-3 ms.
            // Poll briefly until we get an output OR the MFT asks for another input frame
            // (first frame of a 1-frame-pipelined driver).
            let out_before = produced.len();
            let started = Instant::now();
            let deadline = started + ASYNC_POLL_TIMEOUT;
            loop {
                self.drain_async_events_nonblocking(timestamp_us, &mut produced)?;
                if produced.len() > out_before {
                    break;
                }
                // If the driver requested another input while having only 1 frame in flight,
                // don't burn the whole timeout—return cleanly so the next frame drains it.
                if self.need_input_count > 0 && self.pending_frames <= 1 && !force_keyframe {
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                self.wait_poll_step(started);
            }
        } else {
            self.pending_frames += 1;
            while let Some(unit) = self.pull_one_output(timestamp_us)? {
                produced.push(unit);
            }
        }

        Ok(produced)
    }

    /// Encodes a single VRAM NV12 `ID3D11Texture2D` directly through the hardware H.264 MFT.
    pub(crate) fn encode_surface(
        &mut self,
        nv12_texture: &ID3D11Texture2D,
        timestamp_us: i64,
        force_keyframe: bool,
    ) -> Result<EncodeOutcome, String> {
        let mut produced = Vec::new();
        if !self.wait_ready_for_input(timestamp_us, &mut produced)? {
            return Ok(EncodeOutcome {
                units: produced,
                submitted: false,
            });
        }
        let units = self.submit_and_collect(nv12_texture, timestamp_us, force_keyframe, produced)?;
        Ok(EncodeOutcome {
            units,
            submitted: true,
        })
    }

    pub(crate) fn shutdown(&mut self) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(sd) = self.mft.cast::<IMFShutdown>() {
                let _ = sd.Shutdown();
            }
        }
        self.param_cache.clear();
    }
}

impl Drop for MfHwH264Encoder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Complete per-tier GPU pipeline: BGRA8 -> NV12 -> MF HW H.264 MFT
// ---------------------------------------------------------------------------

/// Owns one GPU encoding tier (e.g. Full or lazy Light): D3D11 VideoProcessor BGRA8->NV12 scaler
/// plus a bound Media Foundation hardware H.264 encoder.
pub(crate) struct HwVideoTierEncoder {
    converter: Option<D3D11Nv12Converter>,
    encoder: Option<MfHwH264Encoder>,
    friendly_name: String,
    last_ts_us: i64,
}

// Safety: `HwVideoTierEncoder` is always accessed strictly under a `Mutex` after
// `ID3D11Multithread::SetMultithreadProtected(true)` has been enabled on the D3D11 context.
unsafe impl Send for HwVideoTierEncoder {}

impl Default for HwVideoTierEncoder {
    fn default() -> Self {
        Self {
            converter: None,
            encoder: None,
            friendly_name: String::new(),
            last_ts_us: 0,
        }
    }
}

impl HwVideoTierEncoder {
    pub(crate) fn clear(&mut self) {
        if let Some(mut enc) = self.encoder.take() {
            enc.shutdown();
        }
        self.converter = None;
        self.last_ts_us = 0;
    }

    pub(crate) fn is_initialized(&self) -> bool {
        self.encoder.is_some() && self.converter.is_some()
    }

    pub(crate) fn friendly_name(&self) -> &str {
        &self.friendly_name
    }

    fn ensure_configured(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        let need_conv = !self
            .converter
            .as_ref()
            .is_some_and(|c| c.matches(src_w, src_h, dst_w, dst_h));
        if need_conv {
            self.converter = Some(D3D11Nv12Converter::new(
                device, context, src_w, src_h, dst_w, dst_h,
            )?);
        }

        let need_enc = !self
            .encoder
            .as_ref()
            .is_some_and(|e| e.matches(dst_w, dst_h, fps));
        if need_enc {
            if let Some(mut old) = self.encoder.take() {
                old.shutdown();
            }
            let enc = MfHwH264Encoder::new(device, context, dst_w, dst_h, fps, bitrate_bps)?;
            self.friendly_name = enc.friendly_name().to_string();
            self.encoder = Some(enc);
        } else if let Some(ref mut enc) = self.encoder {
            enc.set_bitrate_bps(bitrate_bps);
        }
        Ok(())
    }

    /// Blits a WGC BGRA8 GPU texture to NV12 and encodes it via the HW H.264 MFT.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_bgra_texture(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        bgra_texture: &ID3D11Texture2D,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
        bitrate_bps: u32,
        timestamp_us: i64,
        force_keyframe: bool,
    ) -> Result<EncodeOutcome, String> {
        let even_src_w = (src_w & !1).max(2);
        let even_src_h = (src_h & !1).max(2);
        let even_dst_w = (dst_w & !1).max(2);
        let even_dst_h = (dst_h & !1).max(2);

        let was_uninitialized = self.encoder.is_none();
        self.ensure_configured(
            device,
            context,
            even_src_w,
            even_src_h,
            even_dst_w,
            even_dst_h,
            fps,
            bitrate_bps,
        )?;

        // Wait for an available input slot BEFORE VideoProcessorBlt so we never overwrite an
        // NV12 ring surface that the async MFT is still reading.
        let mut produced = Vec::new();
        let ready = self
            .encoder
            .as_mut()
            .unwrap()
            .wait_ready_for_input(timestamp_us, &mut produced)?;
        if !ready {
            return Ok(EncodeOutcome {
                units: produced,
                submitted: false,
            });
        }

        let nv12_tex = self
            .converter
            .as_mut()
            .unwrap()
            .convert(bgra_texture)?;

        let ts = timestamp_us.max(self.last_ts_us.saturating_add(1));
        self.last_ts_us = ts;

        let units = self.encoder.as_mut().unwrap().submit_and_collect(
            &nv12_tex,
            ts,
            force_keyframe || was_uninitialized,
            produced,
        )?;
        Ok(EncodeOutcome {
            units,
            submitted: true,
        })
    }

    /// Re-encodes the latest NV12 surface already sitting in VRAM as a fresh IDR keyframe
    /// (zero CPU readback), used for instant late-join / PLI / tier-switch recovery on static screens.
    pub(crate) fn encode_cached_keyframe(
        &mut self,
        timestamp_us: i64,
        bitrate_bps: u32,
    ) -> Result<EncodeOutcome, String> {
        let Some(nv12_tex) = self
            .converter
            .as_ref()
            .and_then(D3D11Nv12Converter::last_nv12_texture)
        else {
            return Ok(EncodeOutcome {
                units: Vec::new(),
                submitted: false,
            });
        };
        let Some(ref mut enc) = self.encoder else {
            return Ok(EncodeOutcome {
                units: Vec::new(),
                submitted: false,
            });
        };
        enc.set_bitrate_bps(bitrate_bps);
        let ts = timestamp_us.max(self.last_ts_us.saturating_add(1));
        self.last_ts_us = ts;
        enc.encode_surface(&nv12_tex, ts, true)
    }
}

/// Probes once per process whether this Windows machine supports the full zero-copy
/// D3D11 BGRA8 -> VideoProcessor NV12 -> Media Foundation HW H.264 MFT pipeline using the exact
/// same `D3D11_CREATE_DEVICE_BGRA_SUPPORT` device flags that `windows-capture` creates.
pub(crate) fn probe_hw_h264_encoder() -> Option<HwProbeResult> {
    static PROBE: OnceLock<Option<HwProbeResult>> = OnceLock::new();
    PROBE
        .get_or_init(|| run_hw_h264_probe().ok())
        .clone()
}

fn run_hw_h264_probe() -> Result<HwProbeResult, String> {
    ensure_media_foundation_started()?;

    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let mut level = D3D_FEATURE_LEVEL::default();

    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut level),
            Some(&mut context),
        )
    }
    .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

    let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
    let context = context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;

    // Create a small 320x180 BGRA8 GPU texture and verify the full end-to-end GPU pipeline
    // actually produces a valid H.264 Annex-B IDR keyframe with SPS+PPS.
    let bgra_desc = D3D11_TEXTURE2D_DESC {
        Width: 320,
        Height: 180,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut bgra_tex: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&bgra_desc, None, Some(&mut bgra_tex)) }
        .map_err(|e| format!("probe CreateTexture2D(BGRA8) failed: {e}"))?;
    let bgra_tex = bgra_tex.ok_or_else(|| "probe BGRA8 texture null".to_string())?;

    let mut tier = HwVideoTierEncoder::default();
    let mut got_keyframe = false;
    for i in 0..4i64 {
        let outcome = tier.encode_bgra_texture(
            &device,
            &context,
            &bgra_tex,
            320,
            180,
            320,
            180,
            30,
            1_000_000,
            i * 33_333,
            i == 0,
        )?;
        if outcome.units.iter().any(|u| u.is_keyframe && !u.data.is_empty()) {
            got_keyframe = true;
            break;
        }
    }

    let friendly_name = tier.friendly_name().to_string();
    tier.clear();

    if !got_keyframe {
        return Err("Hardware H.264 MFT produced no IDR keyframe during probe.".to_string());
    }

    let short_badge = format_hw_encoder_badge(&friendly_name);
    Ok(HwProbeResult {
        friendly_name,
        short_badge,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_parser_extracts_sps_pps_and_injects_before_bare_idr() {
        let mut cache = H264ParameterSetCache::default();

        // First frame carries 4-byte SPS (0x67), 3-byte PPS (0x68), and 4-byte IDR (0x65).
        let frame1 = vec![
            0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, // SPS
            0, 0, 1, 0x68, 0xce, 0x38, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR
        ];
        let (out1, key1) = cache.normalize_access_unit(frame1.clone(), false);
        assert!(key1);
        assert_eq!(out1, frame1, "already has SPS+PPS, must not duplicate");

        // Regular P-frame (0x41) -> not a keyframe, untouched.
        let p_frame = vec![0, 0, 0, 1, 0x41, 0x9a, 0x01];
        let (out_p, key_p) = cache.normalize_access_unit(p_frame.clone(), false);
        assert!(!key_p);
        assert_eq!(out_p, p_frame);

        // Bare IDR without SPS/PPS -> cached SPS+PPS must be prepended.
        let bare_idr = vec![0, 0, 0, 1, 0x65, 0xaa, 0xbb];
        let (out_idr, key_idr) = cache.normalize_access_unit(bare_idr, true);
        assert!(key_idr);
        let nalus = iter_annex_b_nalus(&out_idr);
        assert_eq!(nalus.len(), 3);
        assert_eq!(nalus[0][0] & 0x1F, 7); // SPS
        assert_eq!(nalus[1][0] & 0x1F, 8); // PPS
        assert_eq!(nalus[2][0] & 0x1F, 5); // IDR
    }

    #[test]
    fn hw_encoder_badge_formats_vendor_names_cleanly() {
        assert_eq!(
            format_hw_encoder_badge("NVIDIA H.264 Encoder MFT"),
            "NVENC H.264"
        );
        assert_eq!(
            format_hw_encoder_badge("Intel® Quick Sync Video H.264 Encoder MFT"),
            "QSV H.264"
        );
        assert_eq!(
            format_hw_encoder_badge("AMD H264 Hardware MFT Encoder"),
            "AMF H.264"
        );
    }

    #[test]
    fn live_hw_h264_probe_and_downscale_encode_if_gpu_present() {
        let Some(probe) = probe_hw_h264_encoder() else {
            // Headless / software-only CI runners without a GPU HW MFT cleanly skip.
            eprintln!("No Windows HW H.264 MFT available on this host; skipping live GPU test.");
            return;
        };
        eprintln!(
            "Probed Windows HW H.264 MFT: {} (badge: {})",
            probe.friendly_name, probe.short_badge
        );

        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .expect("D3D11CreateDevice");
        }
        let device = device.unwrap();
        let context = context.unwrap();

        // Simulate 1920x1080 BGRA8 WGC frame downscaled on GPU to 1280x720 NV12 -> H.264.
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1920,
            Height: 1080,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut bgra_tex: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut bgra_tex)) }.unwrap();
        let bgra_tex = bgra_tex.unwrap();

        let mut tier = HwVideoTierEncoder::default();
        let mut total_units = 0usize;
        let mut keyframes = 0usize;
        for i in 0..8i64 {
            let bitrate = if i < 4 { 3_000_000 } else { 1_500_000 };
            let outcome = tier
                .encode_bgra_texture(
                    &device,
                    &context,
                    &bgra_tex,
                    1920,
                    1080,
                    1280,
                    720,
                    30,
                    bitrate,
                    i * 33_333,
                    i == 0 || i == 5,
                )
                .expect("encode_bgra_texture");
            for u in outcome.units {
                total_units += 1;
                assert_eq!((u.width, u.height), (1280, 720));
                if u.is_keyframe {
                    keyframes += 1;
                    let nalus = iter_annex_b_nalus(&u.data);
                    assert!(nalus.iter().any(|n| (n[0] & 0x1F) == 7), "IDR missing SPS");
                    assert!(nalus.iter().any(|n| (n[0] & 0x1F) == 8), "IDR missing PPS");
                    assert!(nalus.iter().any(|n| (n[0] & 0x1F) == 5), "IDR missing slice");
                }
            }
        }
        assert!(total_units >= 4, "expected encoded frames, got {total_units}");
        assert!(keyframes >= 1, "expected at least 1 keyframe, got {keyframes}");

        // Verify cached VRAM NV12 surface re-encodes a fresh keyframe on demand (static screen).
        let cached = tier
            .encode_cached_keyframe(1_000_000, 1_500_000)
            .expect("encode_cached_keyframe");
        assert!(
            !cached.units.is_empty(),
            "cached VRAM keyframe re-encode should emit an access unit"
        );
        tier.clear();
    }
}

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use libwebrtc::video_frame::{EncodedFrameType, EncodedVideoCodec, EncodedVideoFrame};
use libwebrtc::video_source::native::NativeVideoSource;
use libwebrtc::video_source::VideoResolution;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

use super::capture::{
    compute_light_tier_dimensions, compute_scaled_dimensions, CaptureLimits, CaptureMetrics,
};
use super::hw_encoder::{EncodeOutcome, EncodedAccessUnit, HwVideoTierEncoder};
use super::staging_pipeline::KeepaliveSignal;

// ---------------------------------------------------------------------------
// Zero-copy GPU single-encode + lazy Light tier coordinator (Phase 1 & 2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HwVideoTier {
    Full,
    Light,
}

pub(crate) struct CachedVramFrame {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

pub(crate) struct HwGpuState {
    pub(crate) cached_bgra: Option<CachedVramFrame>,
    pub(crate) full_encoder: HwVideoTierEncoder,
    pub(crate) light_encoder: HwVideoTierEncoder,
    multithread_checked: bool,
    pub(crate) multithread_enabled: bool,
}

// Safety: All D3D11 / Media Foundation objects inside `HwGpuState` are accessed strictly under
// `HwCaptureCoordinator::gpu` mutex protection, and cross-thread access from the keepalive thread
// is only permitted once `ID3D11Multithread::SetMultithreadProtected(true)` is confirmed active.
unsafe impl Send for HwGpuState {}

impl Default for HwGpuState {
    fn default() -> Self {
        Self {
            cached_bgra: None,
            full_encoder: HwVideoTierEncoder::default(),
            light_encoder: HwVideoTierEncoder::default(),
            multithread_checked: false,
            multithread_enabled: false,
        }
    }
}

impl HwGpuState {
    pub(crate) fn clear(&mut self) {
        self.full_encoder.clear();
        self.light_encoder.clear();
        self.cached_bgra = None;
        self.multithread_checked = false;
        self.multithread_enabled = false;
    }

    pub(crate) fn ensure_multithread(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) {
        if self.multithread_checked {
            return;
        }
        let mt = context
            .cast::<ID3D11Multithread>()
            .or_else(|_| device.cast::<ID3D11Multithread>());
        if let Ok(mt) = mt {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
                self.multithread_enabled = mt.GetMultithreadProtected().as_bool();
            }
        }
        self.multithread_checked = true;
    }

    /// Copies the latest WGC BGRA8 texture into a 1-slot VRAM-resident texture (~0.03 ms GPU,
    /// zero CPU readback) so late joiners, PLI requests, and lazy Light-tier activations can
    /// produce an immediate IDR keyframe even when the desktop is 100% static.
    pub(crate) fn update_vram_bgra(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_tex: &ID3D11Texture2D,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) {
        let needs_alloc = !self.cached_bgra.as_ref().is_some_and(|c| {
            c.width == width && c.height == height && c.format == format
        });
        if needs_alloc {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            if unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }.is_ok() {
                if let Some(texture) = tex {
                    self.cached_bgra = Some(CachedVramFrame {
                        device: device.clone(),
                        context: context.clone(),
                        texture,
                        width,
                        height,
                        format,
                    });
                }
            }
        }
        if let Some(ref cached) = self.cached_bgra {
            unsafe {
                context.CopyResource(&cached.texture, src_tex);
            }
        }
    }
}

pub(crate) fn push_encoded_units(source: &NativeVideoSource, units: &[EncodedAccessUnit]) -> usize {
    let mut pushed = 0usize;
    for unit in units {
        if unit.data.is_empty() {
            continue;
        }
        let frame = EncodedVideoFrame {
            codec: EncodedVideoCodec::H264,
            payload: &unit.data,
            timestamp_us: unit.timestamp_us,
            frame_type: if unit.is_keyframe {
                EncodedFrameType::Key
            } else {
                EncodedFrameType::Delta
            },
            resolution: VideoResolution {
                width: unit.width,
                height: unit.height,
            },
            frame_metadata: None,
        };
        if source.capture_encoded_frame(&frame) {
            pushed += 1;
        }
    }
    pushed
}

/// Coordinates zero-copy GPU encoding across the Full tier and the lazily created Light tier,
/// fanning out pre-encoded H.264 access units to all viewers sharing each tier.
pub(crate) struct HwCaptureCoordinator {
    pub(crate) full_source: NativeVideoSource,
    pub(crate) light_source: NativeVideoSource,
    pub(crate) full_viewers: AtomicUsize,
    pub(crate) light_viewers: AtomicUsize,
    pub(crate) full_bitrate_kbps: AtomicU32,
    pub(crate) light_bitrate_kbps: AtomicU32,
    pub(crate) full_force_keyframe: AtomicBool,
    pub(crate) light_force_keyframe: AtomicBool,
    pub(crate) full_encoder_open: AtomicBool,
    pub(crate) light_encoder_open: AtomicBool,
    pub(crate) light_disabled: AtomicBool,
    pub(crate) full_last_encoded_ms: AtomicU64,
    pub(crate) light_last_encoded_ms: AtomicU64,
    pub(crate) keepalive_signal: Arc<KeepaliveSignal>,
    pub(crate) encoder_badge: String,
    pub(crate) gpu: Mutex<HwGpuState>,
}

impl HwCaptureCoordinator {
    pub(crate) fn new(
        full_source: NativeVideoSource,
        light_source: NativeVideoSource,
        full_bitrate_kbps: u32,
        light_bitrate_kbps: u32,
        keepalive_signal: Arc<KeepaliveSignal>,
        encoder_badge: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            full_source,
            light_source,
            full_viewers: AtomicUsize::new(0),
            light_viewers: AtomicUsize::new(0),
            full_bitrate_kbps: AtomicU32::new(full_bitrate_kbps),
            light_bitrate_kbps: AtomicU32::new(light_bitrate_kbps),
            full_force_keyframe: AtomicBool::new(false),
            light_force_keyframe: AtomicBool::new(false),
            full_encoder_open: AtomicBool::new(false),
            light_encoder_open: AtomicBool::new(false),
            light_disabled: AtomicBool::new(false),
            full_last_encoded_ms: AtomicU64::new(0),
            light_last_encoded_ms: AtomicU64::new(0),
            keepalive_signal,
            encoder_badge,
            gpu: Mutex::new(HwGpuState::default()),
        })
    }

    pub(crate) fn is_light_disabled(&self) -> bool {
        self.light_disabled.load(Ordering::Acquire)
    }

    pub(crate) fn clear(&self) {
        self.full_encoder_open.store(false, Ordering::SeqCst);
        self.light_encoder_open.store(false, Ordering::SeqCst);
        self.light_disabled.store(false, Ordering::Release);
        self.full_last_encoded_ms.store(0, Ordering::Relaxed);
        self.light_last_encoded_ms.store(0, Ordering::Relaxed);
        if let Ok(mut gpu) = self.gpu.lock() {
            gpu.clear();
        }
    }

    pub(crate) fn active_tier_count(&self) -> u8 {
        let mut n = 0u8;
        if self.full_encoder_open.load(Ordering::Relaxed)
            && self.full_viewers.load(Ordering::Relaxed) > 0
        {
            n += 1;
        }
        if self.light_encoder_open.load(Ordering::Relaxed)
            && self.light_viewers.load(Ordering::Relaxed) > 0
        {
            n += 1;
        }
        n
    }

    pub(crate) fn request_keyframe(&self, tier: HwVideoTier) {
        match tier {
            HwVideoTier::Full => self.full_force_keyframe.store(true, Ordering::Release),
            HwVideoTier::Light => self.light_force_keyframe.store(true, Ordering::Release),
        }
        self.keepalive_signal.notify();
    }

    pub(crate) fn set_tier_viewers(&self, full_count: usize, light_count: usize) {
        let prev_full = self.full_viewers.swap(full_count, Ordering::SeqCst);
        let prev_light = self.light_viewers.swap(light_count, Ordering::SeqCst);
        let need_wake = (prev_full == 0 && full_count > 0)
            || (prev_light == 0 && light_count > 0)
            || (prev_full > 0 && full_count == 0 && self.full_encoder_open.load(Ordering::Relaxed))
            || (prev_light > 0
                && light_count == 0
                && self.light_encoder_open.load(Ordering::Relaxed));
        if need_wake {
            if prev_full == 0 && full_count > 0 {
                self.full_force_keyframe.store(true, Ordering::Release);
            }
            if prev_light == 0 && light_count > 0 {
                self.light_force_keyframe.store(true, Ordering::Release);
            }
            self.keepalive_signal.notify();
        }
    }

    /// Periodic keepalive & static-screen keyframe/teardown pump called on the keepalive thread.
    /// Lock-free when no keyframe is requested and no idle tier encoder needs teardown.
    pub(crate) fn service_keepalive(&self, limits: &CaptureLimits, metrics: &CaptureMetrics) {
        let full_v = self.full_viewers.load(Ordering::Relaxed);
        let light_v = self.light_viewers.load(Ordering::Relaxed);

        let full_teardown = full_v == 0 && self.full_encoder_open.load(Ordering::Relaxed);
        let light_teardown = light_v == 0 && self.light_encoder_open.load(Ordering::Relaxed);

        let full_kf = full_v > 0
            && (self.full_force_keyframe.load(Ordering::Acquire)
                || self.full_source.take_keyframe_request()
                || self.full_last_encoded_ms.load(Ordering::Relaxed) == 0);
        let light_kf = light_v > 0
            && !self.is_light_disabled()
            && (self.light_force_keyframe.load(Ordering::Acquire)
                || self.light_source.take_keyframe_request()
                || self.light_last_encoded_ms.load(Ordering::Relaxed) == 0);

        // Drain rate-control requests so libwebrtc's internal flags stay clean
        // (tier bitrate decisions are driven per-viewer in `broadcaster.rs`).
        let _ = self.full_source.take_rate_control_request();
        let _ = self.light_source.take_rate_control_request();

        if !full_teardown && !light_teardown && !full_kf && !light_kf {
            return;
        }

        let Ok(mut gpu) = self.gpu.lock() else {
            return;
        };

        // Never touch D3D11/MF objects cross-thread if ID3D11Multithread is not confirmed enabled;
        // preserve keyframe requests so the WGC capture thread handles them instead.
        if !gpu.multithread_enabled {
            if full_kf {
                self.full_force_keyframe.store(true, Ordering::Release);
            }
            if light_kf {
                self.light_force_keyframe.store(true, Ordering::Release);
            }
            return;
        }

        if full_teardown {
            gpu.full_encoder.clear();
            self.full_encoder_open.store(false, Ordering::Release);
            self.full_last_encoded_ms.store(0, Ordering::Relaxed);
        }
        if light_teardown {
            gpu.light_encoder.clear();
            self.light_encoder_open.store(false, Ordering::Release);
            self.light_last_encoded_ms.store(0, Ordering::Relaxed);
        }

        let max_w = limits.max_width.load(Ordering::Relaxed);
        let max_h = limits.max_height.load(Ordering::Relaxed);
        let target_fps = limits.max_fps.load(Ordering::Relaxed).clamp(1, 120);
        let light_fps = target_fps.min(30);

        if full_kf {
            self.full_force_keyframe.store(false, Ordering::Release);
            let full_bps = self
                .full_bitrate_kbps
                .load(Ordering::Relaxed)
                .clamp(500, 25_000)
                * 1000;
            let ts_us = metrics.elapsed_us();
            let outcome_res = if let Some(ref cached) = gpu.cached_bgra {
                let (full_w, full_h) =
                    compute_scaled_dimensions(cached.width, cached.height, max_w, max_h);
                let device = cached.device.clone();
                let context = cached.context.clone();
                let tex = cached.texture.clone();
                let cw = cached.width;
                let ch = cached.height;
                gpu.full_encoder.encode_bgra_texture(
                    &device, &context, &tex, cw, ch, full_w, full_h, target_fps, full_bps, ts_us,
                    true,
                )
            } else if gpu.full_encoder.is_initialized() {
                gpu.full_encoder.encode_cached_keyframe(ts_us, full_bps)
            } else {
                Ok(EncodeOutcome {
                    units: Vec::new(),
                    submitted: false,
                })
            };
            match outcome_res {
                Ok(outcome) => {
                    if gpu.full_encoder.is_initialized() {
                        self.full_encoder_open.store(true, Ordering::Release);
                    }
                    if push_encoded_units(&self.full_source, &outcome.units) > 0 {
                        let now_ms = metrics.elapsed_ms().max(1);
                        self.full_last_encoded_ms.store(now_ms, Ordering::Relaxed);
                        metrics.last_frame_epoch_ms.store(now_ms, Ordering::Relaxed);
                        if let Some(u) = outcome.units.last() {
                            metrics.last_width.store(u.width, Ordering::Relaxed);
                            metrics.last_height.store(u.height, Ordering::Relaxed);
                        }
                    }
                    if !outcome.submitted {
                        self.full_force_keyframe.store(true, Ordering::Release);
                    }
                }
                Err(_) => {
                    gpu.full_encoder.clear();
                    self.full_encoder_open.store(false, Ordering::Release);
                    self.full_last_encoded_ms.store(0, Ordering::Relaxed);
                    self.full_force_keyframe.store(true, Ordering::Release);
                }
            }
        }

        if light_kf {
            self.light_force_keyframe.store(false, Ordering::Release);
            let light_bps = self
                .light_bitrate_kbps
                .load(Ordering::Relaxed)
                .clamp(500, 5_000)
                * 1000;
            let ts_us = metrics.elapsed_us();
            let outcome_res = if let Some(ref cached) = gpu.cached_bgra {
                let (full_w, full_h) =
                    compute_scaled_dimensions(cached.width, cached.height, max_w, max_h);
                let (light_w, light_h) = compute_light_tier_dimensions(full_w, full_h);
                let device = cached.device.clone();
                let context = cached.context.clone();
                let tex = cached.texture.clone();
                let cw = cached.width;
                let ch = cached.height;
                gpu.light_encoder.encode_bgra_texture(
                    &device, &context, &tex, cw, ch, light_w, light_h, light_fps, light_bps, ts_us,
                    true,
                )
            } else if gpu.light_encoder.is_initialized() {
                gpu.light_encoder.encode_cached_keyframe(ts_us, light_bps)
            } else {
                Ok(EncodeOutcome {
                    units: Vec::new(),
                    submitted: false,
                })
            };
            match outcome_res {
                Ok(outcome) => {
                    if gpu.light_encoder.is_initialized() {
                        self.light_encoder_open.store(true, Ordering::Release);
                    }
                    if push_encoded_units(&self.light_source, &outcome.units) > 0 {
                        let now_ms = metrics.elapsed_ms().max(1);
                        self.light_last_encoded_ms.store(now_ms, Ordering::Relaxed);
                    }
                    if !outcome.submitted {
                        self.light_force_keyframe.store(true, Ordering::Release);
                    }
                }
                Err(_) => {
                    gpu.light_encoder.clear();
                    self.light_encoder_open.store(false, Ordering::Release);
                    self.light_last_encoded_ms.store(0, Ordering::Relaxed);
                    self.light_force_keyframe.store(true, Ordering::Release);
                }
            }
        }
    }
}

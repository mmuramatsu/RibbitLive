use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

/// Keeps the process-wide COM/WinRT Multi-Threaded Apartment (MTA) reference count >= 1
/// for the lifetime of the application so `windows-rs`'s global `FactoryCache` activation
/// factories are never unloaded when individual WGC/WASAPI worker threads exit.
fn ensure_process_winrt_mta() {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        let _ = CoIncrementMTAUsage();
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    });
}

use libwebrtc::video_frame::I420Buffer;
use libwebrtc::video_source::native::NativeVideoSource;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use super::hw_coordinator::{push_encoded_units, HwCaptureCoordinator};
use super::sources::ResolvedCaptureTarget;
use super::staging_pipeline::{
    LastFrameCache, PendingSlot, SharedStagingPipeline, STAGING_RING_LEN,
};

/// Computes aspect-ratio-preserving even dimensions bounded by `(max_w, max_h)`.
/// A `0` in `max_w` or `max_h` disables scaling (native resolution).
pub fn compute_scaled_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let even_w = (src_w & !1).max(2);
    let even_h = (src_h & !1).max(2);

    if max_w == 0 || max_h == 0 || (even_w <= max_w && even_h <= max_h) {
        return (even_w, even_h);
    }

    let scale_w = f64::from(max_w) / f64::from(even_w);
    let scale_h = f64::from(max_h) / f64::from(even_h);
    let scale = scale_w.min(scale_h).min(1.0);

    let dst_w = (((f64::from(even_w) * scale).floor() as u32) & !1).max(2);
    let dst_h = (((f64::from(even_h) * scale).floor() as u32) & !1).max(2);
    (dst_w, dst_h)
}

/// Computes Light-tier target dimensions for a given Full-tier output resolution:
/// - Streams above 720p (1080p, 1440p, 4K) scale cleanly down to fit within 1280x720.
/// - Streams already <= 720p scale to ~2/3 (floored at >= 640x360) so Light always saves bitrate.
pub fn compute_light_tier_dimensions(full_w: u32, full_h: u32) -> (u32, u32) {
    let fw = (full_w & !1).max(2);
    let fh = (full_h & !1).max(2);
    if fw > 1280 || fh > 720 {
        return compute_scaled_dimensions(fw, fh, 1280, 720);
    }
    if fw <= 640 && fh <= 360 {
        return (fw, fh);
    }
    let target_w = (((fw * 2 + 2) / 3).max(640).min(fw) + 1) & !1;
    let target_h = (((fh * 2 + 2) / 3).max(360).min(fh) + 1) & !1;
    compute_scaled_dimensions(fw, fh, target_w.min(fw), target_h.min(fh))
}

#[derive(Debug, Clone)]
pub struct CaptureLimits {
    pub max_width: Arc<AtomicU32>,
    pub max_height: Arc<AtomicU32>,
    pub max_fps: Arc<AtomicU32>,
}

impl CaptureLimits {
    pub fn new(max_width: u32, max_height: u32, max_fps: u32) -> Self {
        Self {
            max_width: Arc::new(AtomicU32::new(max_width)),
            max_height: Arc::new(AtomicU32::new(max_height)),
            max_fps: Arc::new(AtomicU32::new(max_fps.clamp(1, 120))),
        }
    }

    pub fn update(&self, max_width: u32, max_height: u32, max_fps: u32) {
        self.max_width.store(max_width, Ordering::Relaxed);
        self.max_height.store(max_height, Ordering::Relaxed);
        self.max_fps.store(max_fps.clamp(1, 120), Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
pub struct CaptureMetrics {
    pub frames_captured: Arc<AtomicU64>,
    pub buf_total_us: Arc<AtomicU64>,
    pub yuv_total_us: Arc<AtomicU64>,
    pub gpu_encode_total_us: Arc<AtomicU64>,
    pub last_width: Arc<AtomicU32>,
    pub last_height: Arc<AtomicU32>,
    pub last_raw_width: Arc<AtomicU32>,
    pub last_raw_height: Arc<AtomicU32>,
    pub last_frame_epoch_ms: Arc<AtomicU64>,
    pub epoch: Instant,
}

impl CaptureMetrics {
    pub fn new() -> Self {
        Self {
            frames_captured: Arc::new(AtomicU64::new(0)),
            buf_total_us: Arc::new(AtomicU64::new(0)),
            yuv_total_us: Arc::new(AtomicU64::new(0)),
            gpu_encode_total_us: Arc::new(AtomicU64::new(0)),
            last_width: Arc::new(AtomicU32::new(0)),
            last_height: Arc::new(AtomicU32::new(0)),
            last_raw_width: Arc::new(AtomicU32::new(0)),
            last_raw_height: Arc::new(AtomicU32::new(0)),
            last_frame_epoch_ms: Arc::new(AtomicU64::new(0)),
            epoch: Instant::now(),
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    pub fn elapsed_us(&self) -> i64 {
        self.epoch.elapsed().as_micros() as i64
    }
}

type OnClosedCallback = Arc<dyn Fn() + Send + Sync>;

const MAX_CONSECUTIVE_FRAME_ERRORS: u32 = 60;
const IDLE_FRAME_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) enum CapturePipeline {
    Raw {
        source: NativeVideoSource,
        last_frame: Arc<Mutex<LastFrameCache>>,
        active_video_viewers: Arc<AtomicUsize>,
        staging: SharedStagingPipeline,
    },
    HwEncoded(Arc<HwCaptureCoordinator>),
}

impl CapturePipeline {
    fn clear(&self) {
        match self {
            Self::Raw { staging, .. } => staging.clear(),
            Self::HwEncoded(hw) => hw.clear(),
        }
    }
}

struct HandlerFlags {
    pipeline: CapturePipeline,
    limits: CaptureLimits,
    metrics: CaptureMetrics,
    intentional_stop: Arc<AtomicBool>,
    on_closed: OnClosedCallback,
}

struct RibbitFrameHandler {
    pipeline: CapturePipeline,
    limits: CaptureLimits,
    metrics: CaptureMetrics,
    intentional_stop: Arc<AtomicBool>,
    on_closed: OnClosedCallback,
    last_sent: Option<Instant>,
    last_light_sent: Option<Instant>,
    last_idle_refresh: Option<Instant>,
    primed_source: bool,
    consecutive_errors: u32,
    light_consecutive_errors: u32,
}

impl GraphicsCaptureApiHandler for RibbitFrameHandler {
    type Flags = HandlerFlags;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self {
            pipeline: ctx.flags.pipeline,
            limits: ctx.flags.limits,
            metrics: ctx.flags.metrics,
            intentional_stop: ctx.flags.intentional_stop,
            on_closed: ctx.flags.on_closed,
            last_sent: None,
            last_light_sent: None,
            last_idle_refresh: None,
            primed_source: false,
            consecutive_errors: 0,
            light_consecutive_errors: 0,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        if self.intentional_stop.load(Ordering::Relaxed) {
            return Ok(());
        }

        let pipeline = self.pipeline.clone();
        match pipeline {
            CapturePipeline::Raw {
                source,
                last_frame,
                active_video_viewers,
                staging,
            } => self.handle_raw_frame(
                frame,
                capture_control,
                &source,
                &last_frame,
                &active_video_viewers,
                &staging,
            ),
            CapturePipeline::HwEncoded(hw) => self.handle_hw_frame(frame, capture_control, &hw),
        }
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.pipeline.clear();
        if !self.intentional_stop.load(Ordering::SeqCst) {
            (self.on_closed)();
        }
        Ok(())
    }
}

impl RibbitFrameHandler {
    fn handle_hw_frame(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
        hw: &HwCaptureCoordinator,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let w = frame.width();
        let h = frame.height();
        if w < 2 || h < 2 {
            return Ok(());
        }

        let now = Instant::now();
        let max_w = self.limits.max_width.load(Ordering::Relaxed);
        let max_h = self.limits.max_height.load(Ordering::Relaxed);
        let target_fps = self.limits.max_fps.load(Ordering::Relaxed).clamp(1, 120);
        let light_fps = target_fps.min(30);
        let (full_w, full_h) = compute_scaled_dimensions(w, h, max_w, max_h);

        // Keep raw & expected output dims fresh even during 0-viewer standby so UI never stalls at 0x0.
        self.metrics.last_raw_width.store(w, Ordering::Relaxed);
        self.metrics.last_raw_height.store(h, Ordering::Relaxed);
        if self.metrics.last_width.load(Ordering::Relaxed) == 0 {
            self.metrics.last_width.store(full_w, Ordering::Relaxed);
            self.metrics.last_height.store(full_h, Ordering::Relaxed);
        }

        let full_viewers = hw.full_viewers.load(Ordering::Relaxed);
        let light_viewers = hw.light_viewers.load(Ordering::Relaxed);

        if full_viewers == 0 && light_viewers == 0 {
            // Standby: tear down any open HW encode sessions and refresh 1-slot VRAM BGRA at 1 fps
            // (0% CPU, ~0.03 ms VRAM-to-VRAM copy) so first viewer gets an instant keyframe.
            let need_idle_copy = self
                .last_idle_refresh
                .is_none_or(|prev| now.duration_since(prev) >= IDLE_FRAME_REFRESH_INTERVAL);
            let need_teardown = hw.full_encoder_open.load(Ordering::Relaxed)
                || hw.light_encoder_open.load(Ordering::Relaxed);
            if need_idle_copy || need_teardown {
                if let Ok(mut gpu) = hw.gpu.lock() {
                    gpu.ensure_multithread(frame.device(), frame.device_context());
                    if hw.full_encoder_open.swap(false, Ordering::Release) {
                        gpu.full_encoder.clear();
                        hw.full_last_encoded_ms.store(0, Ordering::Relaxed);
                    }
                    if hw.light_encoder_open.swap(false, Ordering::Release) {
                        gpu.light_encoder.clear();
                        hw.light_last_encoded_ms.store(0, Ordering::Relaxed);
                    }
                    if need_idle_copy {
                        gpu.update_vram_bgra(
                            frame.device(),
                            frame.device_context(),
                            frame.as_raw_texture(),
                            w,
                            h,
                            frame.desc().Format,
                        );
                        self.last_idle_refresh = Some(now);
                        self.metrics.last_width.store(full_w, Ordering::Relaxed);
                        self.metrics.last_height.store(full_h, Ordering::Relaxed);
                    }
                }
            }
            return Ok(());
        }

        let full_min_interval = Duration::from_micros((900_000 / u64::from(target_fps)).max(1));
        let light_min_interval = Duration::from_micros((900_000 / u64::from(light_fps)).max(1));

        let full_kf_pending = full_viewers > 0
            && (hw.full_force_keyframe.load(Ordering::Acquire)
                || hw.full_source.take_keyframe_request());
        let light_kf_pending = light_viewers > 0
            && (hw.light_force_keyframe.load(Ordering::Acquire)
                || hw.light_source.take_keyframe_request());

        let encode_full = full_viewers > 0
            && (full_kf_pending
                || self
                    .last_sent
                    .is_none_or(|prev| now.duration_since(prev) >= full_min_interval));
        let encode_light = light_viewers > 0
            && !hw.is_light_disabled()
            && (light_kf_pending
                || self
                    .last_light_sent
                    .is_none_or(|prev| now.duration_since(prev) >= light_min_interval));

        if !encode_full && !encode_light {
            return Ok(());
        }

        let now_ms = self.metrics.elapsed_ms().max(1);
        let t_enc_start = Instant::now();

        let mut pushed_total = 0usize;
        let mut full_failed = false;

        if let Ok(mut gpu) = hw.gpu.lock() {
            let ts_us = self.metrics.elapsed_us();
            gpu.ensure_multithread(frame.device(), frame.device_context());

            // Lazily release whichever tier has zero active viewers.
            if full_viewers == 0 && hw.full_encoder_open.swap(false, Ordering::Release) {
                gpu.full_encoder.clear();
                hw.full_last_encoded_ms.store(0, Ordering::Relaxed);
            }
            if (light_viewers == 0 || hw.is_light_disabled())
                && hw.light_encoder_open.swap(false, Ordering::Release)
            {
                gpu.light_encoder.clear();
                hw.light_last_encoded_ms.store(0, Ordering::Relaxed);
            }

            // Keep 1-slot VRAM BGRA current for instant static-screen IDR or lazy tier activation.
            gpu.update_vram_bgra(
                frame.device(),
                frame.device_context(),
                frame.as_raw_texture(),
                w,
                h,
                frame.desc().Format,
            );

            if encode_full {
                let took_flag = hw.full_force_keyframe.swap(false, Ordering::AcqRel);
                let force_kf = full_kf_pending || took_flag;
                let full_bps = hw
                    .full_bitrate_kbps
                    .load(Ordering::Relaxed)
                    .clamp(500, 25_000)
                    * 1000;
                match gpu.full_encoder.encode_bgra_texture(
                    frame.device(),
                    frame.device_context(),
                    frame.as_raw_texture(),
                    w,
                    h,
                    full_w,
                    full_h,
                    target_fps,
                    full_bps,
                    ts_us,
                    force_kf,
                ) {
                    Ok(outcome) => {
                        self.consecutive_errors = 0;
                        hw.full_encoder_open.store(true, Ordering::Release);
                        if outcome.submitted {
                            self.last_sent = Some(now);
                        } else if force_kf {
                            hw.full_force_keyframe.store(true, Ordering::Release);
                        }
                        let pushed = push_encoded_units(&hw.full_source, &outcome.units);
                        if pushed > 0 {
                            hw.full_last_encoded_ms.store(now_ms, Ordering::Relaxed);
                            pushed_total += pushed;
                        }
                    }
                    Err(_) => {
                        full_failed = true;
                        gpu.full_encoder.clear();
                        gpu.cached_bgra = None;
                        hw.full_encoder_open.store(false, Ordering::Release);
                        hw.full_last_encoded_ms.store(0, Ordering::Relaxed);
                        if force_kf {
                            hw.full_force_keyframe.store(true, Ordering::Release);
                        }
                    }
                }
            }

            if encode_light {
                let took_flag = hw.light_force_keyframe.swap(false, Ordering::AcqRel);
                let force_kf = light_kf_pending || took_flag;
                let (light_w, light_h) = compute_light_tier_dimensions(full_w, full_h);
                let light_bps = hw
                    .light_bitrate_kbps
                    .load(Ordering::Relaxed)
                    .clamp(500, 5_000)
                    * 1000;
                match gpu.light_encoder.encode_bgra_texture(
                    frame.device(),
                    frame.device_context(),
                    frame.as_raw_texture(),
                    w,
                    h,
                    light_w,
                    light_h,
                    light_fps,
                    light_bps,
                    ts_us,
                    force_kf,
                ) {
                    Ok(outcome) => {
                        self.light_consecutive_errors = 0;
                        hw.light_encoder_open.store(true, Ordering::Release);
                        if outcome.submitted {
                            self.last_light_sent = Some(now);
                        } else if force_kf {
                            hw.light_force_keyframe.store(true, Ordering::Release);
                        }
                        let pushed = push_encoded_units(&hw.light_source, &outcome.units);
                        if pushed > 0 {
                            hw.light_last_encoded_ms.store(now_ms, Ordering::Relaxed);
                            pushed_total += pushed;
                        }
                    }
                    Err(_) => {
                        // Isolate Light-tier failures (e.g., GPU HW session limit) so Full stays healthy.
                        gpu.light_encoder.clear();
                        hw.light_encoder_open.store(false, Ordering::Release);
                        hw.light_last_encoded_ms.store(0, Ordering::Relaxed);
                        self.light_consecutive_errors += 1;
                        if self.light_consecutive_errors >= 3 {
                            hw.light_disabled.store(true, Ordering::Release);
                            hw.keepalive_signal.notify();
                        } else if force_kf {
                            hw.light_force_keyframe.store(true, Ordering::Release);
                        }
                    }
                }
            }
        }

        if pushed_total > 0 {
            let t_enc = t_enc_start.elapsed();
            self.metrics.last_width.store(full_w, Ordering::Relaxed);
            self.metrics.last_height.store(full_h, Ordering::Relaxed);
            self.metrics
                .last_frame_epoch_ms
                .store(now_ms, Ordering::Relaxed);
            self.metrics.frames_captured.fetch_add(1, Ordering::Relaxed);
            self.metrics
                .gpu_encode_total_us
                .fetch_add(t_enc.as_micros() as u64, Ordering::Relaxed);
        }

        if full_failed {
            self.consecutive_errors += 1;
            if self.consecutive_errors >= MAX_CONSECUTIVE_FRAME_ERRORS {
                capture_control.stop();
                if !self.intentional_stop.swap(true, Ordering::SeqCst) {
                    (self.on_closed)();
                }
            }
        }

        Ok(())
    }

    fn handle_raw_frame(
        &mut self,
        frame: &mut Frame,
        capture_control: InternalCaptureControl,
        source: &NativeVideoSource,
        last_frame: &Mutex<LastFrameCache>,
        active_video_viewers: &AtomicUsize,
        staging: &SharedStagingPipeline,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let now = Instant::now();
        let has_active_viewers = active_video_viewers.load(Ordering::Relaxed) > 0;
        let is_idle_refresh = if has_active_viewers {
            let target_fps = self.limits.max_fps.load(Ordering::Relaxed).clamp(1, 120);
            // Apply a slight 10% tolerance so a 60 Hz monitor (~16.67 ms) never drops every
            // other frame due to minor timer jitter.
            let min_interval = Duration::from_micros((900_000 / u64::from(target_fps)).max(1));
            if let Some(prev) = self.last_sent {
                if now.duration_since(prev) < min_interval {
                    return Ok(());
                }
            }
            self.last_sent = Some(now);
            false
        } else if !self.primed_source {
            // Capture one initial frame even at 0 viewers so `NativeVideoSource::capture_frame()`
            // runs once (terminating libwebrtc's 10 fps black raw_keepalive_task) and seeds
            // `last_frame` + dimensions for the UI and first joining viewer.
            self.last_idle_refresh = Some(now);
            false
        } else {
            // Zero active viewers: skip GPU readback & YUV conversion except a 1 fps standby
            // refresh of `last_frame` so newly joining viewers see an up-to-date frame immediately.
            if let Some(prev_idle) = self.last_idle_refresh {
                if now.duration_since(prev_idle) < IDLE_FRAME_REFRESH_INTERVAL {
                    return Ok(());
                }
            }
            self.last_idle_refresh = Some(now);
            // Do not touch `last_sent` while idle so the first frame after a viewer joins is
            // never throttled by the FPS pacer.
            true
        };

        let w = frame.width();
        let h = frame.height();
        if w < 2 || h < 2 {
            return Ok(());
        }

        let max_w = self.limits.max_width.load(Ordering::Relaxed);
        let max_h = self.limits.max_height.load(Ordering::Relaxed);
        let force_sync = is_idle_refresh || !self.primed_source;
        let captured_us = self.metrics.elapsed_us();
        let captured_epoch_ms = self.metrics.elapsed_ms().max(1);

        struct ConvertedFrame {
            buffer: I420Buffer,
            dst_w: u32,
            dst_h: u32,
            raw_w: u32,
            raw_h: u32,
            seq: u64,
            timestamp_us: i64,
            t_buf: Duration,
            t_yuv: Duration,
        }

        let readback_outcome: windows::core::Result<Option<ConvertedFrame>> = (|| {
            let Ok(mut pipe) = staging.inner.lock() else {
                return Ok(None);
            };
            pipe.ensure_ring(
                frame.device(),
                frame.device_context(),
                w,
                h,
                frame.desc().Format,
            )?;

            // Only leave a pending slot for cross-thread keepalive flushing when ID3D11Multithread
            // protection is confirmed active on the immediate context.
            let synchronous_readback = force_sync || !pipe.multithread_enabled;
            let write_idx = pipe.write_idx;
            let seq = pipe.alloc_seq();

            let t_copy_start = Instant::now();
            unsafe {
                frame
                    .device_context()
                    .CopyResource(&pipe.slots[write_idx], frame.as_raw_texture());
                if !synchronous_readback {
                    // WGC's standalone D3D11 device has no Present() call to flush queued commands.
                    // Flush once per pipelined frame so the GPU DMA transfer starts immediately
                    // rather than stalling inside the next frame's Map().
                    frame.device_context().Flush();
                }
            }
            let t_copy = t_copy_start.elapsed();

            if synchronous_readback {
                // Single-frame prime, 1 fps idle refresh, or non-multithread fallback:
                // read back immediately with no pending slot so `last_frame` updates right away.
                pipe.pending = None;
                staging
                    .pending_copied_epoch_ms
                    .store(0, Ordering::Release);
                pipe.write_idx = (write_idx + 1) % STAGING_RING_LEN;
                let (buf, dst_w, dst_h, t_map, t_yuv) =
                    pipe.readback_and_convert(write_idx, w, h, max_w, max_h)?;
                Ok(Some(ConvertedFrame {
                    buffer: buf,
                    dst_w,
                    dst_h,
                    raw_w: w,
                    raw_h: h,
                    seq,
                    timestamp_us: captured_us,
                    t_buf: t_copy + t_map,
                    t_yuv,
                }))
            } else {
                // Pipelined 2-slot ring (#6): read back the *previous* slot (already completed
                // by the GPU one frame ago) while this frame's CopyResource runs asynchronously.
                let prev = pipe.pending.replace(PendingSlot {
                    slot_idx: write_idx,
                    width: w,
                    height: h,
                    seq,
                    captured_timestamp_us: captured_us,
                    copied_at: now,
                });
                let prev_epoch = staging
                    .pending_copied_epoch_ms
                    .swap(captured_epoch_ms, Ordering::Release);
                if prev_epoch == 0 {
                    // Transitioned idle -> pending: wake keepalive immediately so a single click
                    // or keystroke flushes after 40 ms instead of waiting up to 500 ms.
                    staging.keepalive_signal.notify();
                }
                pipe.write_idx = (write_idx + 1) % STAGING_RING_LEN;

                if let Some(prev_slot) = prev {
                    let (buf, dst_w, dst_h, t_map, t_yuv) = pipe.readback_and_convert(
                        prev_slot.slot_idx,
                        prev_slot.width,
                        prev_slot.height,
                        max_w,
                        max_h,
                    )?;
                    Ok(Some(ConvertedFrame {
                        buffer: buf,
                        dst_w,
                        dst_h,
                        raw_w: prev_slot.width,
                        raw_h: prev_slot.height,
                        seq: prev_slot.seq,
                        timestamp_us: prev_slot.captured_timestamp_us,
                        t_buf: t_copy + t_map,
                        t_yuv,
                    }))
                } else {
                    Ok(None)
                }
            }
        })();

        let converted = match readback_outcome {
            Ok(Some(res)) => {
                self.consecutive_errors = 0;
                res
            }
            Ok(None) => {
                self.consecutive_errors = 0;
                return Ok(());
            }
            Err(_) => {
                // Transient D3D11 readback errors (TDR, UAC prompts, display mode switches):
                // drop the staging ring immediately so the next frame recreates it cleanly.
                staging.clear();
                self.consecutive_errors += 1;
                if self.consecutive_errors >= MAX_CONSECUTIVE_FRAME_ERRORS {
                    capture_control.stop();
                    if !self.intentional_stop.swap(true, Ordering::SeqCst) {
                        (self.on_closed)();
                    }
                }
                return Ok(());
            }
        };

        let should_push = !is_idle_refresh || !self.primed_source;
        let delivered = if let Ok(mut cached) = last_frame.lock() {
            cached.commit_frame(
                converted.seq,
                converted.timestamp_us,
                converted.buffer,
                should_push.then_some(source),
            )
        } else {
            false
        };
        if delivered {
            if should_push {
                self.primed_source = true;
            }
            self.metrics
                .last_width
                .store(converted.dst_w, Ordering::Relaxed);
            self.metrics
                .last_height
                .store(converted.dst_h, Ordering::Relaxed);
            self.metrics
                .last_raw_width
                .store(converted.raw_w, Ordering::Relaxed);
            self.metrics
                .last_raw_height
                .store(converted.raw_h, Ordering::Relaxed);
            self.metrics
                .last_frame_epoch_ms
                .store(self.metrics.elapsed_ms(), Ordering::Relaxed);
            self.metrics.frames_captured.fetch_add(1, Ordering::Relaxed);
            self.metrics
                .buf_total_us
                .fetch_add(converted.t_buf.as_micros() as u64, Ordering::Relaxed);
            self.metrics
                .yuv_total_us
                .fetch_add(converted.t_yuv.as_micros() as u64, Ordering::Relaxed);
        }

        Ok(())
    }
}

pub struct CaptureSession {
    control: Option<CaptureControl<RibbitFrameHandler, Box<dyn std::error::Error + Send + Sync>>>,
    pipeline: CapturePipeline,
    intentional_stop: Arc<AtomicBool>,
}

fn resolve_wgc_capabilities(
    wgc_interval: Duration,
) -> (
    CursorCaptureSettings,
    DrawBorderSettings,
    MinimumUpdateIntervalSettings,
) {
    let cursor = if GraphicsCaptureApi::is_cursor_settings_supported().unwrap_or(false) {
        CursorCaptureSettings::WithCursor
    } else {
        CursorCaptureSettings::Default
    };

    // Removing the yellow capture border requires Windows 11 (GraphicsCaptureSession.IsBorderRequired).
    // Fall back to Default on Windows 10 so native capture still runs without WebView2's popup.
    let draw_border = if GraphicsCaptureApi::is_border_settings_supported().unwrap_or(false) {
        DrawBorderSettings::WithoutBorder
    } else {
        DrawBorderSettings::Default
    };

    // GraphicsCaptureSession.MinUpdateInterval requires Windows 11 24H2 (Build 26100+).
    // On older Windows 10 / Windows 11 builds, fall back to Default and let our software pacer
    // in `on_frame_arrived` enforce target FPS.
    let min_interval = if GraphicsCaptureApi::is_minimum_update_interval_supported().unwrap_or(false)
    {
        MinimumUpdateIntervalSettings::Custom(wgc_interval)
    } else {
        MinimumUpdateIntervalSettings::Default
    };

    (cursor, draw_border, min_interval)
}

impl CaptureSession {
    pub(crate) fn start(
        target: &ResolvedCaptureTarget,
        pipeline: CapturePipeline,
        limits: CaptureLimits,
        metrics: CaptureMetrics,
        on_closed: OnClosedCallback,
    ) -> Result<Self, String> {
        ensure_process_winrt_mta();
        pipeline.clear();
        let target_fps = limits.max_fps.load(Ordering::Relaxed).clamp(1, 120);
        // Set WGC minimum update interval slightly below target frame interval so
        // software pacing owns exact target FPS and live FPS upgrades work cleanly.
        let wgc_interval = Duration::from_micros(1_000_000 / u64::from(target_fps.max(60)));
        let (cursor_settings, draw_border_settings, min_interval_settings) =
            resolve_wgc_capabilities(wgc_interval);
        let intentional_stop = Arc::new(AtomicBool::new(false));

        let flags = HandlerFlags {
            pipeline: pipeline.clone(),
            limits,
            metrics,
            intentional_stop: Arc::clone(&intentional_stop),
            on_closed,
        };

        let control = match target {
            ResolvedCaptureTarget::Monitor { hmonitor_raw, .. } => {
                let monitor = Monitor::from_raw_hmonitor(*hmonitor_raw as *mut c_void);
                let settings = Settings::new(
                    monitor,
                    cursor_settings,
                    draw_border_settings,
                    SecondaryWindowSettings::Default,
                    min_interval_settings,
                    DirtyRegionSettings::Default,
                    ColorFormat::Bgra8,
                    flags,
                );
                RibbitFrameHandler::start_free_threaded(settings)
                    .map_err(|e| format!("Failed to start monitor capture: {e}"))?
            }
            ResolvedCaptureTarget::Window { hwnd_raw, .. } => {
                let window = Window::from_raw_hwnd(*hwnd_raw as *mut c_void);
                let settings = Settings::new(
                    window,
                    cursor_settings,
                    draw_border_settings,
                    SecondaryWindowSettings::Default,
                    min_interval_settings,
                    DirtyRegionSettings::Default,
                    ColorFormat::Bgra8,
                    flags,
                );
                RibbitFrameHandler::start_free_threaded(settings)
                    .map_err(|e| format!("Failed to start window capture: {e}"))?
            }
        };

        Ok(Self {
            control: Some(control),
            pipeline,
            intentional_stop,
        })
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.intentional_stop.store(true, Ordering::SeqCst);
        if let Some(control) = self.control.take() {
            let _ = control.stop();
        }
        // Release D3D11 staging textures / GPU encoders immediately once WGC stops.
        self.pipeline.clear();
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_dimensions_preserve_aspect_and_stay_even() {
        assert_eq!(compute_scaled_dimensions(1920, 1080, 1920, 1080), (1920, 1080));
        assert_eq!(compute_scaled_dimensions(2560, 1440, 1920, 1080), (1920, 1080));
        assert_eq!(compute_scaled_dimensions(1680, 1050, 1920, 1080), (1680, 1050));
        // Odd dimensions become even
        assert_eq!(compute_scaled_dimensions(1365, 767, 1920, 1080), (1364, 766));
        // Ultrawide constrained by width
        assert_eq!(compute_scaled_dimensions(3440, 1440, 1920, 1080), (1920, 802));
        // Native (0 = no downscale)
        assert_eq!(compute_scaled_dimensions(2560, 1440, 0, 0), (2560, 1440));
    }

    #[test]
    fn light_tier_dimensions_scale_down_cleanly_for_high_and_low_res() {
        assert_eq!(compute_light_tier_dimensions(3840, 2160), (1280, 720));
        assert_eq!(compute_light_tier_dimensions(2560, 1440), (1280, 720));
        assert_eq!(compute_light_tier_dimensions(1920, 1080), (1280, 720));
        assert_eq!(compute_light_tier_dimensions(1280, 720), (852, 480));
        assert_eq!(compute_light_tier_dimensions(640, 360), (640, 360));
    }
}

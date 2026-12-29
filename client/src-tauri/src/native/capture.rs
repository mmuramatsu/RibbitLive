use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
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

use libwebrtc::native::yuv_helper;
use libwebrtc::video_frame::{I420Buffer, VideoFrame, VideoRotation};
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

use super::sources::ResolvedCaptureTarget;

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
const STAGING_RING_LEN: usize = 2;
pub(crate) const PENDING_FLUSH_DELAY: Duration = Duration::from_millis(40);

/// RAII guard that maps a D3D11 staging texture for CPU read-only access and guarantees
/// `Unmap` on drop (even on early returns or panics).
struct MappedReadGuard<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
    mapped: D3D11_MAPPED_SUBRESOURCE,
}

impl<'a> MappedReadGuard<'a> {
    fn map(
        context: &'a ID3D11DeviceContext,
        texture: &'a ID3D11Texture2D,
    ) -> windows::core::Result<Self> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context.Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        Ok(Self {
            context,
            texture,
            mapped,
        })
    }

    fn row_pitch(&self) -> u32 {
        self.mapped.RowPitch
    }

    fn as_slice(&self, even_w: u32, even_h: u32) -> Option<&[u8]> {
        if self.mapped.pData.is_null() || self.mapped.RowPitch < even_w.saturating_mul(4) {
            return None;
        }
        let byte_len = (even_h as usize).checked_mul(self.mapped.RowPitch as usize)?;
        Some(unsafe { std::slice::from_raw_parts(self.mapped.pData.cast::<u8>(), byte_len) })
    }
}

impl Drop for MappedReadGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.context.Unmap(self.texture, 0);
        }
    }
}

struct PendingSlot {
    slot_idx: usize,
    width: u32,
    height: u32,
    copied_at: Instant,
}

/// Owns the reusable 2-slot D3D11 staging texture ring (#6) and persistent full-resolution
/// pre-scale `I420Buffer` scratch buffer (#8). All D3D11 context operations are serialized
/// behind the owning `Mutex` AND protected with `ID3D11Multithread::SetMultithreadProtected(true)`.
struct StagingPipeline {
    context: Option<ID3D11DeviceContext>,
    slots: Vec<ID3D11Texture2D>,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    write_idx: usize,
    pending: Option<PendingSlot>,
    scratch_i420: Option<(u32, u32, I420Buffer)>,
    multithread_enabled: bool,
}

// Safety: `ID3D11DeviceContext` and `ID3D11Texture2D` are accessed strictly under `Mutex`
// protection after enabling `ID3D11Multithread::SetMultithreadProtected(true)` on the device.
unsafe impl Send for StagingPipeline {}

impl Default for StagingPipeline {
    fn default() -> Self {
        Self {
            context: None,
            slots: Vec::new(),
            width: 0,
            height: 0,
            format: DXGI_FORMAT(0),
            write_idx: 0,
            pending: None,
            scratch_i420: None,
            multithread_enabled: false,
        }
    }
}

impl StagingPipeline {
    fn clear(&mut self) {
        self.pending = None;
        self.write_idx = 0;
        self.slots.clear();
        self.context = None;
        self.width = 0;
        self.height = 0;
        self.format = DXGI_FORMAT(0);
        self.scratch_i420 = None;
        self.multithread_enabled = false;
    }

    fn ensure_ring(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<()> {
        if !self.multithread_enabled {
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                unsafe {
                    let _ = mt.SetMultithreadProtected(true);
                }
            }
            self.multithread_enabled = true;
        }

        if self.slots.len() == STAGING_RING_LEN
            && self.width == width
            && self.height == height
            && self.format == format
            && self.context.is_some()
        {
            return Ok(());
        }

        self.pending = None;
        self.write_idx = 0;
        self.slots.clear();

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
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut new_slots = Vec::with_capacity(STAGING_RING_LEN);
        for _ in 0..STAGING_RING_LEN {
            let mut tex: Option<ID3D11Texture2D> = None;
            unsafe {
                device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            }
            let tex = tex.ok_or_else(|| {
                windows::core::Error::from(windows::Win32::Foundation::E_FAIL)
            })?;
            new_slots.push(tex);
        }

        self.slots = new_slots;
        self.context = Some(context.clone());
        self.width = width;
        self.height = height;
        self.format = format;
        Ok(())
    }

    fn readback_and_convert(
        &mut self,
        slot_idx: usize,
        raw_w: u32,
        raw_h: u32,
        max_w: u32,
        max_h: u32,
    ) -> windows::core::Result<(I420Buffer, u32, u32, Duration, Duration)> {
        let even_w = raw_w & !1;
        let even_h = raw_h & !1;

        let t0 = Instant::now();
        let context = self.context.as_ref().ok_or_else(|| {
            windows::core::Error::from(windows::Win32::Foundation::E_POINTER)
        })?;
        let texture = self.slots.get(slot_idx).ok_or_else(|| {
            windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG)
        })?;
        let mapped = MappedReadGuard::map(context, texture)?;
        let row_pitch = mapped.row_pitch();
        let raw = mapped.as_slice(even_w, even_h).ok_or_else(|| {
            windows::core::Error::from(windows::Win32::Foundation::E_POINTER)
        })?;
        let t_map = t0.elapsed();

        let t1 = Instant::now();
        let (final_buf, dst_w, dst_h) = convert_bgra_to_i420(
            &mut self.scratch_i420,
            raw,
            row_pitch,
            even_w,
            even_h,
            max_w,
            max_h,
        );
        drop(mapped);
        let t_yuv = t1.elapsed();

        Ok((final_buf, dst_w, dst_h, t_map, t_yuv))
    }
}

/// Converts BGRA8 pixels to an immutable output `I420Buffer`.
/// When downscaling (`dst != even`), reuses `scratch_i420` across frames (100% race-free because
/// the scratch buffer never leaves this function) and allocates only the smaller output buffer.
fn convert_bgra_to_i420(
    scratch_i420: &mut Option<(u32, u32, I420Buffer)>,
    raw: &[u8],
    row_pitch: u32,
    even_w: u32,
    even_h: u32,
    max_w: u32,
    max_h: u32,
) -> (I420Buffer, u32, u32) {
    let (dst_w, dst_h) = compute_scaled_dimensions(even_w, even_h, max_w, max_h);
    if dst_w != even_w || dst_h != even_h {
        let needs_alloc = match scratch_i420 {
            Some((sw, sh, _)) => *sw != even_w || *sh != even_h,
            None => true,
        };
        if needs_alloc {
            *scratch_i420 = Some((even_w, even_h, I420Buffer::new(even_w, even_h)));
        }
        let (_, _, scratch) = scratch_i420.as_mut().unwrap();
        let (sy, su, sv) = scratch.strides();
        {
            let (dy, du, dv) = scratch.data_mut();
            // On little-endian x86_64, libyuv's ARGB byte order is [B, G, R, A] == BGRA8.
            yuv_helper::argb_to_i420(
                raw,
                row_pitch,
                dy,
                sy,
                du,
                su,
                dv,
                sv,
                even_w as i32,
                even_h as i32,
            );
        }
        let scaled = scratch.scale(dst_w as i32, dst_h as i32);
        (scaled, dst_w, dst_h)
    } else {
        // Release any stale downscale scratch buffer when running at native resolution.
        if scratch_i420.is_some() {
            *scratch_i420 = None;
        }
        let mut i420 = I420Buffer::new(even_w, even_h);
        let (sy, su, sv) = i420.strides();
        {
            let (dy, du, dv) = i420.data_mut();
            yuv_helper::argb_to_i420(
                raw,
                row_pitch,
                dy,
                sy,
                du,
                su,
                dv,
                sv,
                even_w as i32,
                even_h as i32,
            );
        }
        (i420, dst_w, dst_h)
    }
}

/// Shared handle allowing the capture handler and static-screen keepalive thread to coordinate
/// the 2-slot D3D11 staging ring and flush the final frame when WGC goes quiet.
#[derive(Clone)]
pub(crate) struct SharedStagingPipeline {
    inner: Arc<Mutex<StagingPipeline>>,
    has_pending: Arc<AtomicBool>,
}

impl SharedStagingPipeline {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(StagingPipeline::default())),
            has_pending: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.has_pending.load(Ordering::Relaxed)
    }

    pub(crate) fn clear(&self) {
        self.has_pending.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.lock() {
            guard.clear();
        }
    }

    /// Flushes the final pending staging slot if WGC has not delivered a newer frame for at least
    /// `stale_after`, ensuring static screens (e.g., after a click or scroll ends) never miss
    /// their last frame while active motion remains completely stall-free.
    pub(crate) fn flush_if_stale(
        &self,
        stale_after: Duration,
        source: &NativeVideoSource,
        limits: &CaptureLimits,
        metrics: &CaptureMetrics,
        last_frame: &Mutex<Option<VideoFrame<I420Buffer>>>,
    ) -> bool {
        if !self.has_pending.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(mut pipe) = self.inner.lock() else {
            return false;
        };
        let Some(pending) = pipe.pending.as_ref() else {
            self.has_pending.store(false, Ordering::Relaxed);
            return false;
        };
        if pending.copied_at.elapsed() < stale_after {
            return false;
        }

        let pending = pipe.pending.take().unwrap();
        self.has_pending.store(false, Ordering::Relaxed);

        let max_w = limits.max_width.load(Ordering::Relaxed);
        let max_h = limits.max_height.load(Ordering::Relaxed);
        match pipe.readback_and_convert(
            pending.slot_idx,
            pending.width,
            pending.height,
            max_w,
            max_h,
        ) {
            Ok((final_buf, dst_w, dst_h, t_map, t_yuv)) => {
                drop(pipe);
                let vf = VideoFrame {
                    rotation: VideoRotation::VideoRotation0,
                    timestamp_us: metrics.elapsed_us(),
                    frame_metadata: None,
                    buffer: final_buf,
                };
                source.capture_frame(&vf);
                if let Ok(mut cached) = last_frame.lock() {
                    *cached = Some(vf);
                }
                metrics.last_width.store(dst_w, Ordering::Relaxed);
                metrics.last_height.store(dst_h, Ordering::Relaxed);
                metrics.last_raw_width.store(pending.width, Ordering::Relaxed);
                metrics.last_raw_height.store(pending.height, Ordering::Relaxed);
                metrics
                    .last_frame_epoch_ms
                    .store(metrics.elapsed_ms(), Ordering::Relaxed);
                metrics.frames_captured.fetch_add(1, Ordering::Relaxed);
                metrics
                    .buf_total_us
                    .fetch_add(t_map.as_micros() as u64, Ordering::Relaxed);
                metrics
                    .yuv_total_us
                    .fetch_add(t_yuv.as_micros() as u64, Ordering::Relaxed);
                true
            }
            Err(_) => false,
        }
    }
}

struct HandlerFlags {
    source: NativeVideoSource,
    limits: CaptureLimits,
    metrics: CaptureMetrics,
    last_frame: Arc<Mutex<Option<VideoFrame<I420Buffer>>>>,
    active_video_viewers: Arc<AtomicUsize>,
    staging: SharedStagingPipeline,
    intentional_stop: Arc<AtomicBool>,
    on_closed: OnClosedCallback,
}

struct RibbitFrameHandler {
    source: NativeVideoSource,
    limits: CaptureLimits,
    metrics: CaptureMetrics,
    last_frame: Arc<Mutex<Option<VideoFrame<I420Buffer>>>>,
    active_video_viewers: Arc<AtomicUsize>,
    staging: SharedStagingPipeline,
    intentional_stop: Arc<AtomicBool>,
    on_closed: OnClosedCallback,
    last_sent: Option<Instant>,
    last_idle_refresh: Option<Instant>,
    primed_source: bool,
    consecutive_errors: u32,
}

impl GraphicsCaptureApiHandler for RibbitFrameHandler {
    type Flags = HandlerFlags;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self {
            source: ctx.flags.source,
            limits: ctx.flags.limits,
            metrics: ctx.flags.metrics,
            last_frame: ctx.flags.last_frame,
            active_video_viewers: ctx.flags.active_video_viewers,
            staging: ctx.flags.staging,
            intentional_stop: ctx.flags.intentional_stop,
            on_closed: ctx.flags.on_closed,
            last_sent: None,
            last_idle_refresh: None,
            primed_source: false,
            consecutive_errors: 0,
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

        let now = Instant::now();
        let has_active_viewers = self.active_video_viewers.load(Ordering::Relaxed) > 0;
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
        let synchronous_readback = is_idle_refresh || !self.primed_source;

        let readback_outcome: windows::core::Result<
            Option<(I420Buffer, u32, u32, Duration, Duration)>,
        > = (|| {
            let Ok(mut pipe) = self.staging.inner.lock() else {
                return Ok(None);
            };
            pipe.ensure_ring(
                frame.device(),
                frame.device_context(),
                w,
                h,
                frame.desc().Format,
            )?;

            let write_idx = pipe.write_idx;
            let t_copy_start = Instant::now();
            unsafe {
                frame
                    .device_context()
                    .CopyResource(&pipe.slots[write_idx], frame.as_raw_texture());
            }
            let t_copy = t_copy_start.elapsed();

            if synchronous_readback {
                // Single-frame prime or 1 fps idle refresh: read back immediately with no
                // pending slot so `last_frame` is updated right away.
                pipe.pending = None;
                self.staging.has_pending.store(false, Ordering::Relaxed);
                pipe.write_idx = (write_idx + 1) % STAGING_RING_LEN;
                let (buf, dst_w, dst_h, t_map, t_yuv) =
                    pipe.readback_and_convert(write_idx, w, h, max_w, max_h)?;
                Ok(Some((buf, dst_w, dst_h, t_copy + t_map, t_yuv)))
            } else {
                // Pipelined 2-slot ring (#6): read back the *previous* slot (already completed
                // by the GPU one frame ago) while this frame's CopyResource runs asynchronously.
                let prev = pipe.pending.replace(PendingSlot {
                    slot_idx: write_idx,
                    width: w,
                    height: h,
                    copied_at: now,
                });
                self.staging.has_pending.store(true, Ordering::Relaxed);
                pipe.write_idx = (write_idx + 1) % STAGING_RING_LEN;

                if let Some(prev_slot) = prev {
                    let (buf, dst_w, dst_h, t_map, t_yuv) = pipe.readback_and_convert(
                        prev_slot.slot_idx,
                        prev_slot.width,
                        prev_slot.height,
                        max_w,
                        max_h,
                    )?;
                    Ok(Some((buf, dst_w, dst_h, t_copy + t_map, t_yuv)))
                } else {
                    Ok(None)
                }
            }
        })();

        let (final_buf, dst_w, dst_h, t_buf, t_yuv) = match readback_outcome {
            Ok(Some(res)) => {
                self.consecutive_errors = 0;
                res
            }
            Ok(None) => {
                self.consecutive_errors = 0;
                return Ok(());
            }
            Err(_) => {
                // Transient D3D11 readback errors can happen during UAC prompts, display mode
                // switches, or fullscreen transitions. Skip until recovered, or abort after limit.
                self.consecutive_errors += 1;
                if self.consecutive_errors >= MAX_CONSECUTIVE_FRAME_ERRORS {
                    capture_control.stop();
                    self.staging.clear();
                    if !self.intentional_stop.swap(true, Ordering::SeqCst) {
                        (self.on_closed)();
                    }
                }
                return Ok(());
            }
        };

        let vf = VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: self.metrics.elapsed_us(),
            frame_metadata: None,
            buffer: final_buf,
        };
        if !is_idle_refresh || !self.primed_source {
            self.source.capture_frame(&vf);
            self.primed_source = true;
        }

        if let Ok(mut cached) = self.last_frame.lock() {
            *cached = Some(vf);
        }

        self.metrics.last_width.store(dst_w, Ordering::Relaxed);
        self.metrics.last_height.store(dst_h, Ordering::Relaxed);
        self.metrics.last_raw_width.store(w, Ordering::Relaxed);
        self.metrics.last_raw_height.store(h, Ordering::Relaxed);
        self.metrics
            .last_frame_epoch_ms
            .store(self.metrics.elapsed_ms(), Ordering::Relaxed);
        self.metrics.frames_captured.fetch_add(1, Ordering::Relaxed);
        self.metrics
            .buf_total_us
            .fetch_add(t_buf.as_micros() as u64, Ordering::Relaxed);
        self.metrics
            .yuv_total_us
            .fetch_add(t_yuv.as_micros() as u64, Ordering::Relaxed);

        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.staging.clear();
        if !self.intentional_stop.load(Ordering::SeqCst) {
            (self.on_closed)();
        }
        Ok(())
    }
}

pub struct CaptureSession {
    control: Option<CaptureControl<RibbitFrameHandler, Box<dyn std::error::Error + Send + Sync>>>,
    staging: SharedStagingPipeline,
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
    pub fn start(
        target: &ResolvedCaptureTarget,
        source: NativeVideoSource,
        limits: CaptureLimits,
        metrics: CaptureMetrics,
        last_frame: Arc<Mutex<Option<VideoFrame<I420Buffer>>>>,
        active_video_viewers: Arc<AtomicUsize>,
        staging: SharedStagingPipeline,
        on_closed: OnClosedCallback,
    ) -> Result<Self, String> {
        ensure_process_winrt_mta();
        staging.clear();
        let target_fps = limits.max_fps.load(Ordering::Relaxed).clamp(1, 120);
        // Set WGC minimum update interval slightly below target frame interval so
        // software pacing owns exact target FPS and live FPS upgrades work cleanly.
        let wgc_interval = Duration::from_micros(1_000_000 / u64::from(target_fps.max(60)));
        let (cursor_settings, draw_border_settings, min_interval_settings) =
            resolve_wgc_capabilities(wgc_interval);
        let intentional_stop = Arc::new(AtomicBool::new(false));

        let flags = HandlerFlags {
            source,
            limits,
            metrics,
            last_frame,
            active_video_viewers,
            staging: staging.clone(),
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
            staging,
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
        // Release D3D11 staging textures and scratch I420Buffer immediately once WGC stops.
        self.staging.clear();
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
    use libwebrtc::video_frame::VideoBuffer;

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
    fn bgra_to_i420_reuses_scratch_buffer_when_downscaling_and_drops_when_native() {
        let mut scratch: Option<(u32, u32, I420Buffer)> = None;
        let bgra_4x4 = vec![128u8; 4 * 4 * 4];

        // Downscale 4x4 -> 2x2 populates scratch
        let (out1, w1, h1) = convert_bgra_to_i420(&mut scratch, &bgra_4x4, 16, 4, 4, 2, 2);
        assert_eq!((w1, h1), (2, 2));
        assert_eq!(out1.width(), 2);
        assert_eq!(out1.height(), 2);
        assert!(matches!(scratch, Some((4, 4, _))));

        // Second downscale at same input size reuses scratch (same pointer address for Y plane)
        let prev_y_ptr = scratch.as_ref().unwrap().2.data().0.as_ptr();
        let (out2, w2, h2) = convert_bgra_to_i420(&mut scratch, &bgra_4x4, 16, 4, 4, 2, 2);
        assert_eq!((w2, h2), (2, 2));
        assert_eq!(out2.width(), 2);
        assert_eq!(scratch.as_ref().unwrap().2.data().0.as_ptr(), prev_y_ptr);

        // Switching to native (no downscale) drops scratch to release unused memory
        let (out3, w3, h3) = convert_bgra_to_i420(&mut scratch, &bgra_4x4, 16, 4, 4, 4, 4);
        assert_eq!((w3, h3), (4, 4));
        assert_eq!(out3.width(), 4);
        assert!(scratch.is_none());
    }
}

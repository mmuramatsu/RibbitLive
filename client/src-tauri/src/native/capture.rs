use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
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
use libwebrtc::video_frame::{
    EncodedFrameType, EncodedVideoCodec, EncodedVideoFrame, I420Buffer, VideoFrame, VideoRotation,
};
use libwebrtc::video_source::native::NativeVideoSource;
use libwebrtc::video_source::VideoResolution;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use super::hw_encoder::{EncodedAccessUnit, HwVideoTierEncoder};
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
    seq: u64,
    captured_timestamp_us: i64,
    copied_at: Instant,
}

struct KeepaliveSignalState {
    stopped: bool,
    wake_gen: u64,
}

/// Interruptible wait signal for the video keepalive & staging-ring tail-flush thread.
/// Supports immediate shutdown (`stop()`) and race-free coalesced wakeups (`generation()` +
/// `wait_until_or_notified()`) when a frame enters the pending staging slot or a viewer returns.
pub(crate) struct KeepaliveSignal {
    state: Mutex<KeepaliveSignalState>,
    cv: Condvar,
}

impl KeepaliveSignal {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(KeepaliveSignalState {
                stopped: false,
                wake_gen: 0,
            }),
            cv: Condvar::new(),
        })
    }

    pub(crate) fn generation(&self) -> u64 {
        self.state.lock().map(|g| g.wake_gen).unwrap_or(0)
    }

    pub(crate) fn notify(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.wake_gen = guard.wake_gen.wrapping_add(1);
            self.cv.notify_all();
        }
    }

    pub(crate) fn stop(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.stopped = true;
            self.cv.notify_all();
        }
    }

    /// Waits up to `duration` unless `stop()` was called or `wake_gen` advanced past `seen_gen`.
    /// Returns `true` if stopped, `false` on timeout or wakeup notification.
    pub(crate) fn wait_until_or_notified(&self, seen_gen: u64, duration: Duration) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return true;
        };
        if guard.stopped {
            return true;
        }
        if guard.wake_gen != seen_gen || duration.is_zero() {
            return false;
        }
        let deadline = Instant::now() + duration;
        loop {
            if guard.stopped {
                return true;
            }
            if guard.wake_gen != seen_gen {
                return false;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let Ok((next, _)) = self.cv.wait_timeout(guard, remaining) else {
                return true;
            };
            guard = next;
        }
    }
}

/// Ordered frame delivery gate + latest-frame cache shared between the WGC capture callback,
/// the staging-ring tail-flush thread, and static-screen / viewer-resume re-push paths.
/// Enforces strict lock ordering: `StagingPipeline` lock is always released before acquiring this.
#[derive(Default)]
pub(crate) struct LastFrameCache {
    frame: Option<VideoFrame<I420Buffer>>,
    last_seq: u64,
    last_timestamp_us: i64,
}

impl LastFrameCache {
    pub(crate) fn clear(&mut self) {
        self.frame = None;
        self.last_seq = 0;
        self.last_timestamp_us = 0;
    }

    /// Delivers a newly converted frame only if `seq` is strictly newer than the last delivered
    /// frame, preventing stale keepalive flushes from overtaking newer WGC frames or inverting
    /// timestamps. Returns `true` when accepted.
    pub(crate) fn commit_frame(
        &mut self,
        seq: u64,
        captured_timestamp_us: i64,
        buffer: I420Buffer,
        push_to_source: Option<&NativeVideoSource>,
    ) -> bool {
        if seq <= self.last_seq {
            return false;
        }
        let ts = captured_timestamp_us.max(self.last_timestamp_us.saturating_add(1));
        let vf = VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: ts,
            frame_metadata: None,
            buffer,
        };
        if let Some(source) = push_to_source {
            source.capture_frame(&vf);
        }
        self.last_seq = seq;
        self.last_timestamp_us = ts;
        self.frame = Some(vf);
        true
    }

    /// Re-pushes the latest cached frame (zero-copy) for static-screen keepalive or instant
    /// viewer join/resume recovery, advancing its timestamp monotonically.
    pub(crate) fn repush_latest(&mut self, now_us: i64, source: &NativeVideoSource) -> bool {
        let Some(ref mut vf) = self.frame else {
            return false;
        };
        let ts = now_us.max(self.last_timestamp_us.saturating_add(1));
        vf.timestamp_us = ts;
        self.last_timestamp_us = ts;
        source.capture_frame(vf);
        true
    }
}

pub(crate) enum FlushOutcome {
    Flushed,
    NotReady(Duration),
    Empty,
}

/// Owns the reusable 2-slot D3D11 staging texture ring (#6) and persistent full-resolution
/// pre-scale `I420Buffer` scratch buffer (#8). All D3D11 context operations are serialized
/// behind the owning `Mutex` AND protected with `ID3D11Multithread::SetMultithreadProtected(true)`
/// on the immediate device context (falling back to synchronous WGC-thread readback if unavailable).
struct StagingPipeline {
    context: Option<ID3D11DeviceContext>,
    slots: Vec<ID3D11Texture2D>,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    write_idx: usize,
    next_seq: u64,
    pending: Option<PendingSlot>,
    scratch_i420: Option<(u32, u32, I420Buffer)>,
    multithread_checked: bool,
    multithread_enabled: bool,
}

// Safety: `ID3D11DeviceContext` and `ID3D11Texture2D` are accessed strictly under `Mutex`
// protection, and cross-thread access from the keepalive thread is only permitted once
// `ID3D11Multithread::SetMultithreadProtected(true)` is confirmed active on the context.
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
            next_seq: 0,
            pending: None,
            scratch_i420: None,
            multithread_checked: false,
            multithread_enabled: false,
        }
    }
}

impl StagingPipeline {
    fn clear(&mut self) {
        self.pending = None;
        self.write_idx = 0;
        self.next_seq = 0;
        self.slots.clear();
        self.context = None;
        self.width = 0;
        self.height = 0;
        self.format = DXGI_FORMAT(0);
        self.scratch_i420 = None;
        self.multithread_checked = false;
        self.multithread_enabled = false;
    }

    fn alloc_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    fn ensure_ring(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<()> {
        if !self.multithread_checked {
            // Per Direct3D 11 spec, ID3D11Multithread is exposed on ID3D11DeviceContext
            // (with ID3D11Device as a secondary fallback). Only enable cross-thread pipelined
            // flushing when multithread protection is actually confirmed enabled.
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

        if self.slots.len() == STAGING_RING_LEN
            && self.width == width
            && self.height == height
            && self.format == format
            && self
                .context
                .as_ref()
                .is_some_and(|c| c.as_raw() == context.as_raw())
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
    /// Epoch ms (`>= 1`) when the current pending slot was copied, or `0` when no slot is pending.
    /// Allows the keepalive thread to check staleness lock-free without contending with WGC.
    pending_copied_epoch_ms: Arc<AtomicU64>,
    keepalive_signal: Arc<KeepaliveSignal>,
}

impl SharedStagingPipeline {
    pub(crate) fn new(keepalive_signal: Arc<KeepaliveSignal>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(StagingPipeline::default())),
            pending_copied_epoch_ms: Arc::new(AtomicU64::new(0)),
            keepalive_signal,
        }
    }

    /// Lock-free check returning `None` if no slot is pending, `Some(Duration::ZERO)` if the
    /// pending slot has aged at least `stale_after`, or `Some(remaining)` to sleep until stale.
    pub(crate) fn pending_remaining(&self, now_ms: u64, stale_after: Duration) -> Option<Duration> {
        let copied_ms = self.pending_copied_epoch_ms.load(Ordering::Acquire);
        if copied_ms == 0 {
            return None;
        }
        let stale_ms = stale_after.as_millis() as u64;
        let elapsed_ms = now_ms.saturating_sub(copied_ms);
        if elapsed_ms >= stale_ms {
            Some(Duration::ZERO)
        } else {
            Some(Duration::from_millis(stale_ms - elapsed_ms))
        }
    }

    pub(crate) fn clear(&self) {
        self.pending_copied_epoch_ms.store(0, Ordering::SeqCst);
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
        last_frame: &Mutex<LastFrameCache>,
    ) -> FlushOutcome {
        if self.pending_copied_epoch_ms.load(Ordering::Acquire) == 0 {
            return FlushOutcome::Empty;
        }
        let Ok(mut pipe) = self.inner.lock() else {
            return FlushOutcome::Empty;
        };
        if !pipe.multithread_enabled {
            return FlushOutcome::Empty;
        }
        let Some(pending) = pipe.pending.as_ref() else {
            self.pending_copied_epoch_ms.store(0, Ordering::Release);
            return FlushOutcome::Empty;
        };
        let elapsed = pending.copied_at.elapsed();
        if elapsed < stale_after {
            return FlushOutcome::NotReady(stale_after - elapsed);
        }

        let pending = pipe.pending.take().unwrap();
        self.pending_copied_epoch_ms.store(0, Ordering::Release);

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
                // Release D3D11 lock before acquiring `last_frame` (strict lock hierarchy).
                drop(pipe);
                let delivered = if let Ok(mut cached) = last_frame.lock() {
                    cached.commit_frame(
                        pending.seq,
                        pending.captured_timestamp_us,
                        final_buf,
                        Some(source),
                    )
                } else {
                    false
                };
                if delivered {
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
                    FlushOutcome::Flushed
                } else {
                    // A newer WGC frame overtook this flush while converting; stale frame dropped.
                    FlushOutcome::Empty
                }
            }
            Err(_) => FlushOutcome::Empty,
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-copy GPU single-encode + lazy Light tier coordinator (Phase 1 & 2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HwVideoTier {
    Full,
    Light,
}

struct CachedVramFrame {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

struct HwGpuState {
    cached_bgra: Option<CachedVramFrame>,
    full_encoder: HwVideoTierEncoder,
    light_encoder: HwVideoTierEncoder,
    multithread_checked: bool,
    multithread_enabled: bool,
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
    fn clear(&mut self) {
        self.full_encoder.clear();
        self.light_encoder.clear();
        self.cached_bgra = None;
        self.multithread_checked = false;
        self.multithread_enabled = false;
    }

    fn ensure_multithread(&mut self, device: &ID3D11Device, context: &ID3D11DeviceContext) {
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
    fn update_vram_bgra(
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

fn push_encoded_units(source: &NativeVideoSource, units: &[EncodedAccessUnit]) -> usize {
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
    full_encoder_open: AtomicBool,
    light_encoder_open: AtomicBool,
    light_disabled: AtomicBool,
    full_last_encoded_ms: AtomicU64,
    light_last_encoded_ms: AtomicU64,
    pub(crate) keepalive_signal: Arc<KeepaliveSignal>,
    pub(crate) encoder_badge: String,
    gpu: Mutex<HwGpuState>,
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
                Ok(super::hw_encoder::EncodeOutcome {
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
                Ok(super::hw_encoder::EncodeOutcome {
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
    fn light_tier_dimensions_scale_down_cleanly_for_high_and_low_res() {
        assert_eq!(compute_light_tier_dimensions(3840, 2160), (1280, 720));
        assert_eq!(compute_light_tier_dimensions(2560, 1440), (1280, 720));
        assert_eq!(compute_light_tier_dimensions(1920, 1080), (1280, 720));
        assert_eq!(compute_light_tier_dimensions(1280, 720), (852, 480));
        assert_eq!(compute_light_tier_dimensions(640, 360), (640, 360));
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

    #[test]
    fn last_frame_cache_rejects_out_of_order_frames_and_keeps_timestamps_monotonic() {
        let mut cache = LastFrameCache::default();

        // Newer frame seq=2 delivered first at ts=2000.
        assert!(cache.commit_frame(2, 2000, I420Buffer::new(4, 4), None));
        assert_eq!(cache.last_seq, 2);
        assert_eq!(cache.last_timestamp_us, 2000);
        assert_eq!(cache.frame.as_ref().unwrap().buffer.width(), 4);

        // Stale frame seq=1 completing late (even with a larger wall timestamp) MUST be dropped.
        assert!(!cache.commit_frame(1, 5000, I420Buffer::new(2, 2), None));
        assert_eq!(cache.last_seq, 2);
        assert_eq!(cache.last_timestamp_us, 2000);
        assert_eq!(cache.frame.as_ref().unwrap().buffer.width(), 4);

        // Next newer frame seq=3 with non-increasing timestamp clamps monotonically to 2001.
        assert!(cache.commit_frame(3, 1500, I420Buffer::new(6, 6), None));
        assert_eq!(cache.last_seq, 3);
        assert_eq!(cache.last_timestamp_us, 2001);
        assert_eq!(cache.frame.as_ref().unwrap().buffer.width(), 6);
    }

    #[test]
    fn keepalive_signal_wakes_immediately_without_missed_notifications() {
        let signal = KeepaliveSignal::new();

        // Notify BEFORE wait_until_or_notified with prior generation -> must return immediately.
        let gen_before = signal.generation();
        signal.notify();
        let t0 = Instant::now();
        assert!(!signal.wait_until_or_notified(gen_before, Duration::from_secs(5)));
        assert!(t0.elapsed() < Duration::from_millis(100));

        // stop() interrupts an active wait immediately and returns true.
        let sig_stop = Arc::clone(&signal);
        let gen_stop = signal.generation();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            sig_stop.stop();
        });
        let t1 = Instant::now();
        assert!(signal.wait_until_or_notified(gen_stop, Duration::from_secs(5)));
        assert!(t1.elapsed() < Duration::from_secs(1));
        stopper.join().unwrap();
    }

    #[test]
    fn shared_staging_pipeline_pending_remaining_computes_lock_free_delay() {
        let signal = KeepaliveSignal::new();
        let pipe = SharedStagingPipeline::new(signal);

        // No pending frame -> None
        assert_eq!(pipe.pending_remaining(100, PENDING_FLUSH_DELAY), None);

        // Pending copied at t=100ms, checked at t=115ms -> 25ms remaining until 40ms flush
        pipe.pending_copied_epoch_ms.store(100, Ordering::Release);
        assert_eq!(
            pipe.pending_remaining(115, PENDING_FLUSH_DELAY),
            Some(Duration::from_millis(25))
        );

        // At t=140ms (elapsed == 40ms) -> Duration::ZERO (ready to flush immediately)
        assert_eq!(
            pipe.pending_remaining(140, PENDING_FLUSH_DELAY),
            Some(Duration::ZERO)
        );
        assert_eq!(
            pipe.pending_remaining(250, PENDING_FLUSH_DELAY),
            Some(Duration::ZERO)
        );

        // clear() resets pending state back to None
        pipe.clear();
        assert_eq!(pipe.pending_remaining(300, PENDING_FLUSH_DELAY), None);
    }
}

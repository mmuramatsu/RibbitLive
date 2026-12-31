use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use libwebrtc::native::yuv_helper;
use libwebrtc::video_frame::{I420Buffer, VideoFrame, VideoRotation};
use libwebrtc::video_source::native::NativeVideoSource;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

use super::capture::{compute_scaled_dimensions, CaptureLimits, CaptureMetrics};

pub(crate) const STAGING_RING_LEN: usize = 2;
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

pub(crate) struct PendingSlot {
    pub(crate) slot_idx: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) seq: u64,
    pub(crate) captured_timestamp_us: i64,
    pub(crate) copied_at: Instant,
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
pub(crate) struct StagingPipeline {
    context: Option<ID3D11DeviceContext>,
    pub(crate) slots: Vec<ID3D11Texture2D>,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    pub(crate) write_idx: usize,
    next_seq: u64,
    pub(crate) pending: Option<PendingSlot>,
    scratch_i420: Option<(u32, u32, I420Buffer)>,
    multithread_checked: bool,
    pub(crate) multithread_enabled: bool,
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

    pub(crate) fn alloc_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    pub(crate) fn ensure_ring(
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

    pub(crate) fn readback_and_convert(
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
    pub(crate) inner: Arc<Mutex<StagingPipeline>>,
    /// Epoch ms (`>= 1`) when the current pending slot was copied, or `0` when no slot is pending.
    /// Allows the keepalive thread to check staleness lock-free without contending with WGC.
    pub(crate) pending_copied_epoch_ms: Arc<AtomicU64>,
    pub(crate) keepalive_signal: Arc<KeepaliveSignal>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use libwebrtc::video_frame::VideoBuffer;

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

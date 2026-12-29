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

struct HandlerFlags {
    source: NativeVideoSource,
    limits: CaptureLimits,
    metrics: CaptureMetrics,
    last_frame: Arc<Mutex<Option<VideoFrame<I420Buffer>>>>,
    active_video_viewers: Arc<AtomicUsize>,
    intentional_stop: Arc<AtomicBool>,
    on_closed: OnClosedCallback,
}

const MAX_CONSECUTIVE_FRAME_ERRORS: u32 = 60;
const IDLE_FRAME_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

struct RibbitFrameHandler {
    source: NativeVideoSource,
    limits: CaptureLimits,
    metrics: CaptureMetrics,
    last_frame: Arc<Mutex<Option<VideoFrame<I420Buffer>>>>,
    active_video_viewers: Arc<AtomicUsize>,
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

        let even_w = w & !1;
        let even_h = h & !1;

        let t0 = Instant::now();
        let mut fb = match frame.buffer() {
            Ok(buf) => {
                self.consecutive_errors = 0;
                buf
            }
            Err(_) => {
                // Transient D3D11 readback errors can happen during UAC prompts, display mode
                // switches, or fullscreen transitions. Skip until recovered, or abort after limit.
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
        let row_pitch = fb.row_pitch();
        let raw = fb.as_raw_buffer();
        let t_buf = t0.elapsed();

        let t1 = Instant::now();
        let mut i420 = I420Buffer::new(even_w, even_h);
        let (sy, su, sv) = i420.strides();
        {
            let (dy, du, dv) = i420.data_mut();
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
        drop(fb);

        let max_w = self.limits.max_width.load(Ordering::Relaxed);
        let max_h = self.limits.max_height.load(Ordering::Relaxed);
        let (dst_w, dst_h) = compute_scaled_dimensions(even_w, even_h, max_w, max_h);

        let final_buf = if dst_w != even_w || dst_h != even_h {
            i420.scale(dst_w as i32, dst_h as i32)
        } else {
            i420
        };
        let t_yuv = t1.elapsed();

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
        if !self.intentional_stop.load(Ordering::SeqCst) {
            (self.on_closed)();
        }
        Ok(())
    }
}

pub struct CaptureSession {
    control: Option<CaptureControl<RibbitFrameHandler, Box<dyn std::error::Error + Send + Sync>>>,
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
        on_closed: OnClosedCallback,
    ) -> Result<Self, String> {
        ensure_process_winrt_mta();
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
}

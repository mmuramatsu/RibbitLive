use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::thread::{self, JoinHandle as StdJoinHandle};
use std::time::{Duration, Instant};

use libwebrtc::audio_source::native::NativeAudioSource;
use libwebrtc::audio_source::AudioSourceOptions;
use libwebrtc::audio_track::RtcAudioTrack;
use libwebrtc::ice_candidate::IceCandidate;
use libwebrtc::media_stream_track::MediaStreamTrack;
use libwebrtc::peer_connection::{BitrateSettings, OfferOptions, PeerConnection};
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::peer_connection_factory::PeerConnectionFactory;
use libwebrtc::rtp_sender::{RtpSender, VideoEncoderBackend};
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::session_description::{SdpType, SessionDescription};
use libwebrtc::video_source::native::NativeVideoSource;
use libwebrtc::video_source::VideoResolution;
use libwebrtc::video_track::RtcVideoTrack;

use crate::audio::{self, CaptureHandle as AudioCaptureHandle, LoopbackTarget};

use super::audio_pacer::{
    spawn_audio_pacer_thread, AudioPacerControl, AUDIO_MAX_QUEUED_SAMPLES,
};
use super::bwe_router::{
    build_rtc_config, compute_light_tier_cap_kbps, compute_viewer_scale_down,
    degradation_for_hint, evaluate_bwe_tier_step, resolve_capture_output_dims,
    select_preferred_video_codecs_for_mode, should_attempt_hw_single_encode,
    should_use_light_for_viewport, BweTierAction,
};
use super::capture::{
    compute_light_tier_dimensions, compute_scaled_dimensions, CaptureLimits, CaptureMetrics,
    CapturePipeline, CaptureSession,
};
use super::hw_coordinator::{HwCaptureCoordinator, HwVideoTier};
use super::hw_encoder::probe_hw_h264_encoder;
use super::signaling::{
    enhance_opus_sdp, CaptureSourceKind, NativeAudioChoice, NativeAudioStatus,
    NativeBroadcastStats, NativeChangeSourceOptions, NativeIceCandidateDto, NativeIceServer,
    NativeQualityOptions, NativeSignalEvent, NativeStartOptions, NativeStartResult,
    NativeViewerStats,
};
use super::sources::resolve_source_target;
use super::staging_pipeline::{
    FlushOutcome, KeepaliveSignal, LastFrameCache, SharedStagingPipeline, PENDING_FLUSH_DELAY,
};
#[cfg(test)]
use super::stats::collect_viewer_stats_parallel;
use super::stats::{compute_viewer_bitrate_delta, format_pc_state, RawViewerStats, StatsHeader};

const STREAM_ID: &str = "ribbit-live-native-stream";

pub type EventSink = Arc<dyn Fn(NativeSignalEvent) + Send + Sync>;

struct ViewerSlot {
    pc: PeerConnection,
    video_sender: RtpSender,
    pending_ice: Vec<IceCandidate>,
    has_remote_desc: bool,
    visible: bool,
    requested_max_width: Option<u32>,
    requested_max_height: Option<u32>,
    applied_scale: f64,
    tier: HwVideoTier,
    bwe_demoted: bool,
    low_bwe_streak: u8,
    high_bwe_streak: u8,
    last_tier_switch_at: Instant,
    promote_cooldown_secs: u64,
    last_bytes_sent: u64,
    last_stats_at: Instant,
}

enum BroadcastVideoPipeline {
    Raw {
        video_source: NativeVideoSource,
        video_track: RtcVideoTrack,
        staging_pipeline: SharedStagingPipeline,
        last_frame: Arc<StdMutex<LastFrameCache>>,
    },
    HwEncoded {
        full_track: RtcVideoTrack,
        light_track: RtcVideoTrack,
        coordinator: Arc<HwCaptureCoordinator>,
    },
}

impl BroadcastVideoPipeline {
    fn is_hw_encoded(&self) -> bool {
        matches!(self, Self::HwEncoded { .. })
    }

    fn capture_pipeline(&self, active_video_viewers: &Arc<AtomicUsize>) -> CapturePipeline {
        match self {
            Self::Raw {
                video_source,
                staging_pipeline,
                last_frame,
                ..
            } => CapturePipeline::Raw {
                source: video_source.clone(),
                last_frame: Arc::clone(last_frame),
                active_video_viewers: Arc::clone(active_video_viewers),
                staging: staging_pipeline.clone(),
            },
            Self::HwEncoded { coordinator, .. } => {
                CapturePipeline::HwEncoded(Arc::clone(coordinator))
            }
        }
    }

    fn track_for_tier(&self, tier: HwVideoTier) -> RtcVideoTrack {
        match self {
            Self::Raw { video_track, .. } => video_track.clone(),
            Self::HwEncoded {
                full_track,
                light_track,
                ..
            } => match tier {
                HwVideoTier::Full => full_track.clone(),
                HwVideoTier::Light => light_track.clone(),
            },
        }
    }
}

struct BroadcastSession {
    session_id: u64,
    source_id: String,
    source_kind: CaptureSourceKind,
    source_title: String,
    source_app_name: Option<String>,
    source_pid: Option<u32>,
    source_width: u32,
    source_height: u32,
    video_pipeline: BroadcastVideoPipeline,
    audio_track: RtcAudioTrack,
    audio_pcm_queue: Arc<StdMutex<VecDeque<i16>>>,
    audio_pacer_ctrl: Arc<AudioPacerControl>,
    audio_pacer_thread: Option<StdJoinHandle<()>>,
    audio_capture: Option<AudioCaptureHandle>,
    audio_choice: NativeAudioChoice,
    has_audio: bool,
    audio_label: Option<String>,
    video_capture: Option<CaptureSession>,
    limits: CaptureLimits,
    metrics: CaptureMetrics,
    keepalive_signal: Arc<KeepaliveSignal>,
    keepalive_thread: Option<StdJoinHandle<()>>,
    viewer_count_atomic: Arc<AtomicUsize>,
    active_video_viewers_atomic: Arc<AtomicUsize>,
    content_hint: String,
    bitrate_kbps: u32,
    codec: Option<String>,
    ice_servers: Vec<NativeIceServer>,
    viewers: HashMap<String, ViewerSlot>,
    last_cap_frames: u64,
    last_buf_us: u64,
    last_yuv_us: u64,
    last_gpu_encode_us: u64,
    last_stats_sample_at: Instant,
}

impl BroadcastSession {
    fn shutdown(mut self) {
        // 1. Stop all producers deterministically and join their threads BEFORE closing PCs
        //    or dropping WebRTC tracks/sources.
        self.keepalive_signal.stop();
        if let Some(handle) = self.keepalive_thread.take() {
            let _ = handle.join();
        }
        if let Some(cap) = self.video_capture.take() {
            cap.stop();
        }
        if let Some(audio_cap) = self.audio_capture.take() {
            audio_cap.stop();
        }
        self.audio_pacer_ctrl.stop();
        if let Some(handle) = self.audio_pacer_thread.take() {
            let _ = handle.join();
        }
        if let Ok(mut q) = self.audio_pcm_queue.lock() {
            q.clear();
        }

        // 2. Close every viewer PeerConnection cleanly.
        for (_, slot) in self.viewers.drain() {
            close_peer_connection(&slot.pc);
        }
        self.viewer_count_atomic.store(0, Ordering::SeqCst);
        self.active_video_viewers_atomic.store(0, Ordering::SeqCst);
    }
}

fn close_peer_connection(pc: &PeerConnection) {
    pc.on_ice_candidate(None);
    pc.on_connection_state_change(None);
    pc.on_ice_connection_state_change(None);
    pc.close();
}

fn format_audio_label(
    mode: &str,
    target_label: Option<&str>,
    target_pid: Option<u32>,
) -> String {
    match mode {
        "app-loopback" => match target_label {
            Some(label) if !label.trim().is_empty() => format!("{label} (app only)"),
            _ => format!("PID {} (app only)", target_pid.unwrap_or(0)),
        },
        "process-loopback" => "System (no echo)".to_string(),
        _ => "System audio".to_string(),
    }
}

fn current_capture_output_dims(session: &BroadcastSession) -> (u32, u32) {
    resolve_capture_output_dims(
        session.source_width,
        session.source_height,
        session.metrics.last_raw_width.load(Ordering::Relaxed),
        session.metrics.last_raw_height.load(Ordering::Relaxed),
        session.limits.max_width.load(Ordering::Relaxed),
        session.limits.max_height.load(Ordering::Relaxed),
    )
}

fn sync_active_video_viewers(session: &BroadcastSession) {
    let mut full_visible = 0usize;
    let mut light_visible = 0usize;
    for slot in session.viewers.values() {
        if !slot.visible {
            continue;
        }
        match slot.tier {
            HwVideoTier::Full => full_visible += 1,
            HwVideoTier::Light => light_visible += 1,
        }
    }
    let visible_count = full_visible + light_visible;
    let prev = session
        .active_video_viewers_atomic
        .swap(visible_count, Ordering::SeqCst);

    match &session.video_pipeline {
        BroadcastVideoPipeline::Raw { .. } => {
            if prev == 0 && visible_count > 0 {
                // Wake keepalive immediately in case a pending staging frame was waiting during standby.
                session.keepalive_signal.notify();
            }
        }
        BroadcastVideoPipeline::HwEncoded { coordinator, .. } => {
            coordinator.set_tier_viewers(full_visible, light_visible);
        }
    }
}

fn switch_viewer_hw_tier(
    video_pipeline: &BroadcastVideoPipeline,
    slot: &mut ViewerSlot,
    next_tier: HwVideoTier,
) -> bool {
    if slot.tier == next_tier {
        return false;
    }
    let BroadcastVideoPipeline::HwEncoded { coordinator, .. } = video_pipeline else {
        return false;
    };
    let next_track = MediaStreamTrack::Video(video_pipeline.track_for_tier(next_tier));
    if slot.video_sender.set_track(Some(next_track)).is_ok() {
        slot.tier = next_tier;
        slot.last_tier_switch_at = Instant::now();
        coordinator.request_keyframe(next_tier);
        true
    } else {
        false
    }
}

fn apply_pc_bitrate(pc: &PeerConnection, bitrate_kbps: u32) {
    let bitrate_bps = u64::from(bitrate_kbps.clamp(500, 25_000)) * 1000;
    let _ = pc.set_bitrate(BitrateSettings {
        min_bitrate_bps: Some(300_000.min(bitrate_bps)),
        start_bitrate_bps: Some((bitrate_bps / 2).max(500_000).min(bitrate_bps)),
        max_bitrate_bps: Some(bitrate_bps),
    });
}

fn apply_video_sender_params(
    sender: &RtpSender,
    bitrate_kbps: u32,
    max_fps: u32,
    content_hint: &str,
    active: bool,
    scale_resolution_down_by: f64,
) {
    let bitrate_bps = u64::from(bitrate_kbps.clamp(500, 25_000)) * 1000;
    let scale = scale_resolution_down_by.clamp(1.0, 4.0);
    let mut params = sender.parameters();
    params.set_degradation_preference(degradation_for_hint(content_hint));
    for enc in &mut params.encodings {
        enc.active = active;
        enc.max_bitrate = Some(bitrate_bps);
        enc.max_framerate = Some(f64::from(max_fps.clamp(1, 120)));
        enc.scale_resolution_down_by = Some(scale);
    }
    let _ = sender.set_parameters(params);
}

pub struct NativeBroadcaster {
    factory: Option<PeerConnectionFactory>,
    session: Option<BroadcastSession>,
    event_sink: Option<EventSink>,
    next_session_id: u64,
}

impl Default for NativeBroadcaster {
    fn default() -> Self {
        Self {
            factory: None,
            session: None,
            event_sink: None,
            next_session_id: 1,
        }
    }
}

impl Drop for NativeBroadcaster {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.shutdown();
        }
    }
}

impl NativeBroadcaster {
    fn ensure_factory(&mut self) -> PeerConnectionFactory {
        if let Some(ref factory) = self.factory {
            return factory.clone();
        }
        let factory = PeerConnectionFactory::default();
        // Keep synthetic ADM mode: never open microphone or Windows 7.1 playback device.
        factory.set_adm_recording_enabled(false);
        factory.set_adm_playout_enabled(false);
        self.factory = Some(factory.clone());
        factory
    }

    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.session.is_some()
    }

    pub(crate) fn is_hw_single_encode(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.video_pipeline.is_hw_encoded())
    }

    pub fn start_broadcast(
        &mut self,
        opts: NativeStartOptions,
        event_sink: EventSink,
    ) -> Result<NativeStartResult, String> {
        let own_pid = std::process::id();
        let target = resolve_source_target(&opts.source_id, own_pid)?;

        // Tear down any previous active broadcast before creating the new one.
        if let Some(old) = self.session.take() {
            old.shutdown();
        }
        self.event_sink = Some(Arc::clone(&event_sink));

        let factory = self.ensure_factory();
        let (src_w, src_h) = target.dimensions();
        let max_fps = opts.max_fps.clamp(1, 120);
        let bitrate_kbps = opts.bitrate_kbps.clamp(500, 25_000);
        let (init_w, init_h) =
            compute_scaled_dimensions(src_w.max(64), src_h.max(64), opts.max_width, opts.max_height);

        let hw_probe = if should_attempt_hw_single_encode(opts.codec.as_deref()) {
            probe_hw_h264_encoder()
        } else {
            None
        };

        // Use queue_size_ms = 0 (direct synchronous 10 ms fast path). This avoids both
        // extra C++ double-buffering latency and webrtc-sys's InternalSource RepeatingTask
        // member destruction race, while our own Rust pacer thread joins deterministically.
        let audio_source = NativeAudioSource::new(
            AudioSourceOptions {
                echo_cancellation: false,
                noise_suppression: false,
                auto_gain_control: false,
            },
            audio::SAMPLE_RATE,
            u32::from(audio::CHANNELS),
            0,
        );
        let audio_track = factory.create_audio_track("ribbit-live-native-audio", audio_source.clone());

        let audio_pcm_queue: Arc<StdMutex<VecDeque<i16>>> =
            Arc::new(StdMutex::new(VecDeque::with_capacity(AUDIO_MAX_QUEUED_SAMPLES)));
        let audio_pacer_ctrl = AudioPacerControl::new();
        let audio_pacer_thread = spawn_audio_pacer_thread(
            audio_source.clone(),
            Arc::clone(&audio_pcm_queue),
            Arc::clone(&audio_pacer_ctrl),
            tokio::runtime::Handle::current(),
        )?;

        let limits = CaptureLimits::new(opts.max_width, opts.max_height, max_fps);
        let metrics = CaptureMetrics::new();
        let viewer_count_atomic = Arc::new(AtomicUsize::new(0));
        let active_video_viewers_atomic = Arc::new(AtomicUsize::new(0));
        let keepalive_signal = KeepaliveSignal::new();

        let video_pipeline = if let Some(probe) = hw_probe {
            let (light_w, light_h) = compute_light_tier_dimensions(init_w, init_h);
            let full_source = NativeVideoSource::new_encoded(VideoResolution {
                width: init_w,
                height: init_h,
            });
            let light_source = NativeVideoSource::new_encoded(VideoResolution {
                width: light_w,
                height: light_h,
            });
            let full_track =
                factory.create_video_track("ribbit-live-hw-full", full_source.clone());
            let light_track =
                factory.create_video_track("ribbit-live-hw-light", light_source.clone());
            let coordinator = HwCaptureCoordinator::new(
                full_source,
                light_source,
                bitrate_kbps,
                compute_light_tier_cap_kbps(bitrate_kbps),
                Arc::clone(&keepalive_signal),
                probe.short_badge,
            );
            BroadcastVideoPipeline::HwEncoded {
                full_track,
                light_track,
                coordinator,
            }
        } else {
            let video_source = NativeVideoSource::new(
                VideoResolution {
                    width: init_w,
                    height: init_h,
                },
                true, // is_screencast
            );
            let video_track =
                factory.create_video_track("ribbit-live-native-video", video_source.clone());
            let last_frame: Arc<StdMutex<LastFrameCache>> =
                Arc::new(StdMutex::new(LastFrameCache::default()));
            let staging_pipeline = SharedStagingPipeline::new(Arc::clone(&keepalive_signal));
            BroadcastVideoPipeline::Raw {
                video_source,
                video_track,
                staging_pipeline,
                last_frame,
            }
        };

        let on_closed_sink = Arc::clone(&event_sink);
        let on_closed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            (on_closed_sink)(NativeSignalEvent::CaptureEnded {
                reason: "The shared window was closed.".to_string(),
            });
        });

        let video_capture = match CaptureSession::start(
            &target,
            video_pipeline.capture_pipeline(&active_video_viewers_atomic),
            limits.clone(),
            metrics.clone(),
            on_closed,
        ) {
            Ok(cap) => cap,
            Err(err) => {
                audio_pacer_ctrl.stop();
                let _ = audio_pacer_thread.join();
                return Err(err);
            }
        };

        let keepalive_thread = match &video_pipeline {
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } => {
                let ka_signal = Arc::clone(&keepalive_signal);
                let ka_viewers = Arc::clone(&active_video_viewers_atomic);
                let ka_limits = limits.clone();
                let ka_metrics = metrics.clone();
                let ka_hw = Arc::clone(coordinator);
                thread::Builder::new()
                    .name("ribbit-live-hw-keepalive".to_string())
                    .spawn(move || loop {
                        let gen_before = ka_signal.generation();
                        ka_hw.service_keepalive(&ka_limits, &ka_metrics);
                        let wait = if ka_viewers.load(Ordering::Relaxed) > 0 {
                            let now_ms = ka_metrics.elapsed_ms();
                            let last_ms = ka_metrics.last_frame_epoch_ms.load(Ordering::Relaxed);
                            if last_ms > 0 && now_ms.saturating_sub(last_ms) < 500 {
                                Duration::from_millis(250)
                            } else {
                                Duration::from_millis(100)
                            }
                        } else {
                            Duration::from_millis(500)
                        };
                        if ka_signal.wait_until_or_notified(gen_before, wait) {
                            break;
                        }
                    })
                    .ok()
            }
            BroadcastVideoPipeline::Raw {
                video_source,
                staging_pipeline,
                last_frame,
                ..
            } => {
                // Static-screen keepalive & staging-ring tail flush:
                // - Woken immediately via `KeepaliveSignal` when a frame enters the pending staging slot,
                //   then sleeps the exact remaining time up to 40 ms so clicks/scrolls flush promptly.
                // - Checks pending age lock-free during active motion (zero mutex contention with WGC).
                // - If WGC has no pixel changes and no pending frame for >= 500 ms while visible viewers
                //   are connected, re-pushes the latest I420 frame (zero-copy) for fast late-join recovery.
                let ka_signal = Arc::clone(&keepalive_signal);
                let ka_viewers = Arc::clone(&active_video_viewers_atomic);
                let ka_limits = limits.clone();
                let ka_metrics = metrics.clone();
                let ka_last_frame = Arc::clone(last_frame);
                let ka_source = video_source.clone();
                let ka_staging = staging_pipeline.clone();
                thread::Builder::new()
                    .name("ribbit-live-video-keepalive".to_string())
                    .spawn(move || {
                        let mut last_keepalive_at = Instant::now();
                        loop {
                            let gen_before = ka_signal.generation();
                            let active_viewers = ka_viewers.load(Ordering::Relaxed);
                            let now_ms = ka_metrics.elapsed_ms();

                            let wait = if active_viewers > 0 {
                                if let Some(rem) =
                                    ka_staging.pending_remaining(now_ms, PENDING_FLUSH_DELAY)
                                {
                                    if rem.is_zero() {
                                        match ka_staging.flush_if_stale(
                                            PENDING_FLUSH_DELAY,
                                            &ka_source,
                                            &ka_limits,
                                            &ka_metrics,
                                            &ka_last_frame,
                                        ) {
                                            FlushOutcome::Flushed => {
                                                last_keepalive_at = Instant::now();
                                                continue;
                                            }
                                            FlushOutcome::Empty => continue,
                                            FlushOutcome::NotReady(still_rem) => {
                                                still_rem.max(Duration::from_millis(1))
                                            }
                                        }
                                    } else {
                                        rem
                                    }
                                } else {
                                    let last_ms =
                                        ka_metrics.last_frame_epoch_ms.load(Ordering::Relaxed);
                                    let since_capture_ms = now_ms.saturating_sub(last_ms);
                                    if last_ms > 0
                                        && since_capture_ms >= 500
                                        && last_keepalive_at.elapsed()
                                            >= Duration::from_millis(500)
                                    {
                                        if let Ok(mut guard) = ka_last_frame.lock() {
                                            guard.repush_latest(
                                                ka_metrics.elapsed_us(),
                                                &ka_source,
                                            );
                                        }
                                        last_keepalive_at = Instant::now();
                                        Duration::from_millis(500)
                                    } else if last_ms > 0 && since_capture_ms < 500 {
                                        Duration::from_millis(500 - since_capture_ms)
                                    } else {
                                        Duration::from_millis(500)
                                            .saturating_sub(last_keepalive_at.elapsed())
                                            .max(Duration::from_millis(10))
                                    }
                                }
                            } else {
                                Duration::from_millis(500)
                            };

                            if ka_signal.wait_until_or_notified(gen_before, wait) {
                                break;
                            }
                        }
                    })
                    .ok()
            }
        };

        let session_id = self.next_session_id;
        self.next_session_id = self.next_session_id.wrapping_add(1).max(1);

        let mut session = BroadcastSession {
            session_id,
            source_id: opts.source_id.clone(),
            source_kind: target.kind(),
            source_title: target.title().to_string(),
            source_app_name: target.app_name().map(ToOwned::to_owned),
            source_pid: target.pid(),
            source_width: src_w.max(64),
            source_height: src_h.max(64),
            video_pipeline,
            audio_track,
            audio_pcm_queue,
            audio_pacer_ctrl,
            audio_pacer_thread: Some(audio_pacer_thread),
            audio_capture: None,
            audio_choice: opts.audio_choice.clone(),
            has_audio: false,
            audio_label: None,
            video_capture: Some(video_capture),
            limits,
            metrics,
            keepalive_signal,
            keepalive_thread,
            viewer_count_atomic,
            active_video_viewers_atomic,
            content_hint: opts.content_hint,
            bitrate_kbps,
            codec: opts.codec,
            ice_servers: opts.ice_servers,
            viewers: HashMap::new(),
            last_cap_frames: 0,
            last_buf_us: 0,
            last_yuv_us: 0,
            last_gpu_encode_us: 0,
            last_stats_sample_at: Instant::now(),
        };

        let audio_status = apply_audio_choice(&mut session, opts.audio_choice, own_pid);

        let result = NativeStartResult {
            source_id: session.source_id.clone(),
            source_kind: session.source_kind,
            source_title: session.source_title.clone(),
            width: init_w,
            height: init_h,
            has_audio: audio_status.has_audio,
            audio_label: audio_status.audio_label,
            audio_warning: audio_status.audio_warning,
        };

        self.session = Some(session);
        Ok(result)
    }

    pub fn change_source(
        &mut self,
        opts: NativeChangeSourceOptions,
    ) -> Result<NativeStartResult, String> {
        let own_pid = std::process::id();
        let target = resolve_source_target(&opts.source_id, own_pid)?;

        let event_sink = self
            .event_sink
            .clone()
            .ok_or_else(|| "Broadcast event sink unavailable.".to_string())?;
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| "No active native broadcast.".to_string())?;

        if let (Some(w), Some(h)) = (opts.max_width, opts.max_height) {
            let fps = opts
                .max_fps
                .unwrap_or_else(|| session.limits.max_fps.load(Ordering::Relaxed));
            session.limits.update(w, h, fps);
        } else if let Some(fps) = opts.max_fps {
            session.limits.max_fps.store(fps.clamp(1, 120), Ordering::Relaxed);
        }

        let prev_bitrate = session.bitrate_kbps;
        if let Some(hint) = opts.content_hint {
            session.content_hint = hint;
        }
        if let Some(kbps) = opts.bitrate_kbps {
            session.bitrate_kbps = kbps.clamp(500, 25_000);
        }

        // Stop old WGC session (intentional_stop = true prevents spurious CaptureEnded)
        // and immediately start the new WGC session targeting the SAME NativeVideoSource(s).
        if let Some(old_cap) = session.video_capture.take() {
            old_cap.stop();
        }
        session.metrics.last_width.store(0, Ordering::Relaxed);
        session.metrics.last_height.store(0, Ordering::Relaxed);
        session.metrics.last_raw_width.store(0, Ordering::Relaxed);
        session.metrics.last_raw_height.store(0, Ordering::Relaxed);
        match &session.video_pipeline {
            BroadcastVideoPipeline::Raw { last_frame, .. } => {
                if let Ok(mut cached) = last_frame.lock() {
                    cached.clear();
                }
            }
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } => {
                coordinator.clear();
                coordinator
                    .full_bitrate_kbps
                    .store(session.bitrate_kbps, Ordering::Relaxed);
                coordinator.light_bitrate_kbps.store(
                    compute_light_tier_cap_kbps(session.bitrate_kbps),
                    Ordering::Relaxed,
                );
            }
        }

        let on_closed_sink = Arc::clone(&event_sink);
        let on_closed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            (on_closed_sink)(NativeSignalEvent::CaptureEnded {
                reason: "The shared window was closed.".to_string(),
            });
        });

        let new_cap = CaptureSession::start(
            &target,
            session
                .video_pipeline
                .capture_pipeline(&session.active_video_viewers_atomic),
            session.limits.clone(),
            session.metrics.clone(),
            on_closed,
        )?;

        let (src_w, src_h) = target.dimensions();
        session.video_capture = Some(new_cap);
        session.source_id = opts.source_id;
        session.source_kind = target.kind();
        session.source_title = target.title().to_string();
        session.source_app_name = target.app_name().map(ToOwned::to_owned);
        session.source_pid = target.pid();
        session.source_width = src_w.max(64);
        session.source_height = src_h.max(64);

        let (out_w, out_h) = compute_scaled_dimensions(
            session.source_width,
            session.source_height,
            session.limits.max_width.load(Ordering::Relaxed),
            session.limits.max_height.load(Ordering::Relaxed),
        );

        // Update bitrate / FPS / degradation / per-viewer scaling or HW tier across all viewers live.
        let max_fps = session.limits.max_fps.load(Ordering::Relaxed);
        let bitrate_changed = session.bitrate_kbps != prev_bitrate;
        let is_hw = session.video_pipeline.is_hw_encoded();
        let light_disabled = matches!(
            &session.video_pipeline,
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } if coordinator.is_light_disabled()
        );
        for slot in session.viewers.values_mut() {
            let scale = if is_hw {
                let next_tier = if !light_disabled
                    && (slot.bwe_demoted
                        || should_use_light_for_viewport(
                            out_w,
                            out_h,
                            slot.requested_max_width,
                            slot.requested_max_height,
                        )) {
                    HwVideoTier::Light
                } else {
                    HwVideoTier::Full
                };
                switch_viewer_hw_tier(&session.video_pipeline, slot, next_tier);
                1.0
            } else {
                compute_viewer_scale_down(
                    out_w,
                    out_h,
                    slot.requested_max_width,
                    slot.requested_max_height,
                )
            };
            slot.applied_scale = scale;
            apply_video_sender_params(
                &slot.video_sender,
                session.bitrate_kbps,
                max_fps,
                &session.content_hint,
                slot.visible,
                scale,
            );
            if bitrate_changed {
                apply_pc_bitrate(&slot.pc, session.bitrate_kbps);
            }
        }
        sync_active_video_viewers(session);
        if let BroadcastVideoPipeline::HwEncoded { coordinator, .. } = &session.video_pipeline {
            coordinator.request_keyframe(HwVideoTier::Full);
            coordinator.request_keyframe(HwVideoTier::Light);
        }

        // Re-apply audio choice if provided or if currently in Auto mode (so switching from
        // Monitor -> VLC automatically isolates VLC's audio, and VLC -> Monitor switches to System).
        let next_audio_choice = opts
            .audio_choice
            .unwrap_or_else(|| session.audio_choice.clone());
        let audio_status = if matches!(next_audio_choice, NativeAudioChoice::Auto)
            || next_audio_choice != session.audio_choice
        {
            apply_audio_choice(session, next_audio_choice, own_pid)
        } else {
            NativeAudioStatus {
                has_audio: session.has_audio,
                audio_label: session.audio_label.clone(),
                audio_warning: None,
            }
        };

        Ok(NativeStartResult {
            source_id: session.source_id.clone(),
            source_kind: session.source_kind,
            source_title: session.source_title.clone(),
            width: out_w,
            height: out_h,
            has_audio: audio_status.has_audio,
            audio_label: audio_status.audio_label,
            audio_warning: audio_status.audio_warning,
        })
    }

    pub fn update_quality(&mut self, opts: NativeQualityOptions) -> Result<(), String> {
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| "No active native broadcast.".to_string())?;

        let cur_w = session.limits.max_width.load(Ordering::Relaxed);
        let cur_h = session.limits.max_height.load(Ordering::Relaxed);
        let cur_fps = session.limits.max_fps.load(Ordering::Relaxed);

        let next_w = opts.max_width.unwrap_or(cur_w);
        let next_h = opts.max_height.unwrap_or(cur_h);
        let next_fps = opts.max_fps.unwrap_or(cur_fps).clamp(1, 120);
        session.limits.update(next_w, next_h, next_fps);

        let prev_bitrate = session.bitrate_kbps;
        if let Some(hint) = opts.content_hint {
            session.content_hint = hint;
        }
        if let Some(kbps) = opts.bitrate_kbps {
            session.bitrate_kbps = kbps.clamp(500, 25_000);
        }

        let (cap_w, cap_h) = current_capture_output_dims(session);
        let bitrate_changed = session.bitrate_kbps != prev_bitrate;
        let is_hw = session.video_pipeline.is_hw_encoded();
        if let BroadcastVideoPipeline::HwEncoded { coordinator, .. } = &session.video_pipeline {
            coordinator
                .full_bitrate_kbps
                .store(session.bitrate_kbps, Ordering::Relaxed);
            let light_cap = compute_light_tier_cap_kbps(session.bitrate_kbps);
            let cur_light = coordinator.light_bitrate_kbps.load(Ordering::Relaxed);
            coordinator
                .light_bitrate_kbps
                .store(cur_light.min(light_cap).max(600), Ordering::Relaxed);
        }

        let light_disabled = matches!(
            &session.video_pipeline,
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } if coordinator.is_light_disabled()
        );
        for slot in session.viewers.values_mut() {
            let scale = if is_hw {
                let next_tier = if !light_disabled
                    && (slot.bwe_demoted
                        || should_use_light_for_viewport(
                            cap_w,
                            cap_h,
                            slot.requested_max_width,
                            slot.requested_max_height,
                        )) {
                    HwVideoTier::Light
                } else {
                    HwVideoTier::Full
                };
                switch_viewer_hw_tier(&session.video_pipeline, slot, next_tier);
                1.0
            } else {
                compute_viewer_scale_down(
                    cap_w,
                    cap_h,
                    slot.requested_max_width,
                    slot.requested_max_height,
                )
            };
            slot.applied_scale = scale;
            apply_video_sender_params(
                &slot.video_sender,
                session.bitrate_kbps,
                next_fps,
                &session.content_hint,
                slot.visible,
                scale,
            );
            if bitrate_changed {
                apply_pc_bitrate(&slot.pc, session.bitrate_kbps);
            }
        }
        sync_active_video_viewers(session);
        if (next_w != cur_w || next_h != cur_h || next_fps != cur_fps) && is_hw {
            if let BroadcastVideoPipeline::HwEncoded { coordinator, .. } = &session.video_pipeline {
                coordinator.request_keyframe(HwVideoTier::Full);
                coordinator.request_keyframe(HwVideoTier::Light);
            }
        }
        Ok(())
    }

    /// Applies per-viewer visibility and display-size constraints without affecting audio
    /// or other viewers. Setting `visible = false` pauses that viewer's video encoder
    /// (`enc.active = false`); returning to `visible = true` resumes encoding and re-pushes
    /// the cached frame (or requests an immediate HW IDR keyframe) for instant static recovery.
    pub fn update_viewer_constraints(
        &mut self,
        viewer_id: &str,
        visible: bool,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> Result<(), String> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let (cap_w, cap_h) = current_capture_output_dims(session);
        let max_fps = session.limits.max_fps.load(Ordering::Relaxed);
        let bitrate_kbps = session.bitrate_kbps;
        let content_hint = session.content_hint.clone();
        let is_hw = session.video_pipeline.is_hw_encoded();
        let light_disabled = matches!(
            &session.video_pipeline,
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } if coordinator.is_light_disabled()
        );

        let Some(slot) = session.viewers.get_mut(viewer_id) else {
            return Ok(());
        };

        let was_visible = slot.visible;
        slot.visible = visible;
        if let (Some(w), Some(h)) = (max_width, max_height) {
            if w > 0 && h > 0 {
                slot.requested_max_width = Some(w.clamp(64, 7680));
                slot.requested_max_height = Some(h.clamp(64, 4320));
            }
        }

        let scale = if is_hw {
            let desired_tier = if !light_disabled
                && (slot.bwe_demoted
                    || should_use_light_for_viewport(
                        cap_w,
                        cap_h,
                        slot.requested_max_width,
                        slot.requested_max_height,
                    )) {
                HwVideoTier::Light
            } else {
                HwVideoTier::Full
            };
            switch_viewer_hw_tier(&session.video_pipeline, slot, desired_tier);
            1.0
        } else {
            compute_viewer_scale_down(
                cap_w,
                cap_h,
                slot.requested_max_width,
                slot.requested_max_height,
            )
        };

        let params_changed =
            was_visible != slot.visible || (scale - slot.applied_scale).abs() > f64::EPSILON;
        if params_changed {
            slot.applied_scale = scale;
            // Intentionally do NOT call `apply_pc_bitrate` here: resetting `start_bitrate_bps`
            // mid-call disrupts BWE probing on resize or tab hide/unhide.
            apply_video_sender_params(
                &slot.video_sender,
                bitrate_kbps,
                max_fps,
                &content_hint,
                slot.visible,
                scale,
            );
        }

        let resumed_tier = slot.tier;
        sync_active_video_viewers(session);

        // When a hidden viewer returns, re-push the latest cached frame (or request an immediate
        // GPU IDR keyframe) so even a static desktop renders immediately.
        if !was_visible && visible {
            match &session.video_pipeline {
                BroadcastVideoPipeline::Raw {
                    video_source,
                    last_frame,
                    ..
                } => {
                    if let Ok(mut guard) = last_frame.lock() {
                        guard.repush_latest(session.metrics.elapsed_us(), video_source);
                    }
                }
                BroadcastVideoPipeline::HwEncoded { coordinator, .. } => {
                    coordinator.request_keyframe(resumed_tier);
                }
            }
        }

        Ok(())
    }

    pub fn set_audio_source(
        &mut self,
        choice: NativeAudioChoice,
    ) -> Result<NativeAudioStatus, String> {
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| "No active native broadcast.".to_string())?;
        let status = apply_audio_choice(session, choice, std::process::id());
        if let Some(ref sink) = self.event_sink {
            (sink)(NativeSignalEvent::AudioChanged {
                has_audio: status.has_audio,
                audio_label: status.audio_label.clone(),
            });
        }
        Ok(status)
    }

    pub async fn add_viewer(&mut self, viewer_id: String) -> Result<usize, String> {
        let factory = self.ensure_factory();
        let event_sink = self
            .event_sink
            .clone()
            .ok_or_else(|| "Broadcast event sink unavailable.".to_string())?;
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| "No active native broadcast.".to_string())?;

        if let Some(old) = session.viewers.remove(&viewer_id) {
            close_peer_connection(&old.pc);
        }

        let cfg = build_rtc_config(&session.ice_servers);
        let pc = factory
            .create_peer_connection(cfg)
            .map_err(|e| format!("create_peer_connection failed: {e:?}"))?;

        let is_hw_encoded = session.video_pipeline.is_hw_encoded();
        let initial_track = session.video_pipeline.track_for_tier(HwVideoTier::Full);
        let video_transceiver = pc
            .add_transceiver(
                MediaStreamTrack::Video(initial_track),
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendOnly,
                    stream_ids: vec![STREAM_ID.to_string()],
                    send_encodings: Vec::new(),
                },
            )
            .map_err(|e| format!("add_transceiver(video) failed: {e:?}"))?;

        let max_fps = session.limits.max_fps.load(Ordering::Relaxed);
        let preferred_codecs = select_preferred_video_codecs_for_mode(
            &factory,
            session.codec.as_deref(),
            is_hw_encoded,
        );
        if !preferred_codecs.is_empty() {
            let _ = video_transceiver.set_codec_preferences(preferred_codecs);
        }

        let video_sender = video_transceiver.sender();
        video_sender.set_video_encoder_backend(if is_hw_encoded {
            VideoEncoderBackend::PreEncoded
        } else {
            VideoEncoderBackend::Auto
        });
        apply_video_sender_params(
            &video_sender,
            session.bitrate_kbps,
            max_fps,
            &session.content_hint,
            true,
            1.0,
        );
        apply_pc_bitrate(&pc, session.bitrate_kbps);

        let audio_transceiver = pc
            .add_transceiver(
                MediaStreamTrack::Audio(session.audio_track.clone()),
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendOnly,
                    stream_ids: vec![STREAM_ID.to_string()],
                    send_encodings: Vec::new(),
                },
            )
            .map_err(|e| format!("add_transceiver(audio) failed: {e:?}"))?;
        let audio_sender = audio_transceiver.sender();
        let mut audio_params = audio_sender.parameters();
        for enc in &mut audio_params.encodings {
            enc.max_bitrate = Some(128_000);
        }
        let _ = audio_sender.set_parameters(audio_params);

        let sink_ice = Arc::clone(&event_sink);
        let viewer_ice = viewer_id.clone();
        pc.on_ice_candidate(Some(Box::new(move |cand| {
            (sink_ice)(NativeSignalEvent::IceCandidate {
                viewer_id: viewer_ice.clone(),
                candidate: NativeIceCandidateDto {
                    candidate: cand.candidate(),
                    sdp_mid: Some(cand.sdp_mid()),
                    sdp_mline_index: Some(cand.sdp_mline_index()),
                },
            });
        })));

        let sink_state = Arc::clone(&event_sink);
        let viewer_state = viewer_id.clone();
        let count_atomic = Arc::clone(&session.viewer_count_atomic);
        pc.on_connection_state_change(Some(Box::new(move |state| {
            (sink_state)(NativeSignalEvent::ViewerState {
                viewer_id: viewer_state.clone(),
                state: format_pc_state(state).to_string(),
                viewer_count: count_atomic.load(Ordering::Relaxed),
            });
        })));

        let raw_offer = pc
            .create_offer(OfferOptions::default())
            .await
            .map_err(|e| format!("create_offer failed: {e:?}"))?;
        let raw_sdp = raw_offer.to_string();
        let enhanced_sdp = enhance_opus_sdp(&raw_sdp);

        let final_sdp = match SessionDescription::parse(&enhanced_sdp, SdpType::Offer) {
            Ok(desc) => match pc.set_local_description(desc).await {
                Ok(()) => enhanced_sdp,
                Err(_) => {
                    pc.set_local_description(raw_offer)
                        .await
                        .map_err(|e| format!("set_local_description failed: {e:?}"))?;
                    raw_sdp
                }
            },
            Err(_) => {
                pc.set_local_description(raw_offer)
                    .await
                    .map_err(|e| format!("set_local_description failed: {e:?}"))?;
                raw_sdp
            }
        };

        session.viewers.insert(
            viewer_id.clone(),
            ViewerSlot {
                pc,
                video_sender,
                pending_ice: Vec::new(),
                has_remote_desc: false,
                visible: true,
                requested_max_width: None,
                requested_max_height: None,
                applied_scale: 1.0,
                tier: HwVideoTier::Full,
                bwe_demoted: false,
                low_bwe_streak: 0,
                high_bwe_streak: 0,
                last_tier_switch_at: Instant::now(),
                promote_cooldown_secs: 6,
                last_bytes_sent: 0,
                last_stats_at: Instant::now(),
            },
        );
        let count = session.viewers.len();
        session.viewer_count_atomic.store(count, Ordering::SeqCst);
        sync_active_video_viewers(session);
        sync_audio_pacer_state(session);

        (event_sink)(NativeSignalEvent::Offer {
            viewer_id,
            sdp: final_sdp,
        });

        Ok(count)
    }

    pub async fn handle_answer(&mut self, viewer_id: &str, sdp: &str) -> Result<(), String> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let Some(slot) = session.viewers.get_mut(viewer_id) else {
            return Ok(());
        };

        let enhanced = enhance_opus_sdp(sdp);
        let parsed = SessionDescription::parse(&enhanced, SdpType::Answer)
            .or_else(|_| SessionDescription::parse(sdp, SdpType::Answer))
            .map_err(|e| format!("Invalid answer SDP: {e:?}"))?;

        slot.pc
            .set_remote_description(parsed)
            .await
            .map_err(|e| format!("set_remote_description failed: {e:?}"))?;
        slot.has_remote_desc = true;

        for cand in slot.pending_ice.drain(..) {
            let _ = slot.pc.add_ice_candidate(cand).await;
        }

        // Re-push latest cached frame (or request an immediate GPU IDR keyframe) so a
        // newly-answered viewer renders immediately even on a completely static desktop.
        let viewer_tier = slot.tier;
        match &session.video_pipeline {
            BroadcastVideoPipeline::Raw {
                video_source,
                last_frame,
                ..
            } => {
                if let Ok(mut guard) = last_frame.lock() {
                    guard.repush_latest(session.metrics.elapsed_us(), video_source);
                }
            }
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } => {
                coordinator.request_keyframe(viewer_tier);
            }
        }

        Ok(())
    }

    pub async fn handle_ice(
        &mut self,
        viewer_id: &str,
        cand_dto: NativeIceCandidateDto,
    ) -> Result<(), String> {
        if cand_dto.candidate.trim().is_empty() {
            return Ok(());
        }
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let Some(slot) = session.viewers.get_mut(viewer_id) else {
            return Ok(());
        };

        let sdp_mid = cand_dto.sdp_mid.as_deref().unwrap_or("0");
        let mline = cand_dto.sdp_mline_index.unwrap_or(0);
        let Ok(cand) = IceCandidate::parse(sdp_mid, mline, &cand_dto.candidate) else {
            return Ok(());
        };

        if slot.has_remote_desc {
            let _ = slot.pc.add_ice_candidate(cand).await;
        } else {
            slot.pending_ice.push(cand);
        }
        Ok(())
    }

    pub fn remove_viewer(&mut self, viewer_id: &str) -> usize {
        let Some(session) = self.session.as_mut() else {
            return 0;
        };
        if let Some(slot) = session.viewers.remove(viewer_id) {
            close_peer_connection(&slot.pc);
        }
        let count = session.viewers.len();
        session.viewer_count_atomic.store(count, Ordering::SeqCst);
        sync_active_video_viewers(session);
        if count == 0 {
            if let Ok(mut q) = session.audio_pcm_queue.lock() {
                q.clear();
            }
        }
        sync_audio_pacer_state(session);
        count
    }

    pub fn stop_broadcast(&mut self) {
        if let Some(session) = self.session.take() {
            session.shutdown();
        }
    }

    /// Phase 1 of lock-free stats collection: snapshots capture metrics and clones viewer
    /// `PeerConnection` handles so the caller can release the mutex before awaiting `get_stats()`.
    pub(crate) fn prepare_stats_snapshot(
        &mut self,
    ) -> Option<(StatsHeader, Vec<(String, PeerConnection)>)> {
        let session = self.session.as_mut()?;

        let now = Instant::now();
        let dt_cap = now
            .duration_since(session.last_stats_sample_at)
            .as_secs_f64()
            .max(0.001);
        let cur_frames = session.metrics.frames_captured.load(Ordering::Relaxed);
        let cur_buf_us = session.metrics.buf_total_us.load(Ordering::Relaxed);
        let cur_yuv_us = session.metrics.yuv_total_us.load(Ordering::Relaxed);
        let cur_gpu_encode_us = session.metrics.gpu_encode_total_us.load(Ordering::Relaxed);

        let df = cur_frames.saturating_sub(session.last_cap_frames);
        let capture_fps = df as f64 / dt_cap;
        let readback_ms = if df > 0 {
            cur_buf_us.saturating_sub(session.last_buf_us) as f64 / df as f64 / 1000.0
        } else {
            0.0
        };
        let yuv_ms = if df > 0 {
            cur_yuv_us.saturating_sub(session.last_yuv_us) as f64 / df as f64 / 1000.0
        } else {
            0.0
        };
        let gpu_encode_ms = if df > 0 {
            cur_gpu_encode_us.saturating_sub(session.last_gpu_encode_us) as f64 / df as f64 / 1000.0
        } else {
            0.0
        };

        session.last_cap_frames = cur_frames;
        session.last_buf_us = cur_buf_us;
        session.last_yuv_us = cur_yuv_us;
        session.last_gpu_encode_us = cur_gpu_encode_us;
        session.last_stats_sample_at = now;

        let header = StatsHeader {
            session_id: session.session_id,
            source_title: session.source_title.clone(),
            capture_width: session.metrics.last_width.load(Ordering::Relaxed),
            capture_height: session.metrics.last_height.load(Ordering::Relaxed),
            capture_fps,
            readback_ms,
            yuv_ms,
            gpu_encode_ms,
        };

        let targets = session
            .viewers
            .iter()
            .map(|(viewer_id, slot)| (viewer_id.clone(), slot.pc.clone()))
            .collect();

        Some((header, targets))
    }

    /// Snapshots visible viewer `PeerConnection` handles for the independent BWE routing task.
    /// Returns `None` when not in HW single-encode mode or when no video viewers are visible.
    pub(crate) fn prepare_bwe_targets(&self) -> Option<(u64, Vec<(String, PeerConnection)>)> {
        let session = self.session.as_ref()?;
        if !session.video_pipeline.is_hw_encoded() {
            return None;
        }
        if session.active_video_viewers_atomic.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let targets = session
            .viewers
            .iter()
            .filter(|(_, slot)| slot.visible)
            .map(|(viewer_id, slot)| (viewer_id.clone(), slot.pc.clone()))
            .collect();
        Some((session.session_id, targets))
    }

    /// Runs automatic Full <-> Light BWE tier routing and Light bitrate adaptation independently
    /// of UI stats polling so routing stays active even when the broadcaster window is minimized.
    pub(crate) fn apply_bwe_routing(
        &mut self,
        session_id: u64,
        raw_viewers: &[RawViewerStats],
    ) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if session.session_id != session_id {
            return;
        }
        let (light_disabled, cur_light_kbps) = match &session.video_pipeline {
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } => (
                coordinator.is_light_disabled(),
                coordinator.light_bitrate_kbps.load(Ordering::Relaxed),
            ),
            BroadcastVideoPipeline::Raw { .. } => return,
        };

        let (cap_w, cap_h) = current_capture_output_dims(session);
        let full_bitrate_kbps = session.bitrate_kbps;
        let light_cap_kbps = compute_light_tier_cap_kbps(full_bitrate_kbps);
        let healthy_full_threshold = full_bitrate_kbps.saturating_mul(70) / 100;

        let mut any_tier_switched = false;
        let mut min_light_target_kbps: Option<u32> = None;

        if light_disabled {
            for slot in session.viewers.values_mut() {
                if slot.tier == HwVideoTier::Light {
                    slot.bwe_demoted = false;
                    if switch_viewer_hw_tier(&session.video_pipeline, slot, HwVideoTier::Full) {
                        any_tier_switched = true;
                    }
                }
            }
        } else {
            for raw in raw_viewers {
                let Some(slot) = session.viewers.get_mut(&raw.viewer_id) else {
                    continue;
                };
                if !slot.visible || raw.state != "connected" {
                    continue;
                }

                // Decay backoff cooldown once a viewer stays healthy on Full for >= 60 s.
                if slot.tier == HwVideoTier::Full
                    && slot.promote_cooldown_secs > 6
                    && raw.quality_limitation == "none"
                    && raw.target_bitrate_kbps >= healthy_full_threshold
                    && slot.last_tier_switch_at.elapsed() >= Duration::from_secs(60)
                {
                    slot.promote_cooldown_secs = 6;
                }

                let viewport_wants_light = should_use_light_for_viewport(
                    cap_w,
                    cap_h,
                    slot.requested_max_width,
                    slot.requested_max_height,
                );
                let action = evaluate_bwe_tier_step(
                    slot.tier,
                    slot.bwe_demoted,
                    viewport_wants_light,
                    &raw.quality_limitation,
                    raw.target_bitrate_kbps,
                    full_bitrate_kbps,
                    cur_light_kbps,
                    light_cap_kbps,
                    slot.last_tier_switch_at.elapsed(),
                    slot.promote_cooldown_secs,
                    &mut slot.low_bwe_streak,
                    &mut slot.high_bwe_streak,
                );
                match action {
                    BweTierAction::DemoteToLight => {
                        slot.bwe_demoted = true;
                        slot.promote_cooldown_secs =
                            (slot.promote_cooldown_secs.saturating_mul(2)).min(48);
                        if switch_viewer_hw_tier(
                            &session.video_pipeline,
                            slot,
                            HwVideoTier::Light,
                        ) {
                            any_tier_switched = true;
                        }
                    }
                    BweTierAction::PromoteToFull => {
                        slot.bwe_demoted = false;
                        if switch_viewer_hw_tier(
                            &session.video_pipeline,
                            slot,
                            HwVideoTier::Full,
                        ) {
                            any_tier_switched = true;
                        }
                    }
                    BweTierAction::Keep => {}
                }

                if slot.tier == HwVideoTier::Light && raw.target_bitrate_kbps > 0 {
                    min_light_target_kbps = Some(match min_light_target_kbps {
                        Some(cur) => cur.min(raw.target_bitrate_kbps),
                        None => raw.target_bitrate_kbps,
                    });
                }
            }
        }

        if any_tier_switched {
            sync_active_video_viewers(session);
        }
        if let BroadcastVideoPipeline::HwEncoded { coordinator, .. } = &session.video_pipeline {
            let next_light_kbps = min_light_target_kbps
                .map(|min_t| min_t.clamp(600, light_cap_kbps))
                .unwrap_or(light_cap_kbps);
            coordinator
                .light_bitrate_kbps
                .store(next_light_kbps, Ordering::Relaxed);
        }
    }

    /// Phase 3 of lock-free stats collection: updates per-viewer byte deltas and assembles
    /// `NativeBroadcastStats` after parallel `get_stats()` calls complete (purely read-only
    /// with respect to HW tier routing, which runs on its own background task).
    pub(crate) fn finalize_stats(
        &mut self,
        header: StatsHeader,
        mut raw_viewers: Vec<RawViewerStats>,
    ) -> NativeBroadcastStats {
        let Some(session) = self.session.as_mut() else {
            return NativeBroadcastStats::inactive();
        };
        if session.session_id != header.session_id {
            return NativeBroadcastStats::inactive();
        }

        raw_viewers.sort_by(|a, b| a.viewer_id.cmp(&b.viewer_id));

        let (hw_single_encode, hw_badge, active_hw_tiers) = match &session.video_pipeline {
            BroadcastVideoPipeline::HwEncoded { coordinator, .. } => (
                true,
                coordinator.encoder_badge.clone(),
                coordinator.active_tier_count(),
            ),
            BroadcastVideoPipeline::Raw { .. } => (false, String::new(), 0),
        };

        let mut viewers_stats = Vec::with_capacity(raw_viewers.len());
        let mut total_bitrate_kbps = 0u32;
        let mut primary_encoder = if hw_single_encode {
            hw_badge.clone()
        } else {
            String::new()
        };
        let mut primary_hw = hw_single_encode;

        for raw in raw_viewers {
            let Some(slot) = session.viewers.get_mut(&raw.viewer_id) else {
                continue;
            };

            let bitrate_kbps = if let Some(bytes_sent) = raw.bytes_sent {
                compute_viewer_bitrate_delta(
                    bytes_sent,
                    raw.sampled_at,
                    &mut slot.last_bytes_sent,
                    &mut slot.last_stats_at,
                )
            } else {
                0
            };

            let viewer_encoder_impl = if hw_single_encode {
                hw_badge.clone()
            } else {
                raw.encoder_implementation
            };
            let viewer_is_hw = if hw_single_encode {
                true
            } else {
                raw.is_hardware_encoder
            };
            let viewer_tier = if hw_single_encode {
                match slot.tier {
                    HwVideoTier::Full => "full".to_string(),
                    HwVideoTier::Light => "light".to_string(),
                }
            } else {
                String::new()
            };

            if primary_encoder.is_empty() && !viewer_encoder_impl.is_empty() {
                primary_encoder = viewer_encoder_impl.clone();
                primary_hw = viewer_is_hw;
            }
            total_bitrate_kbps = total_bitrate_kbps.saturating_add(bitrate_kbps);

            viewers_stats.push(NativeViewerStats {
                viewer_id: raw.viewer_id,
                state: raw.state,
                width: raw.width,
                height: raw.height,
                fps: raw.fps,
                bitrate_kbps,
                target_bitrate_kbps: raw.target_bitrate_kbps,
                encoder_implementation: viewer_encoder_impl,
                is_hardware_encoder: viewer_is_hw,
                rtt_ms: raw.rtt_ms,
                quality_limitation: raw.quality_limitation,
                tier: viewer_tier,
            });
        }

        NativeBroadcastStats {
            is_active: true,
            source_title: header.source_title,
            capture_width: header.capture_width,
            capture_height: header.capture_height,
            capture_fps: header.capture_fps,
            readback_ms: header.readback_ms,
            yuv_ms: header.yuv_ms,
            gpu_encode_ms: header.gpu_encode_ms,
            viewer_count: session.viewers.len(),
            active_video_viewers: session.active_video_viewers_atomic.load(Ordering::Relaxed),
            encoder_implementation: primary_encoder,
            is_hardware_encoder: primary_hw,
            hw_single_encode,
            active_hw_tiers,
            total_bitrate_kbps,
            viewers: viewers_stats,
        }
    }

    #[cfg(test)]
    pub async fn get_stats(&mut self) -> NativeBroadcastStats {
        let Some((header, targets)) = self.prepare_stats_snapshot() else {
            return NativeBroadcastStats::inactive();
        };
        let raw_viewers = collect_viewer_stats_parallel(targets).await;
        self.finalize_stats(header, raw_viewers)
    }
}

fn sync_audio_pacer_state(session: &BroadcastSession) {
    let viewer_count = session.viewers.len();
    let should_run = viewer_count > 0 && session.has_audio;
    session
        .audio_pacer_ctrl
        .set_active(should_run, viewer_count > 0);
}

fn apply_audio_choice(
    session: &mut BroadcastSession,
    choice: NativeAudioChoice,
    own_pid: u32,
) -> NativeAudioStatus {
    if let Some(old_cap) = session.audio_capture.take() {
        old_cap.stop();
    }
    if let Ok(mut q) = session.audio_pcm_queue.lock() {
        q.clear();
    }
    session.audio_choice = choice.clone();

    if matches!(choice, NativeAudioChoice::Off) {
        session.audio_track.set_enabled(false);
        session.has_audio = false;
        session.audio_label = None;
        sync_audio_pacer_state(session);
        return NativeAudioStatus {
            has_audio: false,
            audio_label: None,
            audio_warning: None,
        };
    }

    let (target, display_label): (LoopbackTarget, Option<String>) = match &choice {
        NativeAudioChoice::Auto => {
            if session.source_kind == CaptureSourceKind::Window {
                if let Some(pid) = session.source_pid {
                    (
                        LoopbackTarget::IncludeProcessTree(pid),
                        session.source_app_name.clone(),
                    )
                } else {
                    (LoopbackTarget::AllExceptSelf(own_pid), None)
                }
            } else {
                (LoopbackTarget::AllExceptSelf(own_pid), None)
            }
        }
        NativeAudioChoice::All => (LoopbackTarget::AllExceptSelf(own_pid), None),
        NativeAudioChoice::App { pid, label } => (
            LoopbackTarget::IncludeProcessTree(*pid),
            label.clone(),
        ),
        NativeAudioChoice::Off => unreachable!(),
    };

    let queue_ref = Arc::clone(&session.audio_pcm_queue);
    let viewers_ref = Arc::clone(&session.viewer_count_atomic);
    let mut scratch_i16 =
        Vec::<i16>::with_capacity(audio::FRAMES_PER_CHUNK * usize::from(audio::CHANNELS));
    match audio::start_capture(target, move |raw_f32_bytes| {
        // Skip float->i16 conversion and queue locking when nobody is watching;
        // returning true keeps WASAPI open for instant audio when the first viewer connects.
        if viewers_ref.load(Ordering::Relaxed) == 0 {
            return true;
        }
        audio::f32_bytes_to_i16_into(raw_f32_bytes, &mut scratch_i16);
        if let Ok(mut q) = queue_ref.lock() {
            q.extend(scratch_i16.iter().copied());
            if q.len() > AUDIO_MAX_QUEUED_SAMPLES {
                let excess = q.len() - AUDIO_MAX_QUEUED_SAMPLES;
                q.drain(..excess);
            }
            true
        } else {
            false
        }
    }) {
        Ok((handle, fmt)) => {
            let label = format_audio_label(fmt.mode, display_label.as_deref(), fmt.target_pid);
            session.audio_capture = Some(handle);
            session.audio_track.set_enabled(true);
            session.has_audio = true;
            session.audio_label = Some(label.clone());
            sync_audio_pacer_state(session);
            NativeAudioStatus {
                has_audio: true,
                audio_label: Some(label),
                audio_warning: None,
            }
        }
        Err(err) => {
            session.audio_track.set_enabled(false);
            session.has_audio = false;
            session.audio_label = None;
            sync_audio_pacer_state(session);
            NativeAudioStatus {
                has_audio: false,
                audio_label: None,
                audio_warning: Some(format!(
                    "Sharing video without audio: native audio capture failed ({err})."
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::sources::list_capture_sources_impl;
    use libwebrtc::peer_connection_factory::RtcConfiguration;
    use libwebrtc::stats::RtcStats;

    #[tokio::test]
    async fn broadcaster_starts_negotiates_and_tears_down_cleanly() {
        let sources = list_capture_sources_impl(std::process::id()).expect("sources");
        let primary = sources
            .into_iter()
            .find(|s| s.kind == CaptureSourceKind::Monitor)
            .expect("at least one monitor");

        let mut broadcaster = NativeBroadcaster::default();

        // Cycle 20 times to verify zero leaks, crashes, or thread hangs across start/add_viewer/stop.
        for i in 0..20 {
            let events = Arc::new(StdMutex::new(Vec::<NativeSignalEvent>::new()));
            let ev_clone = Arc::clone(&events);
            let sink: EventSink = Arc::new(move |ev| {
                if let Ok(mut list) = ev_clone.lock() {
                    list.push(ev);
                }
            });

            let audio_choice = if i % 4 == 0 {
                NativeAudioChoice::All
            } else {
                NativeAudioChoice::Off
            };

            let res = broadcaster
                .start_broadcast(
                    NativeStartOptions {
                        source_id: primary.id.clone(),
                        max_width: 1280,
                        max_height: 720,
                        max_fps: 30,
                        content_hint: "detail".to_string(),
                        bitrate_kbps: 4000,
                        codec: None,
                        audio_choice: audio_choice.clone(),
                        ice_servers: Vec::new(),
                    },
                    sink,
                )
                .expect("start_broadcast");

            assert_eq!(res.source_kind, CaptureSourceKind::Monitor);
            assert_eq!(res.has_audio, matches!(audio_choice, NativeAudioChoice::All));

            let count = broadcaster
                .add_viewer(format!("viewer-{i}"))
                .await
                .expect("add_viewer");
            assert_eq!(count, 1);

            let has_offer = events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, NativeSignalEvent::Offer { sdp, .. } if sdp.contains("stereo=1")));
            assert!(has_offer, "expected SDP offer with stereo=1 Opus enhancement");

            // On first cycle, also verify live quality update, live audio switch, and live
            // source switch keep the viewer connected without dropping viewer_count.
            if i == 0 {
                broadcaster
                    .update_quality(NativeQualityOptions {
                        max_width: Some(1920),
                        max_height: Some(1080),
                        max_fps: Some(60),
                        content_hint: Some("motion".to_string()),
                        bitrate_kbps: Some(6000),
                    })
                    .expect("update_quality");

                let switched_audio = broadcaster
                    .set_audio_source(NativeAudioChoice::Off)
                    .expect("set_audio_source(Off)");
                assert!(!switched_audio.has_audio);

                let switched_source = broadcaster
                    .change_source(NativeChangeSourceOptions {
                        source_id: primary.id.clone(),
                        max_width: Some(1920),
                        max_height: Some(1080),
                        max_fps: Some(30),
                        content_hint: Some("detail".to_string()),
                        bitrate_kbps: Some(6000),
                        audio_choice: Some(NativeAudioChoice::All),
                    })
                    .expect("change_source");
                assert!(switched_source.has_audio);
            }

            let stats = broadcaster.get_stats().await;
            assert!(stats.is_active);
            assert_eq!(stats.viewer_count, 1);
            assert_eq!(stats.active_video_viewers, 1);

            if i == 0 {
                // Verify per-viewer visibility pause & resolution scaling constraints update
                // active_video_viewers accurately and handle repeated no-op updates cleanly.
                broadcaster
                    .update_viewer_constraints(&format!("viewer-{i}"), false, Some(960), Some(540))
                    .expect("update_viewer_constraints(hidden)");
                let hidden_stats = broadcaster.get_stats().await;
                assert_eq!(hidden_stats.viewer_count, 1);
                assert_eq!(hidden_stats.active_video_viewers, 0);

                broadcaster
                    .update_viewer_constraints(&format!("viewer-{i}"), true, Some(960), Some(540))
                    .expect("update_viewer_constraints(visible)");
                broadcaster
                    .update_viewer_constraints(&format!("viewer-{i}"), true, Some(960), Some(540))
                    .expect("update_viewer_constraints(no-op repeat)");
                let resumed_stats = broadcaster.get_stats().await;
                assert_eq!(resumed_stats.active_video_viewers, 1);
            }

            // Capture a stats snapshot before restarting on cycle 0 so cycle 1 can verify
            // stale in-flight stats from an older session_id are rejected cleanly.
            let stale_snapshot = if i == 0 {
                broadcaster.prepare_stats_snapshot()
            } else {
                None
            };

            assert_eq!(broadcaster.remove_viewer(&format!("viewer-{i}")), 0);
            broadcaster.stop_broadcast();
            assert!(!broadcaster.is_active());

            if let Some((stale_header, _)) = stale_snapshot {
                // Restart a fresh session and confirm finalize_stats rejects the old session_id.
                let noop_sink: EventSink = Arc::new(|_| {});
                broadcaster
                    .start_broadcast(
                        NativeStartOptions {
                            source_id: primary.id.clone(),
                            max_width: 1280,
                            max_height: 720,
                            max_fps: 30,
                            content_hint: "detail".to_string(),
                            bitrate_kbps: 4000,
                            codec: None,
                            audio_choice: NativeAudioChoice::Off,
                            ice_servers: Vec::new(),
                        },
                        noop_sink,
                    )
                    .expect("restart for stale stats session_id test");
                let rejected = broadcaster.finalize_stats(stale_header, Vec::new());
                assert!(
                    !rejected.is_active,
                    "finalize_stats must reject header from a prior broadcast session_id"
                );
                broadcaster.stop_broadcast();
                assert!(!broadcaster.is_active());
            }
        }
    }

    #[tokio::test]
    async fn hw_single_encode_lifecycle_tier_switch_and_raw_vp8_fallback() {
        let sources = list_capture_sources_impl(std::process::id()).expect("sources");
        let primary = sources
            .into_iter()
            .find(|s| s.kind == CaptureSourceKind::Monitor)
            .expect("at least one monitor");

        let mut broadcaster = NativeBroadcaster::default();

        // 1. Explicit VP8 codec must cleanly take the Raw fallback path (hw_single_encode == false).
        let noop_sink: EventSink = Arc::new(|_| {});
        broadcaster
            .start_broadcast(
                NativeStartOptions {
                    source_id: primary.id.clone(),
                    max_width: 1280,
                    max_height: 720,
                    max_fps: 30,
                    content_hint: "detail".to_string(),
                    bitrate_kbps: 4000,
                    codec: Some("vp8".to_string()),
                    audio_choice: NativeAudioChoice::Off,
                    ice_servers: Vec::new(),
                },
                noop_sink,
            )
            .expect("start_broadcast(vp8)");
        broadcaster
            .add_viewer("vp8-viewer".to_string())
            .await
            .expect("add_viewer(vp8)");
        let vp8_stats = broadcaster.get_stats().await;
        assert!(vp8_stats.is_active);
        assert!(!vp8_stats.hw_single_encode);
        assert_eq!(vp8_stats.active_hw_tiers, 0);
        broadcaster.stop_broadcast();

        // 2. Auto mode on a GPU host with Windows HW H.264 MFT uses zero-copy HW single-encode,
        //    offers H.264, switches Full -> Light -> Full via set_track(), and tears down cleanly.
        let Some(probe) = probe_hw_h264_encoder() else {
            return;
        };

        let events = Arc::new(StdMutex::new(Vec::<NativeSignalEvent>::new()));
        let ev_clone = Arc::clone(&events);
        let sink: EventSink = Arc::new(move |ev| {
            if let Ok(mut list) = ev_clone.lock() {
                list.push(ev);
            }
        });

        broadcaster
            .start_broadcast(
                NativeStartOptions {
                    source_id: primary.id.clone(),
                    max_width: 1920,
                    max_height: 1080,
                    max_fps: 30,
                    content_hint: "detail".to_string(),
                    bitrate_kbps: 6000,
                    codec: None,
                    audio_choice: NativeAudioChoice::Off,
                    ice_servers: Vec::new(),
                },
                sink,
            )
            .expect("start_broadcast(auto hw)");

        broadcaster
            .add_viewer("v-full".to_string())
            .await
            .expect("add_viewer(v-full)");
        broadcaster
            .add_viewer("v-light".to_string())
            .await
            .expect("add_viewer(v-light)");

        let has_h264_offer = events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, NativeSignalEvent::Offer { sdp, .. } if sdp.contains("H264/90000")));
        assert!(has_h264_offer, "expected H264/90000 in HW single-encode SDP offer");

        // Route v-light to Light tier via small viewport constraints while v-full stays Full.
        broadcaster
            .update_viewer_constraints("v-light", true, Some(960), Some(540))
            .expect("switch v-light to Light");

        // Give WGC + keepalive a brief moment to encode both tiers on real GPU hardware.
        tokio::time::sleep(Duration::from_millis(250)).await;

        let stats_two_tiers = broadcaster.get_stats().await;
        assert!(stats_two_tiers.hw_single_encode);
        assert!(stats_two_tiers.is_hardware_encoder);
        assert_eq!(stats_two_tiers.encoder_implementation, probe.short_badge);
        assert_eq!(stats_two_tiers.viewer_count, 2);
        let full_v = stats_two_tiers
            .viewers
            .iter()
            .find(|v| v.viewer_id == "v-full")
            .unwrap();
        let light_v = stats_two_tiers
            .viewers
            .iter()
            .find(|v| v.viewer_id == "v-light")
            .unwrap();
        assert_eq!(full_v.tier, "full");
        assert_eq!(light_v.tier, "light");

        // Maximizing v-light promotes it back to Full and lets Light tier tear down cleanly.
        broadcaster
            .update_viewer_constraints("v-light", true, Some(1920), Some(1080))
            .expect("promote v-light back to Full");
        tokio::time::sleep(Duration::from_millis(150)).await;

        let stats_one_tier = broadcaster.get_stats().await;
        let promoted_v = stats_one_tier
            .viewers
            .iter()
            .find(|v| v.viewer_id == "v-light")
            .unwrap();
        assert_eq!(promoted_v.tier, "full");
        assert!(
            stats_one_tier.active_hw_tiers <= 1,
            "Light GPU tier must lazily tear down when 0 viewers remain (got {})",
            stats_one_tier.active_hw_tiers
        );

        broadcaster.stop_broadcast();
        assert!(!broadcaster.is_active());
    }

    #[tokio::test]
    async fn hw_single_encode_end_to_end_loopback_rtp_and_live_tier_switch() {
        let Some(probe) = probe_hw_h264_encoder() else {
            return;
        };

        let sources = list_capture_sources_impl(std::process::id()).expect("sources");
        let primary = sources
            .into_iter()
            .find(|s| s.kind == CaptureSourceKind::Monitor)
            .expect("at least one monitor");

        let mut broadcaster = NativeBroadcaster::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<NativeSignalEvent>();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = tx.send(ev);
        });

        broadcaster
            .start_broadcast(
                NativeStartOptions {
                    source_id: primary.id.clone(),
                    max_width: 1920,
                    max_height: 1080,
                    max_fps: 30,
                    content_hint: "detail".to_string(),
                    bitrate_kbps: 4000,
                    codec: None,
                    audio_choice: NativeAudioChoice::Off,
                    ice_servers: Vec::new(),
                },
                sink,
            )
            .expect("start_broadcast");

        broadcaster
            .add_viewer("loopback-1".to_string())
            .await
            .expect("add_viewer");

        // Grab SDP Offer emitted by broadcaster.
        let mut offer_sdp = None;
        let mut host_candidates = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(NativeSignalEvent::Offer { sdp, .. })) => {
                    offer_sdp = Some(sdp);
                    break;
                }
                Ok(Some(NativeSignalEvent::IceCandidate { candidate, .. })) => {
                    host_candidates.push(candidate);
                }
                _ => {}
            }
        }
        let offer_sdp = offer_sdp.expect("broadcaster must emit SDP offer");
        let first_h264_pt = offer_sdp.lines().find_map(|l| {
            l.strip_prefix("a=rtpmap:")
                .and_then(|rest| rest.strip_suffix(" H264/90000"))
        });
        let first_h264_fmtp = first_h264_pt.and_then(|pt| {
            let prefix = format!("a=fmtp:{pt} ");
            offer_sdp.lines().find(|l| l.starts_with(&prefix))
        });
        assert!(
            first_h264_fmtp
                .is_some_and(|l| l.contains("profile-level-id=42e0") && l.contains("packetization-mode=1")),
            "expected first H.264 codec to prefer Constrained Baseline 42e0 + packetization-mode=1, got: {first_h264_fmtp:?}"
        );

        // Spin up a real receiving WebRTC PeerConnection to complete Offer/Answer + ICE.
        let rx_factory = PeerConnectionFactory::default();
        rx_factory.set_adm_recording_enabled(false);
        rx_factory.set_adm_playout_enabled(false);
        let mut rx_cfg = RtcConfiguration::default();
        rx_cfg.ice_servers = Vec::new();
        let rx_pc = rx_factory
            .create_peer_connection(rx_cfg)
            .expect("create receiver pc");

        let (rx_ice_tx, mut rx_ice_rx) =
            tokio::sync::mpsc::unbounded_channel::<NativeIceCandidateDto>();
        rx_pc.on_ice_candidate(Some(Box::new(move |cand| {
            let _ = rx_ice_tx.send(NativeIceCandidateDto {
                candidate: cand.candidate(),
                sdp_mid: Some(cand.sdp_mid()),
                sdp_mline_index: Some(cand.sdp_mline_index()),
            });
        })));

        let parsed_offer = SessionDescription::parse(&offer_sdp, SdpType::Offer)
            .expect("parse broadcaster offer");
        rx_pc
            .set_remote_description(parsed_offer)
            .await
            .expect("rx set_remote_description");

        let answer = rx_pc
            .create_answer(libwebrtc::peer_connection::AnswerOptions::default())
            .await
            .expect("rx create_answer");
        let answer_sdp = answer.to_string();
        rx_pc
            .set_local_description(answer)
            .await
            .expect("rx set_local_description");

        broadcaster
            .handle_answer("loopback-1", &answer_sdp)
            .await
            .expect("broadcaster handle_answer");

        // Exchange ICE candidates until both sides connect and RTP packets flow.
        for cand in host_candidates.drain(..) {
            if let Ok(parsed) = IceCandidate::parse(
                cand.sdp_mid.as_deref().unwrap_or("0"),
                cand.sdp_mline_index.unwrap_or(0),
                &cand.candidate,
            ) {
                let _ = rx_pc.add_ice_candidate(parsed).await;
            }
        }

        let connect_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut connected = false;
        let mut sent_video_packets = false;
        let mut full_stats_dims = (0u32, 0u32);
        while tokio::time::Instant::now() < connect_deadline {
            while let Ok(ev) = rx.try_recv() {
                if let NativeSignalEvent::IceCandidate { candidate, .. } = ev {
                    if let Ok(parsed) = IceCandidate::parse(
                        candidate.sdp_mid.as_deref().unwrap_or("0"),
                        candidate.sdp_mline_index.unwrap_or(0),
                        &candidate.candidate,
                    ) {
                        let _ = rx_pc.add_ice_candidate(parsed).await;
                    }
                }
            }
            while let Ok(cand) = rx_ice_rx.try_recv() {
                let _ = broadcaster.handle_ice("loopback-1", cand).await;
            }

            let stats = broadcaster.get_stats().await;
            if let Some(v) = stats.viewers.first() {
                if v.state == "connected" {
                    connected = true;
                }
                if v.width > 0 && v.height > 0 && stats.total_bitrate_kbps > 0 {
                    sent_video_packets = true;
                    full_stats_dims = (v.width, v.height);
                    eprintln!(
                        "Loopback Full-tier connected: {}x{} @ {:.1} fps, {} kbps, enc={} (hw={}, tiers={})",
                        v.width,
                        v.height,
                        v.fps,
                        v.bitrate_kbps,
                        v.encoder_implementation,
                        v.is_hardware_encoder,
                        stats.active_hw_tiers
                    );
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        assert!(connected, "loopback PeerConnection must reach connected state");
        assert!(
            sent_video_packets,
            "PassthroughVideoEncoder must transmit real {} H.264 RTP packets over WebRTC",
            probe.short_badge
        );

        // Verify the remote receiver actually decoded our NVENC Annex-B H.264 bitstream!
        let mut decoded_full = 0u32;
        let decode_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < decode_deadline {
            if let Ok(rx_stats) = rx_pc.get_stats().await {
                for st in rx_stats {
                    if let RtcStats::InboundRtp(i) = st {
                        if i.stream.kind == "video" && i.inbound.frames_decoded > 0 {
                            decoded_full = i.inbound.frames_decoded;
                            eprintln!(
                                "Loopback receiver decoded {} Full-tier frames ({}x{})",
                                decoded_full, i.inbound.frame_width, i.inbound.frame_height
                            );
                            break;
                        }
                    }
                }
            }
            if decoded_full > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            decoded_full > 0,
            "remote WebRTC decoder must decode at least 1 Full-tier NVENC H.264 frame"
        );

        // Now live-switch the connected viewer to Light tier via RtpSender::set_track() with zero renegotiation!
        broadcaster
            .update_viewer_constraints("loopback-1", true, Some(960), Some(540))
            .expect("switch connected viewer to Light");

        let switch_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let mut saw_light_frame = false;
        let mut decoded_light = false;
        while tokio::time::Instant::now() < switch_deadline {
            let stats = broadcaster.get_stats().await;
            if let Some(v) = stats.viewers.first() {
                if v.tier == "light" && v.width > 0 && v.width <= 1280 && v.height <= 720 {
                    saw_light_frame = true;
                }
            }
            if saw_light_frame {
                if let Ok(rx_stats) = rx_pc.get_stats().await {
                    for st in rx_stats {
                        if let RtcStats::InboundRtp(i) = st {
                            if i.stream.kind == "video"
                                && i.inbound.frames_decoded > decoded_full
                                && i.inbound.frame_width > 0
                                && i.inbound.frame_width <= 1280
                                && i.inbound.frame_height <= 720
                            {
                                eprintln!(
                                    "Loopback receiver decoded Light-tier switch seamlessly: {}x{} (was {}x{}, total decoded={})",
                                    i.inbound.frame_width,
                                    i.inbound.frame_height,
                                    full_stats_dims.0,
                                    full_stats_dims.1,
                                    i.inbound.frames_decoded
                                );
                                decoded_light = true;
                                break;
                            }
                        }
                    }
                }
                if decoded_light {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        assert!(
            saw_light_frame && decoded_light,
            "live set_track() switch to Light tier must deliver and decode <= 1280x720 H.264 frames without reconnect (sent={saw_light_frame}, decoded={decoded_light})"
        );

        close_peer_connection(&rx_pc);
        broadcaster.stop_broadcast();
        assert!(!broadcaster.is_active());
    }
}

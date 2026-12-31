use std::time::Duration;

use libwebrtc::peer_connection_factory::{
    ContinualGatheringPolicy, IceServer, IceTransportsType, PeerConnectionFactory, RtcConfiguration,
};
use libwebrtc::rtp_parameters::{DegradationPreference, RtpCodecCapability};
use libwebrtc::rtp_sender::VideoEncoderBackend;
use libwebrtc::video_codec::VideoCodec;
use libwebrtc::MediaType;

use super::capture::compute_scaled_dimensions;
use super::hw_coordinator::HwVideoTier;
use super::signaling::NativeIceServer;

const DEFAULT_STUN_URL: &str = "stun:stun.l.google.com:19302";

pub(crate) fn degradation_for_hint(content_hint: &str) -> DegradationPreference {
    if content_hint.eq_ignore_ascii_case("motion") {
        DegradationPreference::Balanced
    } else {
        DegradationPreference::MaintainResolution
    }
}

pub(crate) fn resolve_preferred_video_mime(
    requested_codec: Option<&str>,
    has_hw_h264: bool,
) -> &'static str {
    match requested_codec
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("vp8") => "video/vp8",
        Some("vp9") => "video/vp9",
        Some("h264") => "video/h264",
        Some("av1") => "video/av1",
        _ => {
            if has_hw_h264 {
                "video/h264"
            } else {
                // Default software Auto directly to VP8 instead of software VP9 (~1.5-2x lower
                // CPU per viewer across multi-viewer P2P mesh sessions). Users can still pick
                // VP9 explicitly in the Source Picker if desired.
                "video/vp8"
            }
        }
    }
}

pub(crate) fn should_attempt_hw_single_encode(requested_codec: Option<&str>) -> bool {
    match requested_codec
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") | Some("auto") | Some("h264") => true,
        _ => false,
    }
}

pub(crate) fn select_preferred_video_codecs_for_mode(
    factory: &PeerConnectionFactory,
    requested_codec: Option<&str>,
    hw_preencoded_h264: bool,
) -> Vec<RtpCodecCapability> {
    let caps = factory.get_rtp_sender_capabilities(MediaType::Video);
    if caps.codecs.is_empty() {
        return Vec::new();
    }

    let preferred_mime = if hw_preencoded_h264 {
        "video/h264"
    } else {
        let hw_codecs = factory.video_encoder_codecs(VideoEncoderBackend::Hardware);
        resolve_preferred_video_mime(requested_codec, hw_codecs.contains(&VideoCodec::H264))
    };

    let mut primary = Vec::new();
    let mut rest = Vec::new();
    for codec in caps.codecs {
        if codec.mime_type.eq_ignore_ascii_case(preferred_mime) {
            primary.push(codec);
        } else {
            rest.push(codec);
        }
    }

    if preferred_mime.eq_ignore_ascii_case("video/h264") && primary.len() > 1 {
        // Prefer Constrained Baseline (42e0xx) + packetization-mode=1 first for universal
        // browser interoperability and exact alignment with libwebrtc's PassthroughVideoEncoder.
        primary.sort_by_key(|codec| {
            let fmtp = codec
                .sdp_fmtp_line
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_cb = fmtp.contains("profile-level-id=42e0");
            let is_base = fmtp.contains("profile-level-id=4200");
            let is_mode1 = fmtp.contains("packetization-mode=1");
            match (is_cb, is_base, is_mode1) {
                (true, _, true) => 0u8,
                (false, true, true) => 1,
                (true, _, false) => 2,
                (false, true, false) => 3,
                (_, _, true) => 4,
                _ => 5,
            }
        });
    }

    if primary.is_empty() {
        rest
    } else if hw_preencoded_h264 {
        // In PreEncoded H.264 mode, never advertise VP8/VP9/AV1 fallback codecs that the
        // passthrough encoder cannot produce; keep only transport companions (RTX/FEC/RED).
        for codec in rest {
            let mime = codec.mime_type.as_str();
            if mime.eq_ignore_ascii_case("video/rtx")
                || mime.eq_ignore_ascii_case("video/red")
                || mime.eq_ignore_ascii_case("video/ulpfec")
                || mime.eq_ignore_ascii_case("video/flexfec-03")
            {
                primary.push(codec);
            }
        }
        primary
    } else {
        primary.extend(rest);
        primary
    }
}

pub(crate) fn build_rtc_config(ice_servers: &[NativeIceServer]) -> RtcConfiguration {
    let mut cfg = RtcConfiguration::default();
    // Gather once per viewer PC instead of keeping continual ICE re-gathering timers
    // alive on every outbound connection; on failure, viewers tear down cleanly and can re-watch.
    cfg.continual_gathering_policy = ContinualGatheringPolicy::GatherOnce;
    cfg.ice_transport_type = IceTransportsType::All;

    if ice_servers.is_empty() {
        cfg.ice_servers = vec![IceServer {
            urls: vec![DEFAULT_STUN_URL.to_string()],
            username: String::new(),
            password: String::new(),
        }];
    } else {
        cfg.ice_servers = ice_servers
            .iter()
            .filter(|s| !s.urls.is_empty())
            .map(|s| IceServer {
                urls: s.urls.clone(),
                username: s.username.clone().unwrap_or_default(),
                password: s.password.clone().unwrap_or_default(),
            })
            .collect();
    }

    cfg
}

/// Computes the discrete `scale_resolution_down_by` factor (`1.0..=4.0`) for a viewer displaying
/// the stream inside `(req_w, req_h)` physical pixels using `object-fit: contain`.
/// Uses a 1.25x headroom threshold and rounds downward to clean steps so text is never undersampled.
pub(crate) fn compute_viewer_scale_down(
    cap_w: u32,
    cap_h: u32,
    req_w: Option<u32>,
    req_h: Option<u32>,
) -> f64 {
    let (Some(rw), Some(rh)) = (req_w, req_h) else {
        return 1.0;
    };
    if cap_w == 0 || cap_h == 0 || rw == 0 || rh == 0 {
        return 1.0;
    }

    let raw = (f64::from(cap_w) / f64::from(rw)).max(f64::from(cap_h) / f64::from(rh));
    if !raw.is_finite() || raw < 1.25 {
        return 1.0;
    }

    // Never scale below 320x180 so tiny preview windows stay legible.
    let max_allowed_w = (f64::from(cap_w) / 320.0).max(1.0);
    let max_allowed_h = (f64::from(cap_h) / 180.0).max(1.0);
    let capped = raw.min(max_allowed_w).min(max_allowed_h).min(4.0);

    const STEPS: [f64; 6] = [4.0, 3.0, 2.5, 2.0, 1.5, 1.25];
    for step in STEPS {
        if capped >= step {
            return step;
        }
    }
    1.0
}

pub(crate) fn resolve_capture_output_dims(
    initial_source_w: u32,
    initial_source_h: u32,
    live_raw_w: u32,
    live_raw_h: u32,
    max_w: u32,
    max_h: u32,
) -> (u32, u32) {
    let raw_w = if live_raw_w > 0 {
        live_raw_w
    } else {
        initial_source_w
    };
    let raw_h = if live_raw_h > 0 {
        live_raw_h
    } else {
        initial_source_h
    };
    compute_scaled_dimensions(raw_w.max(64), raw_h.max(64), max_w, max_h)
}

/// Upper bitrate cap for the Light GPU tier (e.g., 6 Mbps Full -> 2.0 Mbps Light).
pub(crate) fn compute_light_tier_cap_kbps(full_bitrate_kbps: u32) -> u32 {
    (full_bitrate_kbps / 3).clamp(800, 2500)
}

/// Returns `true` when a viewer's physical viewport is small enough that the Light GPU tier
/// (<= 720p30) delivers crisp text while saving encoder work and upload bandwidth.
pub(crate) fn should_use_light_for_viewport(
    cap_w: u32,
    cap_h: u32,
    req_w: Option<u32>,
    req_h: Option<u32>,
) -> bool {
    compute_viewer_scale_down(cap_w, cap_h, req_w, req_h) >= 1.5
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BweTierAction {
    Keep,
    DemoteToLight,
    PromoteToFull,
}

/// Pure hysteresis decision for automatic Full <-> Light BWE tier routing so one slow viewer
/// moves to the Light GPU tier without dragging down healthy Full-tier viewers, and never flaps.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_bwe_tier_step(
    current_tier: HwVideoTier,
    bwe_demoted: bool,
    viewport_wants_light: bool,
    quality_limitation: &str,
    target_bitrate_kbps: u32,
    full_bitrate_kbps: u32,
    light_target_kbps: u32,
    light_cap_kbps: u32,
    since_last_switch: Duration,
    promote_cooldown_secs: u64,
    low_bwe_streak: &mut u8,
    high_bwe_streak: &mut u8,
) -> BweTierAction {
    match current_tier {
        HwVideoTier::Full => {
            *high_bwe_streak = 0;
            let low_bwe = quality_limitation == "bandwidth"
                || (target_bitrate_kbps > 0
                    && target_bitrate_kbps < (full_bitrate_kbps.saturating_mul(55) / 100));
            if low_bwe {
                *low_bwe_streak = low_bwe_streak.saturating_add(1);
                if *low_bwe_streak >= 2 {
                    *low_bwe_streak = 0;
                    return BweTierAction::DemoteToLight;
                }
            } else {
                *low_bwe_streak = 0;
            }
            BweTierAction::Keep
        }
        HwVideoTier::Light => {
            *low_bwe_streak = 0;
            if !bwe_demoted || viewport_wants_light {
                *high_bwe_streak = 0;
                return BweTierAction::Keep;
            }
            let promote_threshold = (full_bitrate_kbps.saturating_mul(70) / 100)
                .max(light_target_kbps.saturating_mul(110) / 100)
                .max(light_cap_kbps * 90 / 100);
            let healthy = quality_limitation == "none"
                && target_bitrate_kbps >= promote_threshold
                && since_last_switch >= Duration::from_secs(promote_cooldown_secs);
            if healthy {
                *high_bwe_streak = high_bwe_streak.saturating_add(1);
                if *high_bwe_streak >= 3 {
                    *high_bwe_streak = 0;
                    return BweTierAction::PromoteToFull;
                }
            } else {
                *high_bwe_streak = 0;
            }
            BweTierAction::Keep
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_scale_down_preserves_sharpness_and_steps_cleanly() {
        // Near-native or larger display -> keep 1.0
        assert_eq!(compute_viewer_scale_down(1920, 1080, None, None), 1.0);
        assert_eq!(compute_viewer_scale_down(1920, 1080, Some(1920), Some(1080)), 1.0);
        assert_eq!(compute_viewer_scale_down(1920, 1080, Some(2560), Some(1440)), 1.0);
        assert_eq!(compute_viewer_scale_down(1920, 1080, Some(1600), Some(900)), 1.0);

        // Common windowed sizes -> discrete clean steps
        assert_eq!(compute_viewer_scale_down(1920, 1080, Some(1280), Some(720)), 1.5);
        assert_eq!(compute_viewer_scale_down(1920, 1080, Some(960), Some(540)), 2.0);
        assert_eq!(compute_viewer_scale_down(2560, 1440, Some(1280), Some(720)), 2.0);
        assert_eq!(compute_viewer_scale_down(3840, 2160, Some(960), Some(540)), 4.0);

        // Letterboxed height constrains object-fit: contain box
        assert_eq!(compute_viewer_scale_down(1920, 1080, Some(1920), Some(540)), 2.0);

        // Never scale tiny windows below 320x180
        assert_eq!(compute_viewer_scale_down(640, 360, Some(100), Some(100)), 2.0);
    }

    #[test]
    fn capture_output_dims_tracks_window_growth_and_quality_caps() {
        // Before first WGC frame arrives (live raw = 0), fall back to initial source size.
        assert_eq!(
            resolve_capture_output_dims(800, 600, 0, 0, 1920, 1080),
            (800, 600)
        );

        // Shared window started at 800x600 then maximized to 1920x1080 -> uses live size.
        assert_eq!(
            resolve_capture_output_dims(800, 600, 1920, 1080, 1920, 1080),
            (1920, 1080)
        );

        // 1440p monitor upgraded from 1080p cap to native (0x0) -> immediately reflects 1440p.
        assert_eq!(
            resolve_capture_output_dims(2560, 1440, 2560, 1440, 0, 0),
            (2560, 1440)
        );

        // 1440p monitor capped down to 1080p -> bounded by active quality limit.
        assert_eq!(
            resolve_capture_output_dims(2560, 1440, 2560, 1440, 1920, 1080),
            (1920, 1080)
        );
    }

    #[test]
    fn preferred_video_mime_uses_hw_h264_else_vp8_and_honors_overrides() {
        assert_eq!(resolve_preferred_video_mime(None, true), "video/h264");
        assert_eq!(resolve_preferred_video_mime(Some("auto"), true), "video/h264");
        assert_eq!(resolve_preferred_video_mime(None, false), "video/vp8");
        assert_eq!(resolve_preferred_video_mime(Some("auto"), false), "video/vp8");
        assert_eq!(resolve_preferred_video_mime(Some("vp9"), false), "video/vp9");
        assert_eq!(resolve_preferred_video_mime(Some("vp9"), true), "video/vp9");
        assert_eq!(resolve_preferred_video_mime(Some("h264"), false), "video/h264");
    }

    #[test]
    fn hw_single_encode_codec_policy_honors_explicit_overrides() {
        assert!(should_attempt_hw_single_encode(None));
        assert!(should_attempt_hw_single_encode(Some("")));
        assert!(should_attempt_hw_single_encode(Some("auto")));
        assert!(should_attempt_hw_single_encode(Some("AUTO")));
        assert!(should_attempt_hw_single_encode(Some("h264")));
        assert!(should_attempt_hw_single_encode(Some("H264")));
        assert!(!should_attempt_hw_single_encode(Some("vp8")));
        assert!(!should_attempt_hw_single_encode(Some("vp9")));
        assert!(!should_attempt_hw_single_encode(Some("av1")));
    }

    #[test]
    fn light_tier_cap_and_viewport_threshold_scale_sensibly() {
        assert_eq!(compute_light_tier_cap_kbps(6000), 2000);
        assert_eq!(compute_light_tier_cap_kbps(1500), 800);
        assert_eq!(compute_light_tier_cap_kbps(12000), 2500);

        // Full-screen or large 1080p viewport -> stays on Full tier.
        assert!(!should_use_light_for_viewport(1920, 1080, None, None));
        assert!(!should_use_light_for_viewport(1920, 1080, Some(1920), Some(1080)));
        assert!(!should_use_light_for_viewport(1920, 1080, Some(1600), Some(900)));

        // Small windowed viewport (scale >= 1.5x) -> routes to Light GPU tier.
        assert!(should_use_light_for_viewport(1920, 1080, Some(1280), Some(720)));
        assert!(should_use_light_for_viewport(1920, 1080, Some(960), Some(540)));
    }

    #[test]
    fn bwe_tier_router_demotes_and_promotes_with_hysteresis_and_cooldown() {
        let mut low_streak = 0u8;
        let mut high_streak = 0u8;

        // 1 low-BWE tick is absorbed (no flap on single spike).
        assert_eq!(
            evaluate_bwe_tier_step(
                HwVideoTier::Full,
                false,
                false,
                "none",
                2500,
                6000,
                2000,
                2000,
                Duration::from_secs(30),
                12,
                &mut low_streak,
                &mut high_streak,
            ),
            BweTierAction::Keep
        );
        assert_eq!(low_streak, 1);

        // 2nd consecutive low-BWE or bandwidth-limited tick demotes only this viewer to Light.
        assert_eq!(
            evaluate_bwe_tier_step(
                HwVideoTier::Full,
                false,
                false,
                "bandwidth",
                2500,
                6000,
                2000,
                2000,
                Duration::from_secs(30),
                12,
                &mut low_streak,
                &mut high_streak,
            ),
            BweTierAction::DemoteToLight
        );
        assert_eq!(low_streak, 0);

        // Viewport-routed Light viewer (!bwe_demoted) never auto-promotes via BWE.
        assert_eq!(
            evaluate_bwe_tier_step(
                HwVideoTier::Light,
                false,
                true,
                "none",
                5000,
                6000,
                2000,
                2000,
                Duration::from_secs(60),
                12,
                &mut low_streak,
                &mut high_streak,
            ),
            BweTierAction::Keep
        );

        // BWE-demoted viewer during cooldown stays on Light even with high BWE.
        assert_eq!(
            evaluate_bwe_tier_step(
                HwVideoTier::Light,
                true,
                false,
                "none",
                3000,
                6000,
                2000,
                2000,
                Duration::from_secs(5),
                12,
                &mut low_streak,
                &mut high_streak,
            ),
            BweTierAction::Keep
        );

        // After cooldown elapses, mid-bandwidth (2500-3200 kbps < 70% of 6000) must stay on Light
        // so viewers never oscillate between Light and Full.
        assert_eq!(
            evaluate_bwe_tier_step(
                HwVideoTier::Light,
                true,
                false,
                "none",
                3200,
                6000,
                2000,
                2000,
                Duration::from_secs(15),
                12,
                &mut low_streak,
                &mut high_streak,
            ),
            BweTierAction::Keep
        );
        assert_eq!(high_streak, 0);

        // Above 70% of Full bitrate (4200 kbps), requires 3 consecutive healthy ticks to promote.
        for expected_streak in 1..=2 {
            assert_eq!(
                evaluate_bwe_tier_step(
                    HwVideoTier::Light,
                    true,
                    false,
                    "none",
                    4200,
                    6000,
                    2000,
                    2000,
                    Duration::from_secs(15),
                    12,
                    &mut low_streak,
                    &mut high_streak,
                ),
                BweTierAction::Keep
            );
            assert_eq!(high_streak, expected_streak);
        }
        assert_eq!(
            evaluate_bwe_tier_step(
                HwVideoTier::Light,
                true,
                false,
                "none",
                4200,
                6000,
                2000,
                2000,
                Duration::from_secs(15),
                12,
                &mut low_streak,
                &mut high_streak,
            ),
            BweTierAction::PromoteToFull
        );
        assert_eq!(high_streak, 0);
    }
}

use std::time::Instant;

use libwebrtc::peer_connection::{PeerConnection, PeerConnectionState};
use libwebrtc::stats::{IceCandidatePairState, QualityLimitationReason, RtcStats};

pub(crate) struct StatsHeader {
    pub(crate) session_id: u64,
    pub(crate) source_title: String,
    pub(crate) capture_width: u32,
    pub(crate) capture_height: u32,
    pub(crate) capture_fps: f64,
    pub(crate) readback_ms: f64,
    pub(crate) yuv_ms: f64,
    pub(crate) gpu_encode_ms: f64,
}

pub(crate) struct RawViewerStats {
    pub(crate) viewer_id: String,
    pub(crate) state: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: f64,
    pub(crate) bytes_sent: Option<u64>,
    pub(crate) sampled_at: Instant,
    pub(crate) target_bitrate_kbps: u32,
    pub(crate) encoder_implementation: String,
    pub(crate) is_hardware_encoder: bool,
    pub(crate) rtt_ms: Option<u32>,
    pub(crate) quality_limitation: String,
}

pub(crate) fn format_pc_state(state: PeerConnectionState) -> &'static str {
    match state {
        PeerConnectionState::New => "new",
        PeerConnectionState::Connecting => "connecting",
        PeerConnectionState::Connected => "connected",
        PeerConnectionState::Disconnected => "disconnected",
        PeerConnectionState::Failed => "failed",
        PeerConnectionState::Closed => "closed",
    }
}

pub(crate) fn format_quality_limitation(reason: QualityLimitationReason) -> &'static str {
    match reason {
        QualityLimitationReason::None => "none",
        QualityLimitationReason::Cpu => "cpu",
        QualityLimitationReason::Bandwidth => "bandwidth",
        QualityLimitationReason::Other => "other",
    }
}

async fn sample_single_viewer_stats(viewer_id: String, pc: PeerConnection) -> RawViewerStats {
    let mut width = 0u32;
    let mut height = 0u32;
    let mut fps = 0.0f64;
    let mut bytes_sent: Option<u64> = None;
    let mut target_bitrate_kbps = 0u32;
    let mut encoder_impl = String::new();
    let mut is_hw = false;
    let mut rtt_ms: Option<u32> = None;
    let mut quality_lim = "none".to_string();
    let mut sampled_at = Instant::now();

    if let Ok(stats) = pc.get_stats().await {
        sampled_at = Instant::now();
        for st in stats {
            match st {
                RtcStats::OutboundRtp(o) if o.stream.kind == "video" => {
                    bytes_sent = Some(o.sent.bytes_sent);
                    width = o.outbound.frame_width;
                    height = o.outbound.frame_height;
                    fps = o.outbound.frames_per_second;
                    target_bitrate_kbps = (o.outbound.target_bitrate / 1000.0).round() as u32;
                    encoder_impl = o.outbound.encoder_implementation;
                    is_hw = o.outbound.power_efficient_encoder;
                    quality_lim =
                        format_quality_limitation(o.outbound.quality_limitation_reason).to_string();
                }
                RtcStats::CandidatePair(cp)
                    if cp.candidate_pair.state == Some(IceCandidatePairState::Succeeded)
                        && cp.candidate_pair.current_round_trip_time > 0.0 =>
                {
                    rtt_ms = Some(
                        (cp.candidate_pair.current_round_trip_time * 1000.0).round() as u32,
                    );
                }
                _ => {}
            }
        }
    }

    RawViewerStats {
        viewer_id,
        state: format_pc_state(pc.connection_state()).to_string(),
        width,
        height,
        fps,
        bytes_sent,
        sampled_at,
        target_bitrate_kbps,
        encoder_implementation: encoder_impl,
        is_hardware_encoder: is_hw,
        rtt_ms,
        quality_limitation: quality_lim,
    }
}

pub(crate) fn compute_viewer_bitrate_delta(
    bytes_sent: u64,
    sampled_at: Instant,
    last_bytes_sent: &mut u64,
    last_stats_at: &mut Instant,
) -> u32 {
    let Some(elapsed) = sampled_at.checked_duration_since(*last_stats_at) else {
        // Ignore out-of-order stats sample so byte/time baselines never roll backward.
        return 0;
    };
    let dt = elapsed.as_secs_f64().max(0.001);
    let db = bytes_sent.saturating_sub(*last_bytes_sent);
    if bytes_sent >= *last_bytes_sent {
        *last_bytes_sent = bytes_sent;
    }
    *last_stats_at = sampled_at;
    ((db as f64 * 8.0) / dt / 1000.0).round() as u32
}

/// Queries `pc.get_stats()` concurrently across all viewers without holding the broadcaster lock.
pub(crate) async fn collect_viewer_stats_parallel(
    targets: Vec<(String, PeerConnection)>,
) -> Vec<RawViewerStats> {
    if targets.is_empty() {
        return Vec::new();
    }
    if targets.len() == 1 {
        let (viewer_id, pc) = targets.into_iter().next().unwrap();
        return vec![sample_single_viewer_stats(viewer_id, pc).await];
    }

    let mut join_set = tokio::task::JoinSet::new();
    for (viewer_id, pc) in targets {
        join_set.spawn(sample_single_viewer_stats(viewer_id, pc));
    }

    let mut results = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        if let Ok(item) = joined {
            results.push(item);
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn viewer_bitrate_delta_ignores_out_of_order_samples() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        let t2 = t0 + Duration::from_secs(4);
        let mut last_bytes = 0u64;
        let mut last_at = t0;

        // 500_000 bytes in 4s = 1_000 kbps
        assert_eq!(
            compute_viewer_bitrate_delta(500_000, t2, &mut last_bytes, &mut last_at),
            1000
        );
        assert_eq!(last_bytes, 500_000);
        assert_eq!(last_at, t2);

        // Older sample arriving out of order must NOT roll baselines backward.
        assert_eq!(
            compute_viewer_bitrate_delta(200_000, t1, &mut last_bytes, &mut last_at),
            0
        );
        assert_eq!(last_bytes, 500_000);
        assert_eq!(last_at, t2);
    }
}

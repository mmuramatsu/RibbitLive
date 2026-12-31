use serde::{Deserialize, Serialize};

pub const NATIVE_SIGNAL_EVENT: &str = "native://signal";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureSourceKind {
    Monitor,
    Window,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSource {
    pub id: String,
    pub kind: CaptureSourceKind,
    pub title: String,
    pub app_name: String,
    pub pid: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub thumbnail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeIceServer {
    pub urls: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NativeAudioChoice {
    Auto,
    All,
    Off,
    App {
        pid: u32,
        #[serde(default)]
        label: Option<String>,
    },
}

impl Default for NativeAudioChoice {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeStartOptions {
    pub source_id: String,
    /// Maximum capture width in pixels (0 = native / no downscale).
    #[serde(default = "default_max_width")]
    pub max_width: u32,
    /// Maximum capture height in pixels (0 = native / no downscale).
    #[serde(default = "default_max_height")]
    pub max_height: u32,
    /// Target maximum frame rate (e.g. 30 or 60).
    #[serde(default = "default_max_fps")]
    pub max_fps: u32,
    /// "detail" (maintain resolution) or "motion" (balanced/framerate).
    #[serde(default = "default_content_hint")]
    pub content_hint: String,
    /// Target maximum video bitrate in kbps (e.g. 6000).
    #[serde(default = "default_bitrate_kbps")]
    pub bitrate_kbps: u32,
    /// Optional preferred codec: "auto", "vp8", "vp9", or "h264".
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub audio_choice: NativeAudioChoice,
    #[serde(default)]
    pub ice_servers: Vec<NativeIceServer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeChangeSourceOptions {
    pub source_id: String,
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
    #[serde(default)]
    pub max_fps: Option<u32>,
    #[serde(default)]
    pub content_hint: Option<String>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub audio_choice: Option<NativeAudioChoice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeQualityOptions {
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
    #[serde(default)]
    pub max_fps: Option<u32>,
    #[serde(default)]
    pub content_hint: Option<String>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeStartResult {
    pub source_id: String,
    pub source_kind: CaptureSourceKind,
    pub source_title: String,
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
    pub audio_label: Option<String>,
    pub audio_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeAudioStatus {
    pub has_audio: bool,
    pub audio_label: Option<String>,
    pub audio_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeIceCandidateDto {
    pub candidate: String,
    #[serde(default)]
    pub sdp_mid: Option<String>,
    #[serde(default, rename = "sdpMLineIndex", alias = "sdpMlineIndex")]
    pub sdp_mline_index: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeViewerStats {
    pub viewer_id: String,
    pub state: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub bitrate_kbps: u32,
    pub target_bitrate_kbps: u32,
    pub encoder_implementation: String,
    pub is_hardware_encoder: bool,
    pub rtt_ms: Option<u32>,
    pub quality_limitation: String,
    pub tier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeBroadcastStats {
    pub is_active: bool,
    pub source_title: String,
    pub capture_width: u32,
    pub capture_height: u32,
    pub capture_fps: f64,
    pub readback_ms: f64,
    pub yuv_ms: f64,
    pub gpu_encode_ms: f64,
    pub viewer_count: usize,
    pub active_video_viewers: usize,
    pub encoder_implementation: String,
    pub is_hardware_encoder: bool,
    pub hw_single_encode: bool,
    pub active_hw_tiers: u8,
    pub total_bitrate_kbps: u32,
    pub viewers: Vec<NativeViewerStats>,
}

impl NativeBroadcastStats {
    pub fn inactive() -> Self {
        Self {
            is_active: false,
            source_title: String::new(),
            capture_width: 0,
            capture_height: 0,
            capture_fps: 0.0,
            readback_ms: 0.0,
            yuv_ms: 0.0,
            gpu_encode_ms: 0.0,
            viewer_count: 0,
            active_video_viewers: 0,
            encoder_implementation: String::new(),
            is_hardware_encoder: false,
            hw_single_encode: false,
            active_hw_tiers: 0,
            total_bitrate_kbps: 0,
            viewers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NativeSignalEvent {
    #[serde(rename_all = "camelCase")]
    Offer { viewer_id: String, sdp: String },
    #[serde(rename_all = "camelCase")]
    IceCandidate {
        viewer_id: String,
        candidate: NativeIceCandidateDto,
    },
    #[serde(rename_all = "camelCase")]
    ViewerState {
        viewer_id: String,
        state: String,
        viewer_count: usize,
    },
    #[serde(rename_all = "camelCase")]
    CaptureEnded { reason: String },
    #[serde(rename_all = "camelCase")]
    AudioChanged {
        has_audio: bool,
        audio_label: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Error { message: String },
}

fn default_max_width() -> u32 {
    1920
}

fn default_max_height() -> u32 {
    1080
}

fn default_max_fps() -> u32 {
    30
}

fn default_content_hint() -> String {
    "detail".to_string()
}

fn default_bitrate_kbps() -> u32 {
    6000
}

/// Augments the Opus `a=fmtp` line in SDP so WebRTC negotiates stereo 128 kbps
/// music/system audio instead of mono voice defaults.
pub(crate) fn enhance_opus_sdp(sdp: &str) -> String {
    let mut opus_pt: Option<String> = None;
    for line in sdp.lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix("a=rtpmap:") {
            let mut parts = rest.split_whitespace();
            if let (Some(pt), Some(codec)) = (parts.next(), parts.next()) {
                if codec.to_ascii_lowercase().starts_with("opus/48000") {
                    opus_pt = Some(pt.to_string());
                    break;
                }
            }
        }
    }

    let Some(pt) = opus_pt else {
        return sdp.to_string();
    };

    let fmtp_prefix = format!("a=fmtp:{pt} ");
    let line_ending = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut changed = false;

    let mut out_lines: Vec<String> = Vec::new();
    for raw_line in sdp.split('\n') {
        let has_cr = raw_line.ends_with('\r');
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(params) = line.strip_prefix(&fmtp_prefix) {
            let mut additions = Vec::new();
            if !params.contains("stereo=") {
                additions.push("stereo=1");
            }
            if !params.contains("sprop-stereo=") {
                additions.push("sprop-stereo=1");
            }
            if !params.contains("maxaveragebitrate=") {
                additions.push("maxaveragebitrate=128000");
            }
            if !additions.is_empty() {
                changed = true;
                let updated = format!("{fmtp_prefix}{params};{}", additions.join(";"));
                if has_cr {
                    out_lines.push(format!("{updated}\r"));
                } else {
                    out_lines.push(updated);
                }
                continue;
            }
        }
        out_lines.push(raw_line.to_string());
    }

    if changed {
        out_lines.join("\n")
    } else if !sdp.contains(&fmtp_prefix) {
        // Insert a=fmtp right after a=rtpmap:<pt> ... if missing
        let rtpmap_prefix = format!("a=rtpmap:{pt} ");
        let mut rebuilt = Vec::new();
        for raw_line in sdp.split('\n') {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            rebuilt.push(raw_line.to_string());
            if line.starts_with(&rtpmap_prefix) {
                let inserted = format!(
                    "a=fmtp:{pt} minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1;maxaveragebitrate=128000"
                );
                if line_ending == "\r\n" {
                    rebuilt.push(format!("{inserted}\r"));
                } else {
                    rebuilt.push(inserted);
                }
            }
        }
        rebuilt.join("\n")
    } else {
        sdp.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signaling_event_round_trips_json() {
        let ev = NativeSignalEvent::IceCandidate {
            viewer_id: "viewer-1".to_string(),
            candidate: NativeIceCandidateDto {
                candidate: "candidate:1 1 UDP 2122252543 127.0.0.1 54321 typ host".to_string(),
                sdp_mid: Some("1".to_string()),
                sdp_mline_index: Some(1),
            },
        };
        let json = serde_json::to_string(&ev).expect("serialize");
        assert!(json.contains("\"kind\":\"iceCandidate\""));
        assert!(json.contains("\"viewerId\":\"viewer-1\""));
        assert!(json.contains("\"sdpMLineIndex\":1"));
        let decoded: NativeSignalEvent = serde_json::from_str(&json).expect("deserialize");
        match decoded {
            NativeSignalEvent::IceCandidate {
                viewer_id,
                candidate,
            } => {
                assert_eq!(viewer_id, "viewer-1");
                assert_eq!(candidate.sdp_mid.as_deref(), Some("1"));
                assert_eq!(candidate.sdp_mline_index, Some(1));
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn audio_choice_deserializes_all_variants() {
        let auto: NativeAudioChoice = serde_json::from_str(r#"{"kind":"auto"}"#).unwrap();
        assert_eq!(auto, NativeAudioChoice::Auto);

        let all: NativeAudioChoice = serde_json::from_str(r#"{"kind":"all"}"#).unwrap();
        assert_eq!(all, NativeAudioChoice::All);

        let off: NativeAudioChoice = serde_json::from_str(r#"{"kind":"off"}"#).unwrap();
        assert_eq!(off, NativeAudioChoice::Off);

        let app: NativeAudioChoice =
            serde_json::from_str(r#"{"kind":"app","pid":1234,"label":"vlc"}"#).unwrap();
        assert_eq!(
            app,
            NativeAudioChoice::App {
                pid: 1234,
                label: Some("vlc".to_string())
            }
        );
    }

    #[test]
    fn enhance_opus_sdp_adds_stereo_and_bitrate() {
        let sample = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;useinbandfec=1\r\n";
        let enhanced = enhance_opus_sdp(sample);
        assert!(enhanced.contains(
            "a=fmtp:111 minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1;maxaveragebitrate=128000\r\n"
        ));
    }

    #[test]
    fn enhance_opus_sdp_preserves_existing_stereo_flags() {
        let sample = "v=0\r\na=rtpmap:111 opus/48000/2\r\na=fmtp:111 minptime=10;stereo=1;sprop-stereo=1;maxaveragebitrate=128000\r\n";
        assert_eq!(enhance_opus_sdp(sample), sample);
    }
}

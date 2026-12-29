use std::sync::Mutex;

use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};

#[cfg(windows)]
pub(crate) mod windows;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
/// 20 ms at 48 kHz = 960 stereo frames = 7,680 bytes (f32 interleaved).
/// Matches Opus native 20 ms frames and exceeds Tauri's 1024-byte raw binary IPC threshold.
pub const FRAMES_PER_CHUNK: usize = 960;
pub const BYTES_PER_FRAME: usize = (CHANNELS as usize) * std::mem::size_of::<f32>();
pub const CHUNK_BYTES: usize = FRAMES_PER_CHUNK * BYTES_PER_FRAME;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub mode: &'static str,
    pub target_pid: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioAppInfo {
    pub pid: u32,
    pub name: String,
    pub title: String,
    pub is_playing: bool,
    pub has_audio_session: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackTarget {
    /// Capture all system audio EXCEPT Ribbit Live (`own_pid`) and its child process tree.
    AllExceptSelf(u32),
    /// Capture ONLY the target app (`target_pid`) and its child process tree (excludes Discord/other apps).
    IncludeProcessTree(u32),
}

/// Parses a Win32 HWND from a Chromium/WebView2 `getDisplayMedia()` video track label,
/// such as `"window:197842:0"`.
pub(crate) fn parse_window_hwnd_from_label(label: &str) -> Option<isize> {
    let rest = label.trim().strip_prefix("window:")?;
    let raw = rest.split(':').next()?;
    let hwnd = raw.parse::<isize>().ok()?;
    if hwnd > 0 {
        Some(hwnd)
    } else {
        None
    }
}

/// Accumulates arbitrarily sized WASAPI capture packets into fixed-size 20 ms PCM chunks.
pub(crate) struct PcmChunker {
    buf: Vec<u8>,
    chunk_bytes: usize,
}

impl PcmChunker {
    pub fn new(chunk_bytes: usize) -> Self {
        Self {
            buf: Vec::with_capacity(chunk_bytes * 2),
            chunk_bytes,
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn push_bytes<F>(&mut self, data: &[u8], emit: &mut F) -> bool
    where
        F: FnMut(&[u8]) -> bool,
    {
        self.buf.extend_from_slice(data);
        self.drain_chunks(emit)
    }

    pub fn push_silence<F>(&mut self, byte_len: usize, emit: &mut F) -> bool
    where
        F: FnMut(&[u8]) -> bool,
    {
        self.buf.resize(self.buf.len() + byte_len, 0);
        self.drain_chunks(emit)
    }

    fn drain_chunks<F>(&mut self, emit: &mut F) -> bool
    where
        F: FnMut(&[u8]) -> bool,
    {
        let mut consumed = 0usize;
        let mut keep_going = true;
        while self.buf.len() - consumed >= self.chunk_bytes {
            let end = consumed + self.chunk_bytes;
            let ok = emit(&self.buf[consumed..end]);
            consumed = end;
            if !ok {
                keep_going = false;
                break;
            }
        }
        if consumed > 0 {
            let remaining = self.buf.len() - consumed;
            if remaining > 0 {
                self.buf.copy_within(consumed.., 0);
            }
            self.buf.truncate(remaining);
        }
        keep_going
    }
}

#[cfg(windows)]
pub(crate) use windows::{start_capture, CaptureHandle};
#[cfg(windows)]
use windows::{list_audio_apps_impl, resolve_capture_target_impl};

/// Converts interleaved little-endian 32-bit float PCM (`-1.0..=1.0`) into
/// clamped 16-bit signed PCM inside a caller-owned scratch buffer (zero per-call allocation).
pub(crate) fn f32_bytes_to_i16_into(bytes: &[u8], out: &mut Vec<i16>) {
    out.clear();
    let sample_count = bytes.len() / 4;
    if out.capacity() < sample_count {
        out.reserve(sample_count);
    }
    for chunk in bytes.chunks_exact(4) {
        let sample = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let clamped = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        out.push((clamped * 32767.0).round() as i16);
    }
}

/// Converts interleaved little-endian 32-bit float PCM (`-1.0..=1.0`) into
/// clamped 16-bit signed PCM suitable for `libwebrtc::audio_frame::AudioFrame`.
#[cfg(test)]
pub(crate) fn f32_bytes_to_i16(bytes: &[u8]) -> Vec<i16> {
    let mut samples = Vec::with_capacity(bytes.len() / 4);
    f32_bytes_to_i16_into(bytes, &mut samples);
    samples
}

#[cfg(not(windows))]
pub(crate) struct CaptureHandle;

#[cfg(not(windows))]
impl CaptureHandle {
    pub(crate) fn stop(self) {}
}

#[cfg(not(windows))]
pub(crate) fn start_capture<F>(
    _target: LoopbackTarget,
    _on_chunk: F,
) -> Result<(CaptureHandle, AudioFormat), String>
where
    F: FnMut(&[u8]) -> bool + Send + 'static,
{
    Err("Native system audio capture is currently implemented for Windows only.".to_string())
}

#[cfg(not(windows))]
fn list_audio_apps_impl(_own_pid: u32) -> Result<Vec<AudioAppInfo>, String> {
    Ok(Vec::new())
}

#[cfg(not(windows))]
fn resolve_capture_target_impl(_own_pid: u32, _track_label: &str) -> Option<AudioAppInfo> {
    None
}

#[derive(Default)]
pub struct AudioState(Mutex<Option<CaptureHandle>>);

impl AudioState {
    pub fn stop_active(&self) {
        if let Ok(mut slot) = self.0.lock() {
            if let Some(handle) = slot.take() {
                handle.stop();
            }
        }
    }
}

impl Drop for AudioState {
    fn drop(&mut self) {
        self.stop_active();
    }
}

#[tauri::command]
pub fn start_system_audio(
    on_chunk: Channel<InvokeResponseBody>,
    target_pid: Option<u32>,
    state: tauri::State<'_, AudioState>,
) -> Result<AudioFormat, String> {
    let mut slot = state
        .0
        .lock()
        .map_err(|_| "Audio state lock poisoned".to_string())?;

    if let Some(previous) = slot.take() {
        previous.stop();
    }

    let own_pid = std::process::id();
    let target = match target_pid {
        Some(pid) if pid != 0 => LoopbackTarget::IncludeProcessTree(pid),
        _ => LoopbackTarget::AllExceptSelf(own_pid),
    };

    let (handle, format) = start_capture(target, move |chunk| {
        on_chunk.send(InvokeResponseBody::Raw(chunk.to_vec())).is_ok()
    })?;

    *slot = Some(handle);
    Ok(format)
}

#[tauri::command]
pub fn stop_system_audio(state: tauri::State<'_, AudioState>) {
    state.stop_active();
}

#[tauri::command]
pub fn list_audio_apps() -> Result<Vec<AudioAppInfo>, String> {
    list_audio_apps_impl(std::process::id())
}

#[tauri::command]
pub fn resolve_capture_target(track_label: String) -> Option<AudioAppInfo> {
    resolve_capture_target_impl(std::process::id(), &track_label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chromium_window_track_labels() {
        assert_eq!(parse_window_hwnd_from_label("window:197842:0"), Some(197842));
        assert_eq!(parse_window_hwnd_from_label("window:42"), Some(42));
        assert_eq!(parse_window_hwnd_from_label("screen:0:0"), None);
        assert_eq!(parse_window_hwnd_from_label("window:0:0"), None);
        assert_eq!(parse_window_hwnd_from_label("VLC media player"), None);
    }

    #[test]
    fn chunker_splits_arbitrary_packets_into_exact_chunks() {
        let mut chunker = PcmChunker::new(16);
        let mut emitted = Vec::new();

        assert!(chunker.push_bytes(&[1u8; 10], &mut |c| {
            emitted.push(c.to_vec());
            true
        }));
        assert_eq!(emitted.len(), 0);

        assert!(chunker.push_bytes(&[2u8; 22], &mut |c| {
            emitted.push(c.to_vec());
            true
        }));
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0], [vec![1u8; 10], vec![2u8; 6]].concat());
        assert_eq!(emitted[1], vec![2u8; 16]);

        assert!(chunker.push_silence(16, &mut |c| {
            emitted.push(c.to_vec());
            true
        }));
        assert_eq!(emitted.len(), 3);
        assert_eq!(emitted[2], vec![0u8; 16]);
    }

    #[test]
    fn chunker_stops_when_consumer_returns_false() {
        let mut chunker = PcmChunker::new(8);
        let mut count = 0usize;
        let ok = chunker.push_bytes(&[7u8; 32], &mut |_| {
            count += 1;
            count < 2
        });
        assert!(!ok);
        assert_eq!(count, 2);
    }

    #[test]
    fn converts_f32_pcm_bytes_to_clamped_i16() {
        let input_floats: [f32; 6] = [0.0, 1.0, -1.0, 1.75, -2.5, f32::NAN];
        let mut bytes = Vec::new();
        for f in input_floats {
            bytes.extend_from_slice(&f.to_le_bytes());
        }
        let converted = f32_bytes_to_i16(&bytes);
        assert_eq!(converted, vec![0, 32767, -32767, 32767, -32767, 0]);

        // Verify reusable buffer clears previous contents without reallocating.
        let mut scratch = Vec::with_capacity(16);
        f32_bytes_to_i16_into(&bytes, &mut scratch);
        assert_eq!(scratch, vec![0, 32767, -32767, 32767, -32767, 0]);
        let cap_before = scratch.capacity();
        f32_bytes_to_i16_into(&bytes[..8], &mut scratch);
        assert_eq!(scratch, vec![0, 32767]);
        assert_eq!(scratch.capacity(), cap_before);
    }
}

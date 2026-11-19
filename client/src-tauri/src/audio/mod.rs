use std::sync::Mutex;

use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};

#[cfg(windows)]
mod windows;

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
        F: FnMut(Vec<u8>) -> bool,
    {
        self.buf.extend_from_slice(data);
        self.drain_chunks(emit)
    }

    pub fn push_silence<F>(&mut self, byte_len: usize, emit: &mut F) -> bool
    where
        F: FnMut(Vec<u8>) -> bool,
    {
        self.buf.resize(self.buf.len() + byte_len, 0);
        self.drain_chunks(emit)
    }

    fn drain_chunks<F>(&mut self, emit: &mut F) -> bool
    where
        F: FnMut(Vec<u8>) -> bool,
    {
        while self.buf.len() >= self.chunk_bytes {
            let chunk: Vec<u8> = self.buf.drain(..self.chunk_bytes).collect();
            if !emit(chunk) {
                return false;
            }
        }
        true
    }
}

#[cfg(windows)]
use windows::{start_capture, CaptureHandle};

#[cfg(not(windows))]
struct CaptureHandle;

#[cfg(not(windows))]
impl CaptureHandle {
    fn stop(self) {}
}

#[cfg(not(windows))]
fn start_capture<F>(_exclude_pid: u32, _on_chunk: F) -> Result<(CaptureHandle, AudioFormat), String>
where
    F: FnMut(Vec<u8>) -> bool + Send + 'static,
{
    Err("Native system audio capture is currently implemented for Windows only.".to_string())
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
    let (handle, format) = start_capture(own_pid, move |chunk| {
        on_chunk.send(InvokeResponseBody::Raw(chunk)).is_ok()
    })?;

    *slot = Some(handle);
    Ok(format)
}

#[tauri::command]
pub fn stop_system_audio(state: tauri::State<'_, AudioState>) {
    state.stop_active();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunker_splits_arbitrary_packets_into_exact_chunks() {
        let mut chunker = PcmChunker::new(16);
        let mut emitted = Vec::new();

        assert!(chunker.push_bytes(&[1u8; 10], &mut |c| {
            emitted.push(c);
            true
        }));
        assert_eq!(emitted.len(), 0);

        assert!(chunker.push_bytes(&[2u8; 22], &mut |c| {
            emitted.push(c);
            true
        }));
        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0], [vec![1u8; 10], vec![2u8; 6]].concat());
        assert_eq!(emitted[1], vec![2u8; 16]);

        assert!(chunker.push_silence(16, &mut |c| {
            emitted.push(c);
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
}

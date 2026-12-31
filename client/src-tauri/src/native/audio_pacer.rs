use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::thread::{self, JoinHandle as StdJoinHandle};
use std::time::{Duration, Instant};

use libwebrtc::audio_frame::AudioFrame;
use libwebrtc::audio_source::native::NativeAudioSource;

use crate::audio;

/// 10 ms at 48 kHz stereo = 480 frames * 2 channels = 960 i16 samples.
pub(crate) const AUDIO_10MS_SAMPLES: usize =
    (audio::SAMPLE_RATE as usize / 100) * (audio::CHANNELS as usize);
/// Cap queued audio at 80 ms (8 * 10 ms) to keep A/V latency tight without clock drift.
pub(crate) const AUDIO_MAX_QUEUED_SAMPLES: usize = AUDIO_10MS_SAMPLES * 8;

/// Idle-aware control signal for the 10 ms audio pacer thread.
/// Sleeps on a `Condvar` (0 Hz) whenever there are 0 viewers or audio is disabled,
/// emitting a brief 20 ms silence flush when audio turns off mid-stream so Opus DTX settles cleanly.
struct AudioPacerState {
    stopped: bool,
    active: bool,
    flush_silence_frames: u8,
}

pub(crate) struct AudioPacerControl {
    state: StdMutex<AudioPacerState>,
    cv: Condvar,
}

impl AudioPacerControl {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: StdMutex::new(AudioPacerState {
                stopped: false,
                active: false,
                flush_silence_frames: 0,
            }),
            cv: Condvar::new(),
        })
    }

    pub(crate) fn set_active(&self, active: bool, flush_on_deactivate: bool) {
        if let Ok(mut guard) = self.state.lock() {
            let next_flush = if guard.active && !active && flush_on_deactivate {
                2
            } else if active {
                0
            } else {
                guard.flush_silence_frames
            };
            if guard.active == active && guard.flush_silence_frames == next_flush {
                return;
            }
            guard.active = active;
            guard.flush_silence_frames = next_flush;
            self.cv.notify_all();
        }
    }

    pub(crate) fn stop(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.stopped = true;
            guard.active = false;
            guard.flush_silence_frames = 0;
            self.cv.notify_all();
        }
    }

    /// Blocks with zero wakeups while idle. Returns `None` on stop, or `Some((is_active, did_sleep))`
    /// where `is_active` is `true` while live audio is enabled (`false` for trailing silence flush
    /// frames) and `did_sleep` is `true` whenever the thread actually parked on the idle `Condvar`.
    pub(crate) fn wait_until_runnable(&self) -> Option<(bool, bool)> {
        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        let mut did_sleep = false;
        loop {
            if guard.stopped {
                return None;
            }
            if guard.active {
                return Some((true, did_sleep));
            }
            if guard.flush_silence_frames > 0 {
                guard.flush_silence_frames -= 1;
                return Some((false, did_sleep));
            }
            did_sleep = true;
            let Ok(next) = self.cv.wait(guard) else {
                return None;
            };
            guard = next;
        }
    }

    /// Waits until `target_at`, returning `true` immediately if stopped.
    /// Loops across spurious wakeups and unrelated state notifications so 10 ms pacing stays steady.
    pub(crate) fn wait_until(&self, target_at: Instant) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return true;
        };
        loop {
            if guard.stopped {
                return true;
            }
            let remaining = target_at.saturating_duration_since(Instant::now());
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

pub(crate) fn spawn_audio_pacer_thread(
    audio_source: NativeAudioSource,
    audio_pcm_queue: Arc<StdMutex<VecDeque<i16>>>,
    audio_pacer_ctrl: Arc<AudioPacerControl>,
    rt_handle: tokio::runtime::Handle,
) -> Result<StdJoinHandle<()>, String> {
    thread::Builder::new()
        .name("ribbit-live-audio-pacer".to_string())
        .spawn(move || {
            let mut frame_samples = vec![0i16; AUDIO_10MS_SAMPLES];
            let silence = vec![0i16; AUDIO_10MS_SAMPLES];
            let mut initialized = false;
            let mut start = Instant::now();
            let mut tick: u64 = 0;

            while let Some((is_active, did_sleep)) = audio_pacer_ctrl.wait_until_runnable() {
                if !initialized || did_sleep {
                    initialized = true;
                    start = Instant::now();
                    tick = 0;
                }

                tick += 1;
                let mut target_at = start + Duration::from_millis(tick * 10);
                let now = Instant::now();
                if now.saturating_duration_since(target_at) > Duration::from_millis(50) {
                    // Guard against OS sleep/resume or long scheduler stalls triggering a
                    // tight catch-up burst of stale audio frames.
                    start = now;
                    tick = 1;
                    target_at = start + Duration::from_millis(10);
                }
                if audio_pacer_ctrl.wait_until(target_at) {
                    break;
                }

                let slice = if is_active {
                    let has_samples = if let Ok(mut q) = audio_pcm_queue.lock() {
                        if q.len() >= AUDIO_10MS_SAMPLES {
                            let (s1, s2) = q.as_slices();
                            let first = s1.len().min(AUDIO_10MS_SAMPLES);
                            frame_samples[..first].copy_from_slice(&s1[..first]);
                            if first < AUDIO_10MS_SAMPLES {
                                let rem = AUDIO_10MS_SAMPLES - first;
                                frame_samples[first..].copy_from_slice(&s2[..rem]);
                            }
                            q.drain(..AUDIO_10MS_SAMPLES);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if has_samples {
                        &frame_samples[..]
                    } else {
                        &silence[..]
                    }
                } else {
                    &silence[..]
                };

                let frame = AudioFrame {
                    data: Cow::Borrowed(slice),
                    sample_rate: audio::SAMPLE_RATE,
                    num_channels: u32::from(audio::CHANNELS),
                    samples_per_channel: (AUDIO_10MS_SAMPLES / (audio::CHANNELS as usize)) as u32,
                };
                // Fast path (queue_size_ms = 0) completes synchronously without blocking.
                let _ = rt_handle.block_on(audio_source.capture_frame(&frame));
            }
        })
        .map_err(|e| format!("Failed to spawn audio pacer thread: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_pacer_control_tracks_sleep_and_ignores_redundant_notifications() {
        let ctrl = AudioPacerControl::new();

        // While already active, wait_until_runnable reports did_sleep = false.
        ctrl.set_active(true, false);
        assert_eq!(ctrl.wait_until_runnable(), Some((true, false)));

        // Deactivating with flush emits two trailing silence frames, then parks.
        ctrl.set_active(false, true);
        assert_eq!(ctrl.wait_until_runnable(), Some((false, false)));
        assert_eq!(ctrl.wait_until_runnable(), Some((false, false)));

        // Blocking on idle and waking reports did_sleep = true.
        let ctrl_wake = Arc::clone(&ctrl);
        let wake_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            ctrl_wake.set_active(true, false);
        });
        assert_eq!(ctrl.wait_until_runnable(), Some((true, true)));
        wake_thread.join().unwrap();

        // Redundant set_active(true) notifications must NOT wake wait_until early.
        let ctrl_notify = Arc::clone(&ctrl);
        let notify_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            ctrl_notify.set_active(true, true);
            ctrl_notify.set_active(true, false);
        });
        let t0 = Instant::now();
        let stopped = ctrl.wait_until(t0 + Duration::from_millis(45));
        assert!(!stopped);
        assert!(t0.elapsed() >= Duration::from_millis(35));
        notify_thread.join().unwrap();

        // stop() wakes wait_until immediately.
        let ctrl_stop = Arc::clone(&ctrl);
        let stop_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(10));
            ctrl_stop.stop();
        });
        let t1 = Instant::now();
        assert!(ctrl.wait_until(t1 + Duration::from_secs(5)));
        assert!(t1.elapsed() < Duration::from_secs(1));
        stop_thread.join().unwrap();
    }
}

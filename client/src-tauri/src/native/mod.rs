pub mod signaling;

#[cfg(windows)]
mod audio_pacer;
#[cfg(windows)]
mod broadcaster;
#[cfg(windows)]
mod bwe_router;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod hw_coordinator;
#[cfg(windows)]
mod hw_encoder;
#[cfg(windows)]
mod sources;
#[cfg(windows)]
mod staging_pipeline;
#[cfg(windows)]
mod stats;

#[cfg(windows)]
mod imp {
    use std::sync::Arc;
    use std::time::Duration;
    use tauri::{AppHandle, Emitter};
    use tokio::sync::Mutex;

    use super::broadcaster::{EventSink, NativeBroadcaster};
    use super::bwe_router::should_attempt_hw_single_encode;
    use super::hw_encoder::probe_hw_h264_encoder;
    use super::stats::collect_viewer_stats_parallel;
    use super::signaling::{
        CaptureSource, NativeAudioChoice, NativeAudioStatus, NativeBroadcastStats,
        NativeChangeSourceOptions, NativeIceCandidateDto, NativeQualityOptions, NativeStartOptions,
        NativeStartResult, NATIVE_SIGNAL_EVENT,
    };
    use super::sources::list_capture_sources_impl;

    #[derive(Default)]
    pub struct NativeBroadcastState {
        inner: Arc<Mutex<NativeBroadcaster>>,
        bwe_task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    }

    impl NativeBroadcastState {
        fn stop_bwe_task(&self) {
            if let Ok(mut slot) = self.bwe_task.lock() {
                if let Some(handle) = slot.take() {
                    handle.abort();
                }
            }
        }

        fn start_bwe_task(&self) {
            self.stop_bwe_task();
            let inner = Arc::clone(&self.inner);
            let handle = tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(3));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    let snapshot = {
                        let broadcaster = inner.lock().await;
                        broadcaster.prepare_bwe_targets()
                    };
                    let Some((session_id, targets)) = snapshot else {
                        continue;
                    };
                    if targets.is_empty() {
                        continue;
                    }
                    let raw_viewers = collect_viewer_stats_parallel(targets).await;
                    let mut broadcaster = inner.lock().await;
                    broadcaster.apply_bwe_routing(session_id, &raw_viewers);
                }
            });
            if let Ok(mut slot) = self.bwe_task.lock() {
                *slot = Some(handle);
            }
        }

        pub fn shutdown_sync(&self) {
            self.stop_bwe_task();
            if let Ok(mut guard) = self.inner.try_lock() {
                guard.stop_broadcast();
            }
        }
    }

    impl Drop for NativeBroadcastState {
        fn drop(&mut self) {
            self.shutdown_sync();
        }
    }

    #[tauri::command]
    pub fn native_is_available() -> bool {
        true
    }

    #[tauri::command]
    pub async fn list_capture_sources() -> Result<Vec<CaptureSource>, String> {
        let own_pid = std::process::id();
        tokio::task::spawn_blocking(move || list_capture_sources_impl(own_pid))
            .await
            .map_err(|e| format!("Capture source enumeration task failed: {e}"))?
    }

    #[tauri::command]
    pub async fn native_start_broadcast(
        options: NativeStartOptions,
        app: AppHandle,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeStartResult, String> {
        // Warm the HW H.264 probe off the Tokio worker pool before taking the broadcaster lock.
        if should_attempt_hw_single_encode(options.codec.as_deref()) {
            let _ = tokio::task::spawn_blocking(probe_hw_h264_encoder).await;
        }
        state.stop_bwe_task();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = app.emit(NATIVE_SIGNAL_EVENT, ev);
        });
        let (result, is_hw) = {
            let mut broadcaster = state.inner.lock().await;
            let res = broadcaster.start_broadcast(options, sink)?;
            (res, broadcaster.is_hw_single_encode())
        };
        if is_hw {
            state.start_bwe_task();
        }
        Ok(result)
    }

    #[tauri::command]
    pub async fn native_change_source(
        options: NativeChangeSourceOptions,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeStartResult, String> {
        let mut broadcaster = state.inner.lock().await;
        broadcaster.change_source(options)
    }

    #[tauri::command]
    pub async fn native_update_quality(
        options: NativeQualityOptions,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        let mut broadcaster = state.inner.lock().await;
        broadcaster.update_quality(options)
    }

    #[tauri::command]
    pub async fn native_set_audio_source(
        choice: NativeAudioChoice,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeAudioStatus, String> {
        let mut broadcaster = state.inner.lock().await;
        broadcaster.set_audio_source(choice)
    }

    #[tauri::command]
    pub async fn native_add_viewer(
        viewer_id: String,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<usize, String> {
        let mut broadcaster = state.inner.lock().await;
        broadcaster.add_viewer(viewer_id).await
    }

    #[tauri::command]
    pub async fn native_handle_answer(
        viewer_id: String,
        sdp: String,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        let mut broadcaster = state.inner.lock().await;
        broadcaster.handle_answer(&viewer_id, &sdp).await
    }

    #[tauri::command]
    pub async fn native_handle_ice(
        viewer_id: String,
        candidate: NativeIceCandidateDto,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        let mut broadcaster = state.inner.lock().await;
        broadcaster.handle_ice(&viewer_id, candidate).await
    }

    #[tauri::command]
    pub async fn native_remove_viewer(
        viewer_id: String,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<usize, String> {
        let mut broadcaster = state.inner.lock().await;
        Ok(broadcaster.remove_viewer(&viewer_id))
    }

    #[tauri::command]
    pub async fn native_update_viewer_constraints(
        viewer_id: String,
        visible: bool,
        max_width: Option<u32>,
        max_height: Option<u32>,
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        let mut broadcaster = state.inner.lock().await;
        broadcaster.update_viewer_constraints(&viewer_id, visible, max_width, max_height)
    }

    #[tauri::command]
    pub async fn native_stop_broadcast(
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        state.stop_bwe_task();
        let mut broadcaster = state.inner.lock().await;
        broadcaster.stop_broadcast();
        Ok(())
    }

    #[tauri::command]
    pub async fn native_get_stats(
        state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeBroadcastStats, String> {
        let snapshot = {
            let mut broadcaster = state.inner.lock().await;
            broadcaster.prepare_stats_snapshot()
        };
        let Some((header, targets)) = snapshot else {
            return Ok(NativeBroadcastStats::inactive());
        };
        let raw_viewers = collect_viewer_stats_parallel(targets).await;
        let mut broadcaster = state.inner.lock().await;
        Ok(broadcaster.finalize_stats(header, raw_viewers))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::signaling::{
        CaptureSource, NativeAudioChoice, NativeAudioStatus, NativeBroadcastStats,
        NativeChangeSourceOptions, NativeIceCandidateDto, NativeQualityOptions, NativeStartOptions,
        NativeStartResult,
    };

    const UNSUPPORTED_MSG: &str =
        "Native desktop capture and WebRTC broadcaster is currently implemented for Windows only.";

    #[derive(Default)]
    pub struct NativeBroadcastState;

    impl NativeBroadcastState {
        pub fn shutdown_sync(&self) {}
    }

    #[tauri::command]
    pub fn native_is_available() -> bool {
        false
    }

    #[tauri::command]
    pub async fn list_capture_sources() -> Result<Vec<CaptureSource>, String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_start_broadcast(
        _options: NativeStartOptions,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeStartResult, String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_change_source(
        _options: NativeChangeSourceOptions,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeStartResult, String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_update_quality(
        _options: NativeQualityOptions,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_set_audio_source(
        _choice: NativeAudioChoice,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeAudioStatus, String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_add_viewer(
        _viewer_id: String,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<usize, String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_handle_answer(
        _viewer_id: String,
        _sdp: String,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_handle_ice(
        _viewer_id: String,
        _candidate: NativeIceCandidateDto,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED_MSG.to_string())
    }

    #[tauri::command]
    pub async fn native_remove_viewer(
        _viewer_id: String,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<usize, String> {
        Ok(0)
    }

    #[tauri::command]
    pub async fn native_update_viewer_constraints(
        _viewer_id: String,
        _visible: bool,
        _max_width: Option<u32>,
        _max_height: Option<u32>,
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        Ok(())
    }

    #[tauri::command]
    pub async fn native_stop_broadcast(
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<(), String> {
        Ok(())
    }

    #[tauri::command]
    pub async fn native_get_stats(
        _state: tauri::State<'_, NativeBroadcastState>,
    ) -> Result<NativeBroadcastStats, String> {
        Ok(NativeBroadcastStats::inactive())
    }
}

pub use imp::*;

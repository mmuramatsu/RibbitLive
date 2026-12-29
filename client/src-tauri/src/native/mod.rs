pub mod signaling;

#[cfg(windows)]
mod broadcaster;
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod hw_encoder;
#[cfg(windows)]
mod sources;

#[cfg(windows)]
mod imp {
    use std::sync::Arc;
    use tauri::{AppHandle, Emitter};
    use tokio::sync::Mutex;

    use super::broadcaster::{collect_viewer_stats_parallel, EventSink, NativeBroadcaster};
    use super::signaling::{
        CaptureSource, NativeAudioChoice, NativeAudioStatus, NativeBroadcastStats,
        NativeChangeSourceOptions, NativeIceCandidateDto, NativeQualityOptions, NativeStartOptions,
        NativeStartResult, NATIVE_SIGNAL_EVENT,
    };
    use super::sources::list_capture_sources_impl;

    #[derive(Default)]
    pub struct NativeBroadcastState {
        inner: Mutex<NativeBroadcaster>,
    }

    impl NativeBroadcastState {
        pub fn shutdown_sync(&self) {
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
        let sink: EventSink = Arc::new(move |ev| {
            let _ = app.emit(NATIVE_SIGNAL_EVENT, ev);
        });
        let mut broadcaster = state.inner.lock().await;
        broadcaster.start_broadcast(options, sink)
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

mod audio;
mod native;

use tauri::webview::{PermissionKind, PermissionResponse};
use tauri::{Manager, RunEvent};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .manage(audio::AudioState::default())
        .manage(native::NativeBroadcastState::default())
        .invoke_handler(tauri::generate_handler![
            audio::start_system_audio,
            audio::stop_system_audio,
            audio::list_audio_apps,
            audio::resolve_capture_target,
            native::native_is_available,
            native::list_capture_sources,
            native::native_start_broadcast,
            native::native_change_source,
            native::native_update_quality,
            native::native_set_audio_source,
            native::native_add_viewer,
            native::native_handle_answer,
            native::native_handle_ice,
            native::native_remove_viewer,
            native::native_stop_broadcast,
            native::native_get_stats,
        ])
        .on_permission_request(|_webview, kind| match kind {
            PermissionKind::DisplayCapture
            | PermissionKind::Autoplay
            | PermissionKind::ClipboardRead => PermissionResponse::Allow,
            _ => PermissionResponse::Default,
        })
        .build(tauri::generate_context!())
        .expect("error while building SSP desktop application");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            if let Some(native_state) = app_handle.try_state::<native::NativeBroadcastState>() {
                native_state.shutdown_sync();
            }
            if let Some(audio_state) = app_handle.try_state::<audio::AudioState>() {
                audio_state.stop_active();
            }
        }
    });
}

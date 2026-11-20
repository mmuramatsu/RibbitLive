mod audio;

use tauri::webview::{PermissionKind, PermissionResponse};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(audio::AudioState::default())
        .invoke_handler(tauri::generate_handler![
            audio::start_system_audio,
            audio::stop_system_audio,
            audio::list_audio_apps,
            audio::resolve_capture_target,
        ])
        .on_permission_request(|_webview, kind| match kind {
            PermissionKind::DisplayCapture
            | PermissionKind::Autoplay
            | PermissionKind::ClipboardRead => PermissionResponse::Allow,
            _ => PermissionResponse::Default,
        })
        .run(tauri::generate_context!())
        .expect("error while running SSP desktop application");
}

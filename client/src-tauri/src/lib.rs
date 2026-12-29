mod audio;
mod native;

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::webview::{PermissionKind, PermissionResponse};
use tauri::{Manager, RunEvent};

fn fnv1a_64(bytes: &[u8], seed: u64) -> u64 {
    let mut hash = seed;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[tauri::command]
fn get_device_token(app: tauri::AppHandle) -> String {
    let host_seed = format!(
        "{}:{}:{}",
        std::env::var("COMPUTERNAME").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default(),
        std::env::var("USERDOMAIN").unwrap_or_default(),
    );
    let h1 = fnv1a_64(host_seed.as_bytes(), 0xcbf29ce484222325);

    if let Ok(dir) = app.path().app_local_data_dir() {
        let token_path = dir.join("device_token.txt");
        if let Ok(existing) = fs::read_to_string(&token_path) {
            let clean = existing.trim();
            if clean.len() >= 16 {
                return clean.to_string();
            }
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let h2 = fnv1a_64(&nanos.to_le_bytes(), h1 ^ 0x9e3779b97f4a7c15);
        let token = format!("dt-{h1:016x}{h2:016x}");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(&token_path, &token);
        return token;
    }

    format!("dt-{h1:016x}")
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default().plugin(tauri_plugin_process::init());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    let app = builder
        .manage(audio::AudioState::default())
        .manage(native::NativeBroadcastState::default())
        .invoke_handler(tauri::generate_handler![
            get_device_token,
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
            native::native_update_viewer_constraints,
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
        .expect("error while building Ribbit Live desktop application");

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

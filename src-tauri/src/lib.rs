pub mod commands;
pub mod tauri_commands;

/// Commands the frontend can invoke.
pub use tauri_commands::*;

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            get_peer_id,
            get_network_status,
            pick_file,
            commands::frontend_log,
            get_contacts,
            get_chat_peers,
            add_contact,
            rename_contact,
            remove_contact,
            get_messages,
            search_messages,
            send_message,
            mark_read,
            send_file,
            get_file_transfers,
            open_file,
            send_call_signal,
            dial_peer,
            find_peer,
            subscribe_channel,
            unsubscribe_channel,
            publish_to_channel,
            auth_has_seed,
            auth_is_encrypted,
            auth_generate_mnemonic,
            auth_validate_mnemonic,
            auth_save_seed,
            auth_load_seed,
            auth_unlock,
        ])
        .setup(|app| {
            commands::setup(app)?;
            #[cfg(target_os = "linux")]
            if let Some(webview) = tauri::Manager::get_webview(app, "main") {
                allow_media_capture(&webview);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// Grants the page its own camera and microphone. The webview does not answer the permission
/// requests of WebKitGTK, and an unanswered request is a refusal: every call would then fail with
/// `NotAllowedError`. Only media requests are answered; everything else keeps the default.
#[cfg(target_os = "linux")]
fn allow_media_capture(webview: &tauri::Webview) {
    use webkit2gtk::{glib::ObjectExt, PermissionRequestExt, WebViewExt};

    let _ = webview.with_webview(|platform_webview| {
        platform_webview
            .inner()
            .connect_permission_request(|_, request| {
                let is_media = request.is::<webkit2gtk::UserMediaPermissionRequest>();
                if is_media {
                    request.allow();
                }
                // Handled by us only when allowed; anything else keeps the default answer.
                is_media
            });
    });
}

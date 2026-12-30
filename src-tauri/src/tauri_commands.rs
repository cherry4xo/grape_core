//! Commands the desktop frontend invokes, and the state they share.
//!
//! Nothing here logs message text, seed phrases or passwords.

use anyhow::Context;
use libp2p::{Multiaddr, PeerId};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;
use tauri_plugin_dialog::DialogExt;
use tokio::sync::{mpsc, oneshot, Mutex};
use tracing::info;
use videocalls::auth::AuthManager;
use videocalls::identity::Identity;
use videocalls::network::{NetworkCommand, NetworkStatus};
use videocalls::paths::Paths;
use videocalls::protocol::{MAX_FILE_SIZE, MAX_MESSAGE_LEN};
use videocalls::storage::{Contact, FileTransfer, Storage, StoredMessage};

/// Upper bound for how many messages one command returns.
const MAX_MESSAGE_LIMIT: i64 = 500;

/// The network starts only once the user has an identity: the seed is unlocked with a password,
/// or created / imported for the first time.
pub struct PendingAuth {
    pub unlock_tx: Arc<Mutex<Option<oneshot::Sender<Identity>>>>,
}

impl PendingAuth {
    /// Hands the identity to the waiting network, which starts exactly once.
    async fn unlock(&self, identity: Identity) -> String {
        let peer_id = identity.peer_id().to_string();
        if let Some(sender) = self.unlock_tx.lock().await.take() {
            let _ = sender.send(identity);
        }
        peer_id
    }
}

pub struct AppState {
    pub command_tx: mpsc::Sender<NetworkCommand>,
    pub storage: Arc<Storage>,
    pub peer_id: String,
    /// How this device is attached to the network; changes come as `network-status` events.
    pub network_status: Arc<std::sync::Mutex<NetworkStatus>>,
    /// Files received from peers are only ever opened from here.
    pub downloads_dir: PathBuf,
}

/// Disk access, Argon2 and sled block: keep them off the async runtime's worker threads.
async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// A blank contact name means "no name".
fn clean_name(name: Option<String>) -> Option<String> {
    name.map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

fn parse_peer_id(peer_id: &str) -> Result<PeerId, String> {
    peer_id
        .trim()
        .parse()
        .map_err(|_| "Invalid peer id".to_string())
}

async fn send_command(
    command: NetworkCommand,
    command_tx: &mpsc::Sender<NetworkCommand>,
) -> Result<(), String> {
    command_tx
        .send(command)
        .await
        .map_err(|_| "Network is not running".to_string())
}

// ── Identity ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn auth_has_seed(paths: State<'_, Paths>) -> Result<bool, String> {
    Ok(paths.seed_path().exists())
}

#[tauri::command]
pub async fn auth_is_encrypted(paths: State<'_, Paths>) -> Result<bool, String> {
    let seed_path = paths.seed_path();
    run_blocking(move || {
        let data = std::fs::read(seed_path)?;
        Ok(serde_json::from_slice::<videocalls::auth::EncryptedSeed>(&data).is_ok())
    })
    .await
}

#[tauri::command]
pub async fn auth_generate_mnemonic() -> Result<String, String> {
    run_blocking(|| AuthManager::new().generate_mnemonic()).await
}

#[tauri::command]
pub async fn auth_validate_mnemonic(words: String) -> Result<bool, String> {
    Ok(AuthManager::validate_mnemonic(&words))
}

/// Checks that the stored seed opens with `password` (or without one) and returns the peer id.
#[tauri::command]
pub async fn auth_load_seed(
    password: Option<String>,
    paths: State<'_, Paths>,
) -> Result<String, String> {
    let path = paths.seed_path();
    run_blocking(move || {
        let identity = match Identity::from_seed_file(&path) {
            Some(identity) => identity,
            // Not readable without a password: an encrypted seed needs the password the user typed.
            None => Identity::from_auth(&AuthManager::load(path, password.as_deref())?)?,
        };
        Ok(identity.peer_id().to_string())
    })
    .await
}

/// Stores a new or imported seed phrase and starts the network with the identity it yields.
/// Until this returns no network is running, so a first-run identity is never a throwaway one.
#[tauri::command]
pub async fn auth_save_seed(
    words: String,
    password: Option<String>,
    paths: State<'_, Paths>,
    state: State<'_, PendingAuth>,
) -> Result<String, String> {
    // An empty password would only look like protection.
    let password = password.filter(|password| !password.is_empty());
    let protected = password.is_some();
    let seed_path = paths.seed_path();
    let identity = run_blocking(move || {
        let mut auth = AuthManager::new();
        auth.import_mnemonic(&words)?;
        auth.save(seed_path, password.as_deref())?;
        Identity::from_auth(&auth)
    })
    .await?;
    info!("🔐 Seed saved (password protected: {protected}); starting the network");
    Ok(state.unlock(identity).await)
}

#[tauri::command]
pub async fn auth_unlock(
    password: String,
    paths: State<'_, Paths>,
    state: State<'_, PendingAuth>,
) -> Result<String, String> {
    let seed_path = paths.seed_path();
    let identity = run_blocking(move || {
        let auth = AuthManager::load(seed_path, Some(&password))?;
        Identity::from_auth(&auth)
    })
    .await;
    match identity {
        Ok(identity) => {
            info!("🔐 Seed unlocked; starting the network");
            Ok(state.unlock(identity).await)
        }
        Err(e) => {
            info!("🔐 Unlock failed: {e}");
            Err("Wrong password. Please try again.".to_string())
        }
    }
}

// ── Contacts ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_peer_id(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state.peer_id.clone())
}

/// How this device is attached to the network right now.
#[tauri::command]
pub async fn get_network_status(state: State<'_, AppState>) -> Result<NetworkStatus, String> {
    state
        .network_status
        .lock()
        .map(|status| *status)
        .map_err(|e| e.to_string())
}

/// Lets the user choose one file to send; `None` when the dialog is cancelled. The dialog
/// opens on the Rust side: the frontend needs no package and no permission of its own for it.
#[tauri::command]
pub async fn pick_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let dialog = app.dialog().clone();
    // The blocking dialog waits for the main thread, which must stay free to draw it.
    run_blocking(move || {
        Ok(dialog
            .file()
            .blocking_pick_file()
            .map(|path| path.to_string()))
    })
    .await
}

#[tauri::command]
pub async fn get_contacts(state: State<'_, AppState>) -> Result<Vec<Contact>, String> {
    let storage = Arc::clone(&state.storage);
    run_blocking(move || storage.get_contacts()).await
}

/// Every peer there is a conversation with, newest conversation first.
#[tauri::command]
pub async fn get_chat_peers(state: State<'_, AppState>) -> Result<Vec<Contact>, String> {
    let storage = Arc::clone(&state.storage);
    run_blocking(move || {
        let contacts = storage.get_contacts()?;
        Ok(storage
            .get_chat_peer_ids()?
            .into_iter()
            .map(|(peer_id, last_message)| {
                let mut contact = contacts
                    .iter()
                    .find(|contact| contact.peer_id == peer_id)
                    .cloned()
                    .unwrap_or(Contact {
                        peer_id: peer_id.clone(),
                        name: None,
                        last_seen: None,
                        is_manual: false,
                    });
                contact.last_seen = Some(last_message);
                contact
            })
            .collect())
    })
    .await
}

#[tauri::command]
pub async fn add_contact(
    peer_id: String,
    name: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let peer_id = parse_peer_id(&peer_id)?;
    info!("👥 Adding contact {peer_id}");
    let contact = Contact {
        peer_id: peer_id.to_string(),
        name: clean_name(name),
        last_seen: None,
        is_manual: true,
    };
    let storage = Arc::clone(&state.storage);
    run_blocking(move || storage.save_contact(&contact)).await
}

#[tauri::command]
pub async fn rename_contact(
    peer_id: String,
    name: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let peer_id = parse_peer_id(&peer_id)?;
    let name = clean_name(name);
    let storage = Arc::clone(&state.storage);
    run_blocking(move || storage.rename_contact(&peer_id, name)).await
}

#[tauri::command]
pub async fn remove_contact(peer_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = parse_peer_id(&peer_id)?;
    info!("👥 Removing contact {peer_id}");
    let storage = Arc::clone(&state.storage);
    run_blocking(move || storage.remove_contact(&peer_id)).await
}

// ── Messages ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_messages(
    chat_id: String,
    limit: Option<i64>,
    state: State<'_, AppState>,
) -> Result<Vec<StoredMessage>, String> {
    let limit = limit.unwrap_or(50).clamp(1, MAX_MESSAGE_LIMIT) as usize;
    let storage = Arc::clone(&state.storage);
    run_blocking(move || storage.get_messages(&chat_id, limit)).await
}

#[tauri::command]
pub async fn search_messages(
    query: String,
    limit: Option<i64>,
    state: State<'_, AppState>,
) -> Result<Vec<StoredMessage>, String> {
    let limit = limit.unwrap_or(50).clamp(1, MAX_MESSAGE_LIMIT) as usize;
    let storage = Arc::clone(&state.storage);
    run_blocking(move || storage.search_messages(&query, limit)).await
}

#[tauri::command]
pub async fn send_message(
    peer_id: String,
    message: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    check_message(&message)?;
    let peer_id = parse_peer_id(&peer_id)?;
    info!("📤 Sending a {} byte message to {peer_id}", message.len());
    send_command(
        NetworkCommand::SendMessage { peer_id, message },
        &state.command_tx,
    )
    .await
}

/// The conversation with `peer_id` is open and visible: its messages have been read.
#[tauri::command]
pub async fn mark_read(peer_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = parse_peer_id(&peer_id)?;
    send_command(NetworkCommand::MarkRead { peer_id }, &state.command_tx).await
}

fn check_message(message: &str) -> Result<(), String> {
    if message.trim().is_empty() || message.len() > MAX_MESSAGE_LEN {
        return Err(format!(
            "A message must be 1 to {MAX_MESSAGE_LEN} bytes long"
        ));
    }
    Ok(())
}

// ── Files ────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn send_file(
    peer_id: String,
    file_path: String,
    caption: Option<String>,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let peer_id = parse_peer_id(&peer_id)?;
    let file_path = PathBuf::from(file_path);
    let metadata = tokio::fs::metadata(&file_path)
        .await
        .map_err(|_| format!("File not found: {}", file_path.display()))?;
    if !metadata.is_file() {
        return Err(format!("Not a file: {}", file_path.display()));
    }
    if metadata.len() > MAX_FILE_SIZE {
        return Err(format!(
            "File is larger than the {MAX_FILE_SIZE} byte limit"
        ));
    }
    info!("📤 Sending a {} byte file to {peer_id}", metadata.len());
    let caption = caption.unwrap_or_default();
    send_command(
        NetworkCommand::SendFile {
            peer_id,
            file_path,
            caption,
        },
        &state.command_tx,
    )
    .await
}

#[tauri::command]
pub async fn get_file_transfers(
    chat_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<FileTransfer>, String> {
    let storage = Arc::clone(&state.storage);
    run_blocking(move || storage.get_file_transfers_for_chat(&chat_id)).await
}

/// Opens a received file with the system's default application.
/// The path comes from the webview, so only files inside the downloads directory qualify.
#[tauri::command]
pub async fn open_file(file_path: String, state: State<'_, AppState>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(target_os = "windows")]
    let opener = "explorer";
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";

    let downloads_dir = state.downloads_dir.clone();
    run_blocking(move || {
        // Canonical form on both sides: `..` segments and symlinks cannot mask the real location.
        let path = std::fs::canonicalize(&file_path)
            .with_context(|| format!("File not found: {file_path}"))?;
        let downloads =
            std::fs::canonicalize(&downloads_dir).context("No files have been received yet")?;
        if !path.starts_with(&downloads) {
            info!("🚫 Refused to open a file outside the downloads directory");
            return Err(anyhow::anyhow!("Only received files can be opened"));
        }
        info!("📎 Opening {}", path.display());
        std::process::Command::new(opener)
            .arg(&path)
            .spawn()
            .context("Failed to open file")?;
        Ok(())
    })
    .await
}

// ── Calls, network ───────────────────────────────────────────────────────────

#[tauri::command]
pub async fn send_call_signal(
    peer_id: String,
    call_id: String,
    signal_json: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let peer_id = parse_peer_id(&peer_id)?;
    send_command(
        NetworkCommand::SendCallSignal {
            peer_id,
            call_id,
            signal_json,
        },
        &state.command_tx,
    )
    .await
}

#[tauri::command]
pub async fn dial_peer(address: String, state: State<'_, AppState>) -> Result<(), String> {
    let address: Multiaddr = address
        .trim()
        .parse()
        .map_err(|_| "Invalid address".to_string())?;
    send_command(NetworkCommand::Dial { address }, &state.command_tx).await
}

#[tauri::command]
pub async fn find_peer(peer_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let peer_id = parse_peer_id(&peer_id)?;
    send_command(NetworkCommand::FindPeer { peer_id }, &state.command_tx).await
}

#[tauri::command]
pub async fn subscribe_channel(topic: String, state: State<'_, AppState>) -> Result<(), String> {
    send_command(
        NetworkCommand::SubscribeChannel { topic },
        &state.command_tx,
    )
    .await
}

#[tauri::command]
pub async fn unsubscribe_channel(topic: String, state: State<'_, AppState>) -> Result<(), String> {
    send_command(
        NetworkCommand::UnsubscribeChannel { topic },
        &state.command_tx,
    )
    .await
}

/// Channels are public broadcasts, unlike private chats.
#[tauri::command]
pub async fn publish_to_channel(
    topic: String,
    message: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    check_message(&message)?;
    send_command(
        NetworkCommand::PublishToChannel { topic, message },
        &state.command_tx,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_contact_names_mean_unnamed() {
        assert_eq!(
            clean_name(Some("  Alice ".into())).as_deref(),
            Some("Alice")
        );
        assert_eq!(clean_name(Some("   ".into())), None);
        assert_eq!(clean_name(None), None);
    }

    #[test]
    fn message_limits_are_validated() {
        check_message("hi").unwrap();
        assert!(check_message("   ").is_err());
        assert!(check_message(&"a".repeat(MAX_MESSAGE_LEN + 1)).is_err());
        check_message(&"a".repeat(MAX_MESSAGE_LEN)).unwrap();
    }

    #[test]
    fn peer_ids_are_validated_before_use() {
        assert!(parse_peer_id("not a peer id").is_err());
        assert!(parse_peer_id("12D3KooW").is_err());
        let peer_id = *videocalls::identity::Identity::generate().peer_id();
        assert_eq!(parse_peer_id(&format!("  {peer_id} ")).unwrap(), peer_id);
    }
}

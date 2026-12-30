//! Desktop shell: decides which identity to run with, starts the network and forwards its events
//! to the frontend.

use crate::tauri_commands::{AppState, PendingAuth};
use std::sync::Arc;
use tauri::{App, Emitter, Manager};
use tokio::sync::{broadcast, oneshot, Mutex};
use tracing::{error, info, warn};
use videocalls::paths;
use videocalls::{identity, network, storage};

/// How the network gets its identity at startup.
enum IdentitySource {
    /// A seed file readable without a password.
    Ready(Box<identity::Identity>),
    /// The user still has to create a seed or enter a password; the network starts once they do.
    Locked(oneshot::Receiver<identity::Identity>),
}

pub fn setup(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,libp2p=info".into()),
        )
        .init();

    let paths = data_directory(app)?;
    info!("📦 Data directory: {}", paths.base_dir().display());
    // The auth commands run before the network is up and read the seed from here.
    app.manage(paths.clone());

    let (unlock_tx, unlock_rx) = oneshot::channel::<identity::Identity>();
    app.manage(PendingAuth {
        unlock_tx: Arc::new(Mutex::new(Some(unlock_tx))),
    });

    // Without a usable seed there is nothing to run the network with. The network then waits for
    // the user: a first-run identity is the seed they create, never a throwaway key.
    let source = match identity::Identity::from_seed_file(&paths.seed_path()) {
        Some(identity) => IdentitySource::Ready(Box::new(identity)),
        None => IdentitySource::Locked(unlock_rx),
    };

    let storage = Arc::new(storage::Storage::new(&paths.db_dir())?);
    let config = network::NetworkConfig::new(&paths);
    let app_handle = app.handle().clone();

    tauri::async_runtime::spawn(async move {
        let identity = match source {
            IdentitySource::Ready(identity) => *identity,
            IdentitySource::Locked(receiver) => {
                info!("🔒 Waiting for the seed to be created or unlocked");
                let _ = app_handle.emit("auth-needs-password", ());
                match receiver.await {
                    Ok(identity) => identity,
                    Err(_) => return,
                }
            }
        };
        start_network(app_handle, identity, storage, config, paths).await;
    });

    Ok(())
}

/// Data lives outside the source tree for every build: `tauri dev` watches that tree and restarts
/// the app on every file written under it, so a database there restarts the app in a loop.
/// Development data is kept apart from the installed app's data.
fn data_directory(app: &App) -> Result<paths::Paths, Box<dyn std::error::Error>> {
    let system_dir = app.path().app_data_dir()?;
    let base_dir = if cfg!(debug_assertions) {
        system_dir.join("dev")
    } else {
        system_dir
    };
    Ok(paths::Paths::installed(base_dir))
}

async fn start_network(
    app_handle: tauri::AppHandle,
    identity: identity::Identity,
    storage: Arc<storage::Storage>,
    config: network::NetworkConfig,
    paths: paths::Paths,
) {
    info!("PeerId: {}", identity.peer_id());

    let mut net = match network::P2PNetwork::new(&identity, storage.clone(), config) {
        Ok(net) => net,
        Err(e) => {
            error!("Failed to create the P2P network: {e:#}");
            return;
        }
    };
    if let Err(e) = net.listen("/ip4/0.0.0.0/tcp/0") {
        error!("Failed to listen: {e:#}");
        return;
    }

    let command_tx = net.command_sender();
    let mut listener = net.event_receiver();
    app_handle.manage(AppState {
        command_tx,
        storage,
        peer_id: identity.peer_id().to_string(),
        network_status: net.network_status(),
        downloads_dir: paths.downloads_dir(),
    });

    let emitter = app_handle;
    tauri::async_runtime::spawn(async move {
        loop {
            match listener.recv().await {
                Ok(event) => {
                    let _ = emitter.emit(event.name(), &event);
                }
                // The frontend fell behind and missed a few events; the ones after still matter.
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    warn!("Frontend fell behind by {dropped} network event(s)");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    if let Err(e) = net.run().await {
        error!("Network stopped with an error: {e:#}");
    }
}

/// Prints a line of the frontend console in the application log, so that call diagnostics
/// (the `[WebRTC]` lines) end up in the terminal next to the network log. Debug builds only.
#[tauri::command]
pub fn frontend_log(level: String, message: String) {
    if !cfg!(debug_assertions) {
        return;
    }
    match level.as_str() {
        "error" => error!("[webview] {message}"),
        "warn" => warn!("[webview] {message}"),
        _ => info!("[webview] {message}"),
    }
}

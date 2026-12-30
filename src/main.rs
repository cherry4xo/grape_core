use anyhow::Result;
use std::sync::Arc;
use tracing::info;
use videocalls::{cli, identity, network, paths::Paths, storage};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,libp2p=info".into()),
        )
        .init();

    info!("VideoCalls P2P Node");

    let paths = Paths::local();
    let identity = identity::Identity::load_unattended(&paths.seed_path(), &paths.identity_path())?;
    info!("PeerId: {}", identity.peer_id());
    info!("📦 Data directory: {}", paths.base_dir().display());

    let storage = Arc::new(storage::Storage::new(&paths.db_dir())?);
    let mut network = network::P2PNetwork::new(
        &identity,
        storage.clone(),
        network::NetworkConfig::new(&paths),
    )?;
    network.listen("/ip4/0.0.0.0/tcp/0")?;

    let command_tx = network.command_sender();
    let event_rx = network.event_receiver();

    let cli_handle =
        tokio::spawn(async move { cli::CLI::new(command_tx, event_rx, storage).run().await });
    let network_handle = tokio::spawn(async move { network.run().await });

    tokio::select! {
        result = cli_handle => result??,
        result = network_handle => result??,
    }

    Ok(())
}

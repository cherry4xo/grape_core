//! `videocalls-node`: the server side of the network — bootstrap node, DHT server and relay.
//!
//! Runs on a server with a public address. Clients name it in `VIDEOCALLS_BOOTSTRAP`.
//!
//! Configuration (environment variables):
//! - `NODE_LISTEN` — comma-separated addresses to listen on.
//!   Default: `/ip4/0.0.0.0/tcp/443,/ip4/0.0.0.0/udp/443/quic-v1`
//! - `NODE_PUBLIC_ADDR` — comma-separated addresses by which clients reach this server, e.g.
//!   `/dns4/node.example.com/tcp/443`. A relay tells its clients to connect through these, so
//!   behind Docker or a port mapping they are not the addresses the node listens on.
//! - `NODE_DATA_DIR` — directory for the node's identity and DHT records. Default: `./node-data`

use anyhow::{Context, Result};
use std::path::PathBuf;
use tracing::{info, warn};
use videocalls::identity::Identity;
use videocalls::node::{Node, NodeConfig};

const DEFAULT_LISTEN: &str = "/ip4/0.0.0.0/tcp/443,/ip4/0.0.0.0/udp/443/quic-v1";

/// The value of an environment variable, or `default` when it is unset or blank.
fn env(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// A comma-separated list of multiaddrs from an environment variable.
fn addresses(name: &str, default: &str) -> Result<Vec<libp2p::Multiaddr>> {
    env(name, default)
        .split(',')
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(|address| {
            address
                .parse()
                .with_context(|| format!("Invalid address in {name}: {address:?}"))
        })
        .collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let listen_addrs = addresses("NODE_LISTEN", DEFAULT_LISTEN)?;
    let public_addrs = addresses("NODE_PUBLIC_ADDR", "")?;
    let data_dir = PathBuf::from(env("NODE_DATA_DIR", "./node-data"));

    // The identity must stay the same across restarts: it is part of the address every client
    // connects to.
    let identity = Identity::load_or_generate(&data_dir.join("identity.key"))
        .context("Failed to load or create the node identity")?;

    let mut node = Node::new(
        &identity,
        NodeConfig {
            listen_addrs: listen_addrs.clone(),
            data_dir,
        },
    )?;
    for address in &listen_addrs {
        info!("📡 Listening on {}", node.listen(address.clone()).await?);
    }
    for address in &public_addrs {
        node.announce_address(address.clone());
    }
    if public_addrs.is_empty() {
        warn!(
            "NODE_PUBLIC_ADDR is not set: clients this node relays for are told to connect \
             through the node's own address, which is unreachable from outside a container or NAT"
        );
    }

    // What to put into `VIDEOCALLS_BOOTSTRAP` on the clients: an address of this server with
    // the node's peer id appended.
    info!("Node PeerId: {}", node.peer_id());
    let hints = if public_addrs.is_empty() {
        &listen_addrs
    } else {
        &public_addrs
    };
    for address in hints {
        info!(
            "Client setting: VIDEOCALLS_BOOTSTRAP={address}/p2p/{}",
            node.peer_id()
        );
    }

    node.run().await
}

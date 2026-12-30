//! `videocalls-node`: the server side of the network — bootstrap node, DHT server and relay.
//!
//! Runs on a server with a public address. Clients name it in `VIDEOCALLS_BOOTSTRAP`.
//!
//! Configuration (environment variables):
//! - `NODE_PORT` — the port clients reach this server on, TCP and UDP alike. Default: 8443.
//!   A port below 1024 needs the right to bind it (`CAP_NET_BIND_SERVICE`).
//! - `NODE_PUBLIC_HOST` — the domain name or IP address by which clients reach this server. A
//!   relay tells its clients to connect through it, so behind Docker or a port mapping it is not
//!   the node's own address.
//! - `NODE_LISTEN` — comma-separated addresses to listen on, instead of the ones for `NODE_PORT`.
//! - `NODE_DATA_DIR` — directory for the node's identity and DHT records. Default: `./node-data`

use anyhow::{Context, Result};
use libp2p::Multiaddr;
use std::net::IpAddr;
use std::path::PathBuf;
use tracing::{info, warn};
use videocalls::identity::Identity;
use videocalls::node::{Node, NodeConfig};

const DEFAULT_PORT: u16 = 8443;

/// The value of an environment variable, or `default` when it is unset or blank.
fn env(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// A comma-separated list of multiaddrs from an environment variable.
fn addresses(name: &str, default: &str) -> Result<Vec<Multiaddr>> {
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

/// The port clients reach this server on.
fn port() -> Result<u16> {
    env("NODE_PORT", &DEFAULT_PORT.to_string())
        .trim()
        .parse()
        .context("NODE_PORT is not a port number")
}

/// Where the node listens for a port: everything, over TCP and over QUIC.
fn listen_on(port: u16) -> String {
    format!("/ip4/0.0.0.0/tcp/{port},/ip4/0.0.0.0/udp/{port}/quic-v1")
}

/// The address clients dial this server at: an IP as itself, a name to be resolved.
fn public_address(host: &str, port: u16) -> Result<Multiaddr> {
    let protocol = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(_)) => "ip4",
        Ok(IpAddr::V6(_)) => "ip6",
        Err(_) => "dns4",
    };
    format!("/{protocol}/{host}/tcp/{port}")
        .parse()
        .with_context(|| format!("NODE_PUBLIC_HOST is not a domain name or IP address: {host:?}"))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let port = port()?;
    let listen_addrs = addresses("NODE_LISTEN", &listen_on(port))?;
    let public_host = env("NODE_PUBLIC_HOST", "");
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

    // What to put into `VIDEOCALLS_BOOTSTRAP` on the clients: an address of this server with
    // the node's peer id appended.
    let reach_at = if public_host.is_empty() {
        warn!(
            "NODE_PUBLIC_HOST is not set: clients this node relays for are told to connect \
             through the node's own address, which is unreachable from outside a container or NAT"
        );
        listen_addrs.clone()
    } else {
        vec![public_address(&public_host, port)?]
    };
    // The node's own address is only a hint for the log: announcing it would send clients to
    // an address that is private inside a container.
    if !public_host.is_empty() {
        node.announce_address(reach_at[0].clone());
    }
    info!("Node PeerId: {}", node.peer_id());
    for address in &reach_at {
        info!(
            "Client setting: VIDEOCALLS_BOOTSTRAP={address}/p2p/{}",
            node.peer_id()
        );
    }

    node.run().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_reach_the_node_at_its_public_host_and_port() {
        assert_eq!(
            public_address("node.example.com", 8443).unwrap(),
            "/dns4/node.example.com/tcp/8443".parse().unwrap()
        );
        assert_eq!(
            public_address("203.0.113.10", 9443).unwrap(),
            "/ip4/203.0.113.10/tcp/9443".parse().unwrap()
        );
        assert_eq!(
            public_address("2001:db8::1", 8443).unwrap(),
            "/ip6/2001:db8::1/tcp/8443".parse().unwrap()
        );
        assert!(public_address("node.example.com/path", 8443).is_err());
    }

    #[test]
    fn the_node_listens_on_its_port_over_tcp_and_quic() {
        assert_eq!(
            listen_on(8443),
            "/ip4/0.0.0.0/tcp/8443,/ip4/0.0.0.0/udp/8443/quic-v1"
        );
    }
}

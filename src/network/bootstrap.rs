//! Bootstrap nodes: the well-known peers a client joins the network through.
//!
//! A network is built around its own nodes (`videocalls-node`), not around the public IPFS DHT:
//! the Kademlia protocol name is private to this application, so public bootstrap nodes are of
//! no use and would only leak the client's address to third parties.

use libp2p::{Multiaddr, PeerId, multiaddr::Protocol};
use std::str::FromStr;

/// Addresses of the nodes every client starts from, so that builds for other people need no
/// configuration. The address comes from the node's log (`Client setting: …`), see `deploy/`.
/// A node that moves to another address gets a new entry here: the old one is dropped once
/// every client has updated.
const BUILT_IN_ADDRESSES: &[&str] =
    &["/ip4/103.137.248.23/tcp/8443/p2p/12D3KooWMmZaqbw59iUikhwqvmzdwSugCVHzvKnUDfieX6ZUAzM3"];

/// Comma-separated list of bootstrap addresses. Overrides the built-in ones; an empty value
/// means "no bootstrap node", i.e. LAN only.
pub const ENV_VAR: &str = "VIDEOCALLS_BOOTSTRAP";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapNode {
    pub peer_id: PeerId,
    pub address: Multiaddr,
}

impl FromStr for BootstrapNode {
    type Err = String;

    /// The peer id is part of the address, e.g. `/dns4/boots.example.com/tcp/443/p2p/12D3KooW…`.
    fn from_str(address: &str) -> Result<Self, Self::Err> {
        let parsed: Multiaddr = address
            .parse()
            .map_err(|e| format!("Invalid bootstrap address {address:?}: {e}"))?;
        let peer_id = peer_id_of(&parsed)
            .ok_or_else(|| format!("Bootstrap address {address:?} must end with /p2p/<peer id>"))?;
        Ok(Self {
            peer_id,
            address: parsed,
        })
    }
}

fn peer_id_of(address: &Multiaddr) -> Option<PeerId> {
    match address.iter().last()? {
        Protocol::P2p(peer_id) => Some(peer_id),
        _ => None,
    }
}

/// Parses a comma-separated list of bootstrap addresses.
pub fn parse_list(list: &str) -> Result<Vec<BootstrapNode>, String> {
    list.split(',')
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(BootstrapNode::from_str)
        .collect()
}

/// The bootstrap nodes of this run: [`ENV_VAR`] when it is set, else the built-in ones.
pub fn from_env_or_default() -> Result<Vec<BootstrapNode>, String> {
    match std::env::var(ENV_VAR) {
        Ok(list) => parse_list(&list),
        Err(_) => parse_list(&BUILT_IN_ADDRESSES.join(",")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "12D3KooWKnDdG3iXw9eTFijk3EWSunZcFi54Zka4wmtqtt6rPxc8";

    #[test]
    fn a_bootstrap_address_carries_its_peer_id() {
        let node: BootstrapNode = format!("/dns4/boots.example.com/tcp/443/p2p/{ID}")
            .parse()
            .unwrap();
        assert_eq!(node.peer_id.to_string(), ID);
        assert_eq!(
            node.address.to_string(),
            format!("/dns4/boots.example.com/tcp/443/p2p/{ID}")
        );
    }

    #[test]
    fn a_list_is_split_and_trimmed() {
        let nodes = parse_list(&format!(
            "/ip4/1.2.3.4/tcp/443/p2p/{ID}, /ip4/1.2.3.4/udp/443/quic-v1/p2p/{ID},"
        ))
        .unwrap();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].peer_id, nodes[1].peer_id);
    }

    #[test]
    fn the_built_in_addresses_are_valid() {
        // A typo here would leave every client without a network, and only at runtime.
        assert_eq!(
            parse_list(&BUILT_IN_ADDRESSES.join(",")).unwrap().len(),
            BUILT_IN_ADDRESSES.len()
        );
    }

    #[test]
    fn an_empty_list_means_no_bootstrap_node() {
        assert!(parse_list("").unwrap().is_empty());
        assert!(parse_list(" , ").unwrap().is_empty());
    }

    #[test]
    fn addresses_without_a_peer_id_or_not_valid_are_rejected() {
        for address in [
            "/ip4/1.2.3.4/tcp/443",
            "boots.example.com",
            "/ip4/1.2.3.4/tcp/443/p2p/not-a-peer",
        ] {
            let error = address.parse::<BootstrapNode>().unwrap_err();
            assert!(error.contains(address), "{error}");
        }
    }
}

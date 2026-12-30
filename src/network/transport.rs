use anyhow::Result;
use futures::future::Either;
use libp2p::multiaddr::Protocol;
use libp2p::relay;
use libp2p::{
    PeerId,
    core::{Transport, muxing::StreamMuxerBox, transport::Boxed, upgrade},
    dns,
    identity::Keypair,
    noise, quic, tcp, yamux,
};

use super::bootstrap::BootstrapNode;

/// Carries one connection: directly over QUIC or TCP, or through a relay.
type Output = (PeerId, StreamMuxerBox);

/// Builds the transport and the behaviour it is tied to. The relay client comes as a pair: the
/// transport carries connections through a relay, the behaviour must be part of the swarm.
pub fn build_transport(keypair: &Keypair) -> Result<(Boxed<Output>, relay::client::Behaviour)> {
    let (relay_transport, relay_client) = relay::client::new(PeerId::from(keypair.public()));

    // A relayed connection and a plain TCP connection are both raw streams. Noise and yamux are
    // layered on top of either, so a relayed connection is end-to-end encrypted between the two
    // peers and opaque to the relay.
    let tcp_transport = tcp::tokio::Transport::default();

    let relay_or_tcp = relay_transport
        .or_transport(tcp_transport)
        .upgrade(upgrade::Version::V1)
        .authenticate(noise::Config::new(keypair)?)
        .multiplex(yamux::Config::default())
        .map(|(peer_id, muxer), _| (peer_id, StreamMuxerBox::new(muxer)));

    let quic_transport = quic::tokio::Transport::new(quic::Config::new(keypair))
        .map(|(peer_id, muxer), _| (peer_id, StreamMuxerBox::new(muxer)));

    let transport = relay_or_tcp
        .or_transport(quic_transport)
        .map(|either, _| match either {
            Either::Left(output) => output,
            Either::Right(output) => output,
        });

    // Wrap with DNS resolver to support `/dnsaddr/`, `/dns4/`, `/dns6` multiaddrs
    let transport = dns::tokio::Transport::system(transport)?.boxed();

    Ok((transport, relay_client))
}

/// The address under which `peer_id` is reachable through `relay`.
/// Listening on it asks the relay for a reservation; dialling it opens a circuit through the relay.
pub fn relayed_address(relay: &BootstrapNode, peer_id: PeerId) -> libp2p::Multiaddr {
    libp2p::Multiaddr::from_iter(
        relay
            .address
            .iter()
            .filter(|part| !matches!(part, Protocol::P2p(_)))
            .chain([
                Protocol::P2p(relay.peer_id),
                Protocol::P2pCircuit,
                Protocol::P2p(peer_id),
            ]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(address: &str, peer_id: &str) -> BootstrapNode {
        BootstrapNode {
            address: address.parse().unwrap(),
            peer_id: peer_id.parse().unwrap(),
        }
    }

    #[test]
    fn a_relayed_address_names_the_relay_and_the_peer() {
        const RELAY: &str = "12D3KooWKnDdG3iXw9eTFijk3EWSunZcFi54Zka4wmtqtt6rPxc8";
        const ME: &str = "12D3KooWDKECHTM8dWySMnGhHdBVZsiY6WwHX3KzuUZzqDhYtoiC";

        // With and without the relay's peer id on the relay address.
        for address in [
            format!("/dns4/boots.example.com/tcp/443/p2p/{RELAY}"),
            "/ip4/127.0.0.1/tcp/40441".to_string(),
        ] {
            let expected_prefix = address.split("/p2p/").next().unwrap().to_string();
            let relayed = relayed_address(&node(&address, RELAY), ME.parse().unwrap());
            assert_eq!(
                relayed.to_string(),
                format!("{expected_prefix}/p2p/{RELAY}/p2p-circuit/p2p/{ME}")
            );
        }
    }
}

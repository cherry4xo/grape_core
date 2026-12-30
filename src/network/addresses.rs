//! Where a client can be reached, published to the DHT under its peer id.
//!
//! The record is not signed: anyone can publish addresses for any peer id. That misleads at
//! worst — a connection only counts once the remote proves it owns the peer id.

use libp2p::kad;
use libp2p::{Multiaddr, PeerId};
use std::time::{Duration, Instant};

/// How long the DHT keeps the addresses of a client after it stops announcing them.
const TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// How often a client that is online tells the DHT its addresses again.
pub const REPUBLISH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The DHT key the addresses of `peer` are stored under.
pub fn record_key(peer: &PeerId) -> kad::RecordKey {
    kad::RecordKey::new(&format!("/videocalls/addresses/{peer}"))
}

/// The record that tells the DHT where `peer` is reached.
pub fn record(peer: &PeerId, addresses: &[Multiaddr], now: Instant) -> kad::Record {
    let value = addresses
        .iter()
        .map(Multiaddr::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes();
    kad::Record {
        key: record_key(peer),
        value,
        publisher: Some(*peer),
        expires: Some(now + TTL),
    }
}

/// The addresses another client published. A record that is not a list of addresses (from
/// another version of the application, or forged) yields none.
pub fn decode(value: &[u8]) -> Vec<Multiaddr> {
    let Ok(text) = std::str::from_utf8(value) else {
        return Vec::new();
    };
    let parsed = text
        .split('\n')
        .map(str::parse::<Multiaddr>)
        .collect::<Result<Vec<_>, _>>();
    // An empty string parses as an empty multiaddr, which names no address either.
    match parsed {
        Ok(addresses) if addresses.iter().all(|address| !address.is_empty()) => addresses,
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> Multiaddr {
        text.parse().unwrap()
    }

    #[test]
    fn addresses_survive_a_record_round_trip() {
        let (peer, other) = (PeerId::random(), PeerId::random());
        let published = vec![
            address("/dns4/node.example.com/tcp/443"),
            address("/ip4/127.0.0.1/udp/44443/quic-v1/p2p-circuit"),
        ];

        let record = record(&peer, &published, Instant::now());

        assert_eq!(
            record_key(&other),
            kad::RecordKey::new(&format!("/videocalls/addresses/{other}"))
        );
        assert_ne!(record_key(&peer), record_key(&other));
        assert_eq!(decode(&record.value), published);
        assert!(!record.is_expired(Instant::now() + TTL - Duration::from_secs(1)));
        assert!(record.is_expired(Instant::now() + TTL));
    }

    #[test]
    fn a_record_that_names_no_address_is_ignored() {
        assert!(decode(b"").is_empty());
        assert!(decode(b"\xff\xfe not text").is_empty());
        assert!(decode(b"not a multiaddr").is_empty());
        // One bad line invalidates the whole list: a partially trusted list is worse than none.
        assert!(decode(b"/ip4/127.0.0.1/tcp/1\nnot a multiaddr").is_empty());
    }
}

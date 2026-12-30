use crate::network::kad_store::PersistentStore;
use crate::protocol::{self, MessageCodec};
use anyhow::Result;
use libp2p::{
    PeerId, StreamProtocol, autonat, dcutr, gossipsub, identify, kad, mdns, ping, relay,
    request_response, swarm::NetworkBehaviour,
};
use std::time::Duration;

#[derive(NetworkBehaviour)]
pub struct MyBehaviour {
    /// Paired with the relay client transport: reservations and circuits.
    pub relay: relay::client::Behaviour,
    /// Replaces a relayed connection with a direct one when the network allows it.
    pub dcutr: dcutr::Behaviour,
    pub ping: ping::Behaviour,
    pub mdns: mdns::tokio::Behaviour,
    pub request_response: request_response::Behaviour<MessageCodec>,
    pub kademlia: kad::Behaviour<PersistentStore>,
    pub gossipsub: gossipsub::Behaviour,
    pub autonat: autonat::Behaviour,
    pub identify: identify::Behaviour,
}

impl MyBehaviour {
    pub fn new(
        peer_id: PeerId,
        keypair: &libp2p::identity::Keypair,
        kad_store_dir: std::path::PathBuf,
        relay_client: relay::client::Behaviour,
    ) -> Result<Self> {
        std::fs::create_dir_all(&kad_store_dir)?;
        let store = PersistentStore::new(kad_store_dir, peer_id)
            .map_err(|e| anyhow::anyhow!("Failed to create persistent kad store: {}", e))?;
        // A protocol name of our own: this DHT is shared with other instances of this
        // application only, not with the public IPFS network.
        let kad_config = kad::Config::new(StreamProtocol::new(super::KAD_PROTOCOL_NAME));
        let mut kademlia = kad::Behaviour::with_config(peer_id, store, kad_config);

        kademlia.set_mode(Some(kad::Mode::Server));

        // The default message id is derived from the (signed) sender and sequence number.
        // A plain hash of the payload would merge identical messages from different authors
        // and let a peer forge collisions to suppress messages.
        let gossipsub_config = gossipsub::ConfigBuilder::default()
            .heartbeat_interval(Duration::from_secs(10))
            .validation_mode(gossipsub::ValidationMode::Strict)
            .build()
            .map_err(|e| anyhow::anyhow!("Gossipsub config error: {}", e))?;

        let gossipsub = gossipsub::Behaviour::new(
            gossipsub::MessageAuthenticity::Signed(keypair.clone()),
            gossipsub_config,
        )
        .map_err(|e| anyhow::anyhow!("Failed to create gossipsub client: {}", e))?;

        let autonat = autonat::Behaviour::new(
            peer_id,
            autonat::Config {
                retry_interval: Duration::from_secs(90),
                refresh_interval: Duration::from_secs(30 * 60),
                boot_delay: Duration::from_secs(5),
                throttle_server_period: Duration::ZERO,
                only_global_ips: true,
                ..Default::default()
            },
        );

        let identify = identify::Behaviour::new(
            identify::Config::new(super::PROTOCOL_VERSION.to_string(), keypair.public())
                .with_push_listen_addr_updates(true)
                .with_interval(Duration::from_secs(5 * 60)),
        );

        Ok(Self {
            relay: relay_client,
            dcutr: dcutr::Behaviour::new(peer_id),
            ping: ping::Behaviour::new(ping::Config::new()),
            mdns: mdns::tokio::Behaviour::new(mdns::Config::default(), peer_id)?,
            request_response: protocol::create_behaviour(),
            kademlia,
            gossipsub,
            autonat,
            identify,
        })
    }

    pub fn subscribe(&mut self, topic: &str) -> Result<bool> {
        let topic = gossipsub::IdentTopic::new(topic);
        self.gossipsub
            .subscribe(&topic)
            .map_err(|e| anyhow::anyhow!("Subscribe error: {:?}", e))
    }

    pub fn unsubscribe(&mut self, topic: &str) -> Result<bool> {
        let topic = gossipsub::IdentTopic::new(topic);
        Ok(self.gossipsub.unsubscribe(&topic))
    }

    pub fn publish(&mut self, topic: &str, data: Vec<u8>) -> Result<gossipsub::MessageId> {
        let topic = gossipsub::IdentTopic::new(topic);
        self.gossipsub
            .publish(topic, data)
            .map_err(|e| anyhow::anyhow!("Publish error: {:?}", e))
    }

    pub fn subscriptions(&self) -> Vec<String> {
        self.gossipsub.topics().map(|t| t.to_string()).collect()
    }

    pub fn add_bootstrap_peer(&mut self, peer_id: PeerId, addr: libp2p::Multiaddr) {
        self.kademlia.add_address(&peer_id, addr);
    }

    pub fn bootstrap(&mut self) -> Result<kad::QueryId> {
        self.kademlia
            .bootstrap()
            .map_err(|e| anyhow::anyhow!("Bootstrap failed: {:?}", e))
    }
}

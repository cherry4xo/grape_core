//! The server side of the network: what `videocalls-node` runs.
//!
//! A node has a public address and is the peer every client starts from. It keeps the DHT
//! (bootstrap node and record store) and relays traffic for clients that cannot be reached
//! directly. It never sees plaintext: messages are end-to-end encrypted by the clients, and a
//! relayed connection is itself Noise-encrypted from client to client.

use crate::identity::Identity;
use crate::network::{KAD_PROTOCOL_NAME, kad_store::PersistentStore, transport};
use anyhow::{Context, Result};
use futures::StreamExt;
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{Multiaddr, PeerId, StreamProtocol, Swarm, identify, kad, ping, relay};
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;
use tracing::{debug, info, warn};

/// How many DHT records a node keeps for the network. Clients keep 1024 each.
const NODE_RECORD_CAPACITY: usize = 16_384;

pub struct NodeConfig {
    /// Where the node accepts connections, e.g. `/ip4/0.0.0.0/tcp/8443`.
    pub listen_addrs: Vec<Multiaddr>,
    /// Directory for the node's own data: the DHT record store.
    pub data_dir: PathBuf,
}

#[derive(NetworkBehaviour)]
struct NodeBehaviour {
    /// Paired with the transport, which is shared with the clients; the node itself relays.
    relay_client: relay::client::Behaviour,
    relay: relay::Behaviour,
    kademlia: kad::Behaviour<PersistentStore>,
    identify: identify::Behaviour,
    ping: ping::Behaviour,
}

/// A node of this application's network.
pub struct Node {
    swarm: Swarm<NodeBehaviour>,
    peer_id: PeerId,
}

impl Node {
    pub fn new(identity: &Identity, config: NodeConfig) -> Result<Self> {
        let peer_id = *identity.peer_id();
        let keypair = identity.keypair();

        let store = PersistentStore::with_limits(
            config.data_dir.join("kad_store"),
            peer_id,
            NODE_RECORD_CAPACITY,
        )
        .context("Failed to open the DHT record store")?;
        let kad_config = kad::Config::new(StreamProtocol::new(KAD_PROTOCOL_NAME));
        let mut kademlia = kad::Behaviour::with_config(peer_id, store, kad_config);
        kademlia.set_mode(Some(kad::Mode::Server));

        let (transport, relay_client) = transport::build_transport(keypair)?;
        Ok(Self {
            swarm: Swarm::new(
                transport,
                NodeBehaviour {
                    relay_client,
                    relay: relay::Behaviour::new(peer_id, relay_config()),
                    kademlia,
                    identify: identify::Behaviour::new(
                        identify::Config::new(
                            crate::network::PROTOCOL_VERSION.to_string(),
                            keypair.public(),
                        )
                        .with_push_listen_addr_updates(true),
                    ),
                    ping: ping::Behaviour::new(ping::Config::new()),
                },
                peer_id,
                libp2p::swarm::Config::with_tokio_executor(),
            ),
            peer_id,
        })
    }

    pub fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    /// Announces `address` as one of the node's public addresses. Clients that ask the node to
    /// relay for them are handed these addresses to dial through, so a node behind a port mapping
    /// or NAT announces the address by which it is reached from outside, not the one it listens on.
    pub fn announce_address(&mut self, address: Multiaddr) {
        info!("📡 Public address: {address}");
        self.swarm.add_external_address(address);
    }

    /// Starts listening on `address` and waits until it is bound, so that a port of 0 in
    /// `address` becomes the real port in the returned address.
    pub async fn listen(&mut self, address: Multiaddr) -> Result<Multiaddr> {
        self.swarm
            .listen_on(address.clone())
            .with_context(|| format!("Failed to listen on {address}"))?;
        // The listener reports its address only once the swarm is polled.
        loop {
            match self.swarm.select_next_some().await {
                SwarmEvent::NewListenAddr { address, .. } => return Ok(address),
                SwarmEvent::ListenerClosed {
                    addresses, reason, ..
                } if addresses.contains(&address) => {
                    return Err(anyhow::anyhow!("Failed to listen on {address}: {reason:?}"));
                }
                // Nothing is connected yet; whatever else the swarm reports first is not ours to keep.
                _ => {}
            }
        }
    }

    /// Serves the network until the process is stopped.
    pub async fn run(&mut self) -> Result<()> {
        self.run_until(std::future::pending()).await
    }

    /// Serves the network until `shutdown` resolves, then stops cleanly and lets the node be
    /// dropped: its listening addresses and its connections close.
    pub async fn run_until(&mut self, shutdown: impl Future<Output = ()>) -> Result<()> {
        let mut shutdown = Box::pin(shutdown);
        info!("🌐 Node {} is running", self.peer_id);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                event = self.swarm.select_next_some() => self.handle_event(event),
            }
        }
        info!("🛑 Node stopped");
        Ok(())
    }

    fn handle_event(&mut self, event: SwarmEvent<NodeBehaviourEvent>) {
        match event {
            SwarmEvent::NewListenAddr { address, .. } => info!("📡 Listening on {address}"),
            SwarmEvent::ConnectionEstablished {
                peer_id, endpoint, ..
            } => {
                info!(
                    "✅ {peer_id} connected from {}",
                    endpoint.get_remote_address()
                );
            }
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established,
                cause,
                ..
            } => {
                if num_established == 0 {
                    info!("❌ {peer_id} disconnected: {cause:?}");
                }
            }
            // What a peer says about itself feeds the routing table: the node learns the
            // addresses of the clients that pass through it.
            SwarmEvent::Behaviour(NodeBehaviourEvent::Identify(identify::Event::Received {
                peer_id,
                info,
                ..
            })) => {
                for address in info.listen_addrs {
                    self.swarm
                        .behaviour_mut()
                        .kademlia
                        .add_address(&peer_id, address);
                }
            }
            SwarmEvent::Behaviour(NodeBehaviourEvent::Relay(event)) => match event {
                relay::Event::ReservationReqAccepted {
                    src_peer_id,
                    renewed,
                } => {
                    info!(
                        "🔌 Relay reservation {} for {src_peer_id}",
                        if renewed { "renewed" } else { "accepted" }
                    );
                }
                relay::Event::ReservationReqDenied {
                    src_peer_id,
                    status,
                } => {
                    warn!("🔌 Relay reservation of {src_peer_id} denied: {status:?}");
                }
                relay::Event::ReservationTimedOut { src_peer_id } => {
                    info!("🔌 Relay reservation of {src_peer_id} timed out");
                }
                relay::Event::CircuitReqAccepted {
                    src_peer_id,
                    dst_peer_id,
                } => {
                    info!("🔌 Relaying {src_peer_id} ↔ {dst_peer_id}");
                }
                relay::Event::CircuitClosed {
                    src_peer_id,
                    dst_peer_id,
                    ..
                } => {
                    info!("🔌 Stopped relaying {src_peer_id} ↔ {dst_peer_id}");
                }
                relay::Event::CircuitReqDenied {
                    src_peer_id,
                    dst_peer_id,
                    status,
                } => {
                    warn!("🔌 Circuit {src_peer_id} → {dst_peer_id} denied: {status:?}");
                }
                _ => {}
            },
            SwarmEvent::Behaviour(other) => debug!("{other:?}"),
            _ => {}
        }
    }
}

/// A relay only forwards encrypted bytes between two clients, so it is sized for whole
/// conversations and file transfers. The library defaults are meant for short signalling
/// connections: two minutes and 128 KiB per circuit.
fn relay_config() -> relay::Config {
    relay::Config {
        max_circuits: 128,
        max_circuit_duration: Duration::from_secs(60 * 60),
        max_circuit_bytes: 1 << 30,
        ..relay::Config::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{
        NetworkCommand, NetworkConfig, NetworkEvent, NetworkStatus, P2PNetwork,
        bootstrap::BootstrapNode,
    };
    use crate::storage::Storage;
    use std::path::Path;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::sync::{broadcast, mpsc, oneshot};

    const WAIT: Duration = Duration::from_secs(15);

    /// Everything a client reported, in order. A dedicated task records the events, so none is
    /// lost while the test looks at another client: the event channel drops its oldest events
    /// when nobody reads it and more than a hundred pile up, which other tests running at the
    /// same time easily cause.
    #[derive(Clone, Default)]
    struct EventLog {
        events: Arc<StdMutex<Vec<NetworkEvent>>>,
    }

    impl EventLog {
        fn record(mut receiver: broadcast::Receiver<NetworkEvent>) -> Self {
            let log = Self::default();
            let events = log.events.clone();
            tokio::spawn(async move {
                loop {
                    match receiver.recv().await {
                        Ok(event) => events.lock().unwrap().push(event),
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            log
        }

        /// The first event that `pick` turns into a value.
        fn find<T>(&self, mut pick: impl FnMut(&NetworkEvent) -> Option<T>) -> Option<T> {
            self.events.lock().unwrap().iter().find_map(&mut pick)
        }

        fn count(&self, is_counted: impl Fn(&NetworkEvent) -> bool) -> usize {
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| is_counted(e))
                .count()
        }

        /// Waits until an event that `pick` turns into a value has been reported. A timeout says
        /// what was expected and what came instead.
        async fn wait_for<T>(
            &self,
            expected: &str,
            mut pick: impl FnMut(&NetworkEvent) -> Option<T>,
        ) -> T {
            self.wait_until(expected, || self.find(&mut pick)).await
        }

        /// Waits until at least `min` events that `is_counted` accepts have been reported.
        async fn wait_for_count(
            &self,
            expected: &str,
            min: usize,
            is_counted: impl Fn(&NetworkEvent) -> bool,
        ) {
            self.wait_until(expected, || (self.count(&is_counted) >= min).then_some(()))
                .await
        }

        async fn wait_until<T>(&self, expected: &str, mut probe: impl FnMut() -> Option<T>) -> T {
            let deadline = tokio::time::Instant::now() + WAIT;
            loop {
                if let Some(value) = probe() {
                    return value;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for {expected}; events reported instead: {:#?}",
                    self.events.lock().unwrap()
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// The node every client enters the network through.
    struct TestNode {
        identity: Identity,
        address: Multiaddr,
        /// Sending stops the node cleanly: it lets the node be dropped in this test's stead.
        stop: oneshot::Sender<()>,
    }

    async fn start_node(data_dir: &Path, identity: Identity, listen_on: Multiaddr) -> TestNode {
        let mut node = Node::new(
            &identity,
            NodeConfig {
                listen_addrs: Vec::new(),
                data_dir: data_dir.to_path_buf(),
            },
        )
        .unwrap();
        let address = node.listen(listen_on).await.unwrap();
        // The relay hands this address to the clients it relays for.
        node.announce_address(address.clone());
        let (stop, stopped) = oneshot::channel();
        tokio::spawn(async move {
            node.run_until(async move {
                let _ = stopped.await;
            })
            .await
            .unwrap();
        });
        TestNode {
            identity,
            address,
            stop,
        }
    }

    /// A node with a new identity on a free local port.
    async fn start_fresh_node(data_dir: &Path) -> TestNode {
        start_node(
            data_dir,
            Identity::generate(),
            "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
        )
        .await
    }

    /// A client whose only way into the network is `node`: it bootstraps through it and asks it
    /// for a relay reservation. It listens on loopback only, while mDNS tells the others its LAN
    /// address: other clients cannot reach it directly, only through the relay.
    struct TestClient {
        peer_id: PeerId,
        command_tx: mpsc::Sender<NetworkCommand>,
        events: EventLog,
    }

    async fn start_client(data_dir: &Path, node: &TestNode, lan_discovery: bool) -> TestClient {
        let identity = Identity::generate();
        let mut network = P2PNetwork::new(
            &identity,
            Arc::new(Storage::new(&data_dir.join("storage")).unwrap()),
            NetworkConfig {
                kad_store_dir: data_dir.join("kad"),
                downloads_dir: data_dir.join("downloads"),
                bootstrap_nodes: vec![BootstrapNode {
                    peer_id: *node.identity.peer_id(),
                    address: node.address.clone(),
                }],
                lan_discovery,
            },
        )
        .unwrap();
        network.listen("/ip4/127.0.0.1/tcp/0").unwrap();
        let command_tx = network.command_sender();
        let events = EventLog::record(network.event_receiver());
        tokio::spawn(async move {
            network.run().await.unwrap();
        });
        TestClient {
            peer_id: *identity.peer_id(),
            command_tx,
            events,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_client_finds_another_by_peer_id_in_the_dht() {
        // Without local discovery, the DHT record is the only way to learn another client's
        // address.
        let dir = tempfile::tempdir().unwrap();
        let node = start_fresh_node(&dir.path().join("node")).await;
        let alice = start_client(&dir.path().join("alice"), &node, false).await;
        let bob = start_client(&dir.path().join("bob"), &node, false).await;
        // The record reaches the node with Alice's announcement; a lookup that comes first
        // finds nothing, so Bob asks again until it does.
        let alice_relayed = await_relay_reservation(&alice).await;
        let (alice_id, deadline) = (alice.peer_id, tokio::time::Instant::now() + WAIT);
        let addresses = loop {
            bob.command_tx
                .send(NetworkCommand::FindPeer { peer_id: alice_id })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Some(found) = bob.events.find(|event| match event {
                NetworkEvent::PeerAddressFound { peer_id, addresses } if *peer_id == alice_id => {
                    Some(addresses.clone())
                }
                _ => None,
            }) {
                break found;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "The DHT never named Alice's address; events reported instead: {:#?}",
                bob.events.events.lock().unwrap()
            );
        };
        // Alice's relayed address is all it publishes: it listens on loopback and has no
        // public address.
        assert_eq!(
            addresses,
            vec![alice_relayed.to_string()],
            "the addresses came from the DHT record"
        );

        // Dialled on them, Alice is connected to and gets messages from Bob.
        bob.events
            .wait_for("the key exchange with Alice", |event| {
                matches!(event, NetworkEvent::PeerConnected { peer_id } if *peer_id == alice_id)
                    .then_some(())
            })
            .await;
        bob.command_tx
            .send(NetworkCommand::SendMessage {
                peer_id: alice_id,
                message: "found you in the DHT".to_string(),
            })
            .await
            .unwrap();
        let received = alice
            .events
            .wait_for("the message from Bob", |event| match event {
                NetworkEvent::MessageReceived {
                    peer_id, message, ..
                } if *peer_id == bob.peer_id => Some(message.clone()),
                _ => None,
            })
            .await;
        assert_eq!(received, "found you in the DHT");
    }

    fn entered_the_dht(event: &NetworkEvent) -> bool {
        matches!(event, NetworkEvent::DhtReady)
    }

    fn made_a_reservation(event: &NetworkEvent) -> bool {
        matches!(event, NetworkEvent::RelayReserved { renewed: false, .. })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clients_recover_when_the_node_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let node_dir = dir.path().join("node");
        let identity = Identity::generate();
        let node = start_node(
            &node_dir,
            identity.clone(),
            "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
        )
        .await;
        let alice = start_client(&dir.path().join("alice"), &node, false).await;
        let bob = start_client(&dir.path().join("bob"), &node, false).await;
        for client in [&alice, &bob] {
            client
                .events
                .wait_for_count("the DHT to be ready", 1, entered_the_dht)
                .await;
            client
                .events
                .wait_for_count("a relay reservation", 1, made_a_reservation)
                .await;
        }

        // The node goes away and comes back on the same address with the same identity, as it
        // does after a restart on its server.
        let address = node.address.clone();
        node.stop.send(()).unwrap();
        // Both links are gone: the relayed address expires with the connection to the node.
        let lost = |event: &NetworkEvent| {
            matches!(
                event,
                NetworkEvent::NetworkStatus(NetworkStatus {
                    dht_ready: false,
                    relay_reserved: false,
                    ..
                })
            )
            .then_some(())
        };
        alice
            .events
            .wait_for("the loss of the node to be noticed", lost)
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _node = start_node(&node_dir, identity, address).await;

        // Every client is inside the DHT again and relayed for again, all on its own.
        for client in [&alice, &bob] {
            client
                .events
                .wait_for_count("the DHT to be entered a second time", 2, entered_the_dht)
                .await;
            client
                .events
                .wait_for_count("a second relay reservation", 2, made_a_reservation)
                .await;
        }
        // The reported state follows: after a reconnect the reservation comes later than the
        // DHT, and the status must not stay at "reachable directly".
        for client in [&alice, &bob] {
            client
                .events
                .wait_for_count(
                    "the fully restored network state to be reported",
                    2,
                    |event| {
                        matches!(
                            event,
                            NetworkEvent::NetworkStatus(NetworkStatus {
                                dht_ready: true,
                                relay_reserved: true,
                                ..
                            })
                        )
                    },
                )
                .await;
        }

        let (alice_id, bob_id) = (alice.peer_id, bob.peer_id);
        bob.command_tx
            .send(NetworkCommand::SendMessage {
                peer_id: alice_id,
                message: "still there?".to_string(),
            })
            .await
            .unwrap();
        let received = alice
            .events
            .wait_for(
                "the message from Bob after the restart",
                |event| match event {
                    NetworkEvent::MessageReceived {
                        peer_id, message, ..
                    } if *peer_id == bob_id => Some(message.clone()),
                    _ => None,
                },
            )
            .await;
        assert_eq!(received, "still there?");
    }

    /// Waits until the node accepted the client's relay reservation and returns the relayed
    /// address it is reachable at.
    async fn await_relay_reservation(client: &TestClient) -> Multiaddr {
        client
            .events
            .wait_for("the node to accept the relay reservation", |event| {
                matches!(event, NetworkEvent::RelayReserved { renewed: false, .. }).then_some(())
            })
            .await;
        client
            .events
            .wait_for("its own relayed address", |event| match event {
                NetworkEvent::ListenAddrAdded { address: reported }
                    if reported.contains("p2p-circuit") =>
                {
                    Some(reported.parse().expect("a valid multiaddr"))
                }
                _ => None,
            })
            .await
    }

    fn relayed_connection_with(peer: PeerId) -> impl Fn(&NetworkEvent) -> Option<()> {
        move |event| {
            matches!(event, NetworkEvent::PeerConnectedViaRelay { peer_id } if *peer_id == peer)
                .then_some(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_client_joins_the_dht_through_the_node() {
        let dir = tempfile::tempdir().unwrap();
        let node = start_fresh_node(&dir.path().join("node")).await;
        let client = start_client(&dir.path().join("client"), &node, true).await;

        client
            .events
            .wait_for("the DHT to be ready", |event| {
                matches!(event, NetworkEvent::DhtReady).then_some(())
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_client_reaches_another_client_through_the_relay() {
        let dir = tempfile::tempdir().unwrap();
        let node = start_fresh_node(&dir.path().join("node")).await;
        let alice = start_client(&dir.path().join("alice"), &node, true).await;
        let bob = start_client(&dir.path().join("bob"), &node, true).await;

        // The node relays for both; each client learns the address it is reachable at.
        let bob_address = await_relay_reservation(&bob).await;
        await_relay_reservation(&alice).await;

        // Alice reaches Bob on nothing but its relayed address.
        alice
            .command_tx
            .send(NetworkCommand::Dial {
                address: bob_address,
            })
            .await
            .unwrap();

        let (alice_id, bob_id) = (alice.peer_id, bob.peer_id);
        alice
            .events
            .wait_for(
                "a relayed connection to Bob",
                relayed_connection_with(bob_id),
            )
            .await;
        bob.events
            .wait_for(
                "a relayed connection to Alice",
                relayed_connection_with(alice_id),
            )
            .await;

        // Messages travel over that relayed connection.
        alice
            .events
            .wait_for("the key exchange with Bob to complete", |event| {
                matches!(event, NetworkEvent::PeerConnected { peer_id } if *peer_id == bob_id)
                    .then_some(())
            })
            .await;
        alice
            .command_tx
            .send(NetworkCommand::SendMessage {
                peer_id: bob_id,
                message: "through the relay".to_string(),
            })
            .await
            .unwrap();

        let received = bob
            .events
            .wait_for("the message from Alice", |event| match event {
                NetworkEvent::MessageReceived {
                    peer_id, message, ..
                } if *peer_id == alice_id => Some(message.clone()),
                _ => None,
            })
            .await;
        assert_eq!(received, "through the relay");
        alice
            .events
            .wait_for("the delivery confirmation from Bob", |event| {
                matches!(event, NetworkEvent::MessageDelivered { peer_id, .. } if *peer_id == bob_id)
                    .then_some(())
            })
            .await;
    }
}

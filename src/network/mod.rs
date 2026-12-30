pub mod addresses;
pub mod behaviour;
pub mod bootstrap;
pub mod kad_store;
pub mod mailbox;
pub mod transport;

use anyhow::{Context, Result, ensure};
use futures::StreamExt;
use libp2p::kad;
use libp2p::multiaddr::Protocol;
use libp2p::request_response::{self, OutboundRequestId, ResponseChannel};
use libp2p::swarm::SwarmEvent;
use libp2p::swarm::dial_opts::DialOpts;
use libp2p::swarm::dial_opts::PeerCondition;
use libp2p::{Multiaddr, PeerId, Swarm, autonat, dcutr, gossipsub, identify, relay};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

use crate::crypto::MessageEncryption;
use crate::identity::Identity;
use crate::protocol::{FILE_CHUNK_SIZE, MAX_FILE_SIZE, MAX_MESSAGE_LEN, Message};
use crate::storage::{FileTransfer, Storage, StoredMessage};

pub use crate::storage::status;

/// Name of this application's own Kademlia protocol. It keeps the DHT separate from the
/// public IPFS network: only peers running this application are part of it.
pub const KAD_PROTOCOL_NAME: &str = "/videocalls/kad/1.0.0";

/// How this application names itself to other peers (libp2p `Identify`).
pub const PROTOCOL_VERSION: &str = "/videocalls/1.0.0";

/// Peers may offer files unprompted, so the total size accepted at once is capped.
const MAX_INCOMING_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum NetworkCommand {
    SendMessage {
        peer_id: PeerId,
        message: String,
    },
    /// The conversation with `peer_id` was opened: tell the peer its messages have been read.
    MarkRead {
        peer_id: PeerId,
    },
    SendFile {
        peer_id: PeerId,
        file_path: PathBuf,
        caption: String,
    },
    SendCallSignal {
        peer_id: PeerId,
        call_id: String,
        signal_json: String,
    },
    Dial {
        address: Multiaddr,
    },
    GetPeers,
    SubscribeChannel {
        topic: String,
    },
    UnsubscribeChannel {
        topic: String,
    },
    PublishToChannel {
        topic: String,
        message: String,
    },
    ListChannels,
    Bootstrap,
    FindPeer {
        peer_id: PeerId,
    },
    GetDhtStats,
    Shutdown,
}

#[derive(Debug, Clone, Serialize)]
pub struct MailboxMessage {
    pub id: String,
    pub content: String,
    pub timestamp: i64,
}

/// Emitted to the frontend as-is: field names are the payload the UI listens for.
/// The `type` tag names the event inside its own payload.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NetworkEvent {
    PeerDiscovered {
        peer_id: PeerId,
        address: String,
    },
    PeerConnected {
        peer_id: PeerId,
    },
    PeerDisconnected {
        peer_id: PeerId,
    },
    MessageReceived {
        peer_id: PeerId,
        message_id: String,
        message: String,
    },
    ChannelMessage {
        topic: String,
        peer_id: PeerId,
        message: String,
    },
    ListenAddrAdded {
        address: String,
    },
    MessageDelivered {
        peer_id: PeerId,
        message_id: String,
    },
    FileReceived {
        peer_id: PeerId,
        transfer_id: String,
        message_id: String,
        file_name: String,
        file_path: String,
        size: u64,
        mime_type: Option<String>,
        caption: String,
    },
    FileTransferProgress {
        peer_id: PeerId,
        transfer_id: String,
        chunks_done: u32,
        total_chunks: u32,
    },
    FileTransferFailed {
        peer_id: PeerId,
        transfer_id: String,
        reason: String,
    },
    FileTransferCompleted {
        peer_id: PeerId,
        transfer_id: String,
    },
    CallSignalReceived {
        peer_id: PeerId,
        call_id: String,
        signal_json: String,
    },
    MailboxPublished {
        peer_id: PeerId,
        message_ids: Vec<String>,
    },
    MailboxMessagesReceived {
        peer_id: PeerId,
        messages: Vec<MailboxMessage>,
    },
    MailboxDeliveryConfirmed {
        peer_id: PeerId,
        message_ids: Vec<String>,
    },
    /// The peer opened the conversation: these messages of ours have been read.
    MessagesRead {
        peer_id: PeerId,
        message_ids: Vec<String>,
    },
    /// The bootstrap through the configured nodes finished: the DHT can be used.
    DhtReady,
    /// A relay accepted to keep a connection open for us, so peers can reach us through it.
    /// Renewals of that reservation are reported with `renewed`.
    RelayReserved {
        relay_peer_id: PeerId,
        renewed: bool,
    },
    /// A connection to the peer goes through a relay rather than directly.
    PeerConnectedViaRelay {
        peer_id: PeerId,
    },
    /// The DHT named addresses for the peer, which is being dialled.
    PeerAddressFound {
        peer_id: PeerId,
        addresses: Vec<String>,
    },
    /// The DHT has no addresses for the peer: it was not online lately, or never announced.
    PeerAddressNotFound {
        peer_id: PeerId,
    },
    /// The state of the link to the rest of the network changed; see [`NetworkStatus`].
    NetworkStatus(NetworkStatus),
}

/// How this client is attached to the network, for showing it to the user.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct NetworkStatus {
    /// A bootstrap node is configured: peers outside the local network can be reached.
    pub has_bootstrap_nodes: bool,
    /// The DHT is entered: peers can be looked up and mail can be left.
    pub dht_ready: bool,
    /// A relay lets other peers reach this client.
    pub relay_reserved: bool,
}

impl NetworkEvent {
    /// Event name the frontend subscribes to. It is the variant name in kebab-case.
    pub fn name(&self) -> &'static str {
        match self {
            NetworkEvent::PeerDiscovered { .. } => "peer-discovered",
            NetworkEvent::PeerConnected { .. } => "peer-connected",
            NetworkEvent::PeerDisconnected { .. } => "peer-disconnected",
            NetworkEvent::MessageReceived { .. } => "message-received",
            NetworkEvent::ChannelMessage { .. } => "channel-message",
            NetworkEvent::ListenAddrAdded { .. } => "listen-addr-added",
            NetworkEvent::MessageDelivered { .. } => "message-delivered",
            NetworkEvent::FileReceived { .. } => "file-received",
            NetworkEvent::FileTransferProgress { .. } => "file-transfer-progress",
            NetworkEvent::FileTransferFailed { .. } => "file-transfer-failed",
            NetworkEvent::FileTransferCompleted { .. } => "file-transfer-completed",
            NetworkEvent::CallSignalReceived { .. } => "call-signal",
            NetworkEvent::MailboxPublished { .. } => "mailbox-published",
            NetworkEvent::MailboxMessagesReceived { .. } => "mailbox-messages-received",
            NetworkEvent::MailboxDeliveryConfirmed { .. } => "mailbox-delivery-confirmed",
            NetworkEvent::MessagesRead { .. } => "messages-read",
            NetworkEvent::DhtReady => "dht-ready",
            NetworkEvent::RelayReserved { .. } => "relay-reserved",
            NetworkEvent::PeerConnectedViaRelay { .. } => "peer-connected-via-relay",
            NetworkEvent::PeerAddressFound { .. } => "peer-address-found",
            NetworkEvent::PeerAddressNotFound { .. } => "peer-address-not-found",
            NetworkEvent::NetworkStatus(_) => "network-status",
        }
    }
}

/// Where the network keeps its files, and which nodes it bootstraps from.
pub struct NetworkConfig {
    pub kad_store_dir: PathBuf,
    pub downloads_dir: PathBuf,
    pub bootstrap_nodes: Vec<bootstrap::BootstrapNode>,
    /// Find and connect to peers in the local network over mDNS.
    pub lan_discovery: bool,
}

impl NetworkConfig {
    /// Files under `paths`; bootstrap nodes from [`bootstrap::ENV_VAR`], else the built-in ones.
    /// A bootstrap address that does not parse is a configuration error and is logged: the
    /// app still starts, within the LAN.
    pub fn new(paths: &crate::paths::Paths) -> Self {
        let bootstrap_nodes = bootstrap::from_env_or_default().unwrap_or_else(|e| {
            warn!("Ignoring the bootstrap configuration: {e}");
            Vec::new()
        });
        Self {
            kad_store_dir: paths.kad_store_dir(),
            downloads_dir: paths.downloads_dir(),
            bootstrap_nodes,
            lan_discovery: true,
        }
    }
}

/// What we are waiting for on an outbound request.
#[derive(Debug, Clone)]
enum PendingRequest {
    KeyExchange,
    Message {
        peer_id: PeerId,
        message_id: String,
    },
    FileOffer {
        transfer_id: String,
    },
    /// A chunk, or `FileComplete` once every chunk is acknowledged.
    FileChunk {
        transfer_id: String,
    },
    MailboxAck,
    /// Carries the ids it announced, so that its confirmation clears exactly those.
    ReadReceipt {
        peer_id: PeerId,
        message_ids: Vec<String>,
    },
}

/// A file we are sending: split and encrypted up front, one chunk in flight at a time.
struct OutgoingFile {
    peer_id: PeerId,
    message_id: String,
    file_name: String,
    mime_type: Option<String>,
    caption: String,
    chunks: Vec<Vec<u8>>,
    /// Index of the chunk to send next; equals `chunks.len()` once all are acknowledged.
    next: usize,
}

impl OutgoingFile {
    fn file_size(&self) -> u64 {
        // A chunk on the wire is `nonce (12) || plaintext || tag (16)`.
        self.chunks
            .iter()
            .map(|chunk| chunk.len() as u64 - 12 - 16)
            .sum()
    }

    fn offer(&self, transfer_id: &str) -> Message {
        let file_size = self.file_size();
        Message::FileOffer {
            transfer_id: transfer_id.to_string(),
            file_name: self.file_name.clone(),
            file_size,
            total_chunks: Message::chunk_count(file_size),
            mime_type: self.mime_type.clone(),
            caption: self.caption.clone(),
            message_id: self.message_id.clone(),
        }
    }
}

/// A file we are receiving.
struct IncomingFile {
    peer_id: PeerId,
    transfer: FileTransfer,
    chunks: HashMap<u32, Vec<u8>>,
}

pub struct P2PNetwork {
    swarm: Swarm<behaviour::MyBehaviour>,
    command_rx: mpsc::Receiver<NetworkCommand>,
    command_tx: mpsc::Sender<NetworkCommand>,
    event_tx: broadcast::Sender<NetworkEvent>,
    encryption: MessageEncryption,
    storage: Arc<Storage>,
    local_peer_id: PeerId,
    /// Connected peers that completed a key exchange, i.e. that run our protocol.
    ready_peers: HashSet<PeerId>,
    /// Set once the bootstrap through the configured nodes has completed.
    dht_ready: bool,
    /// The nodes the DHT is entered through, and whether that was started.
    bootstrap_nodes: Vec<bootstrap::BootstrapNode>,
    bootstrap_started: bool,
    pending_requests: HashMap<OutboundRequestId, PendingRequest>,
    outgoing_files: HashMap<String, OutgoingFile>,
    incoming_files: HashMap<String, IncomingFile>,
    pending_mailbox_gets: HashMap<kad::QueryId, PeerId>,
    /// Mailbox puts in flight, with the message ids each record carries.
    pending_mailbox_puts: HashMap<kad::QueryId, (PeerId, Vec<String>)>,
    /// Address lookups in flight, one per peer at a time.
    peer_lookups: HashMap<kad::QueryId, PeerId>,
    /// When the DHT was last told where to reach this client.
    addresses_published_at: Option<std::time::Instant>,
    /// Whether to connect to peers discovered in the local network.
    lan_discovery: bool,
    /// The listeners on relayed addresses, one per relay.
    relay_listeners: HashMap<PeerId, libp2p::core::transport::ListenerId>,
    /// Since when a node is connected without relaying for us, while nothing is pending.
    reservation_pending_since: Option<std::time::Instant>,
    /// The latest [`NetworkStatus`], readable while the network runs.
    status: Arc<std::sync::Mutex<NetworkStatus>>,
    downloads_dir: PathBuf,
    mailbox_check_timer: tokio::time::Interval,
    node_link_timer: tokio::time::Interval,
}

/// How often a lost connection to a node or a lost relay reservation is retried.
const NODE_LINK_RETRY: std::time::Duration = std::time::Duration::from_secs(5);
/// How long a relay has to answer a reservation before it is asked again.
const RESERVATION_GRACE: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether the address goes through a relay: `<relay>/p2p-circuit/...`.
fn is_relayed(address: &Multiaddr) -> bool {
    address
        .iter()
        .any(|part| matches!(part, Protocol::P2pCircuit))
}

impl P2PNetwork {
    pub fn new(identity: &Identity, storage: Arc<Storage>, config: NetworkConfig) -> Result<Self> {
        let keypair = identity.keypair().clone();
        let peer_id = *identity.peer_id();

        let (transport, relay_client) = transport::build_transport(&keypair)?;
        let mut behaviour =
            behaviour::MyBehaviour::new(peer_id, &keypair, config.kad_store_dir, relay_client)?;

        for node in &config.bootstrap_nodes {
            info!(
                "Adding bootstrap node: {} at {}",
                node.peer_id, node.address
            );
            behaviour.add_bootstrap_peer(node.peer_id, node.address.clone());
        }
        // The DHT bootstrap is not started here, see `start_bootstrap`.
        let bootstrap_nodes = config.bootstrap_nodes.clone();

        let mut swarm = Swarm::new(
            transport,
            behaviour,
            peer_id,
            libp2p::swarm::Config::with_tokio_executor()
                .with_idle_connection_timeout(std::time::Duration::from_secs(3600))
                .with_max_negotiating_inbound_streams(128),
        );

        // The bootstrap nodes are also the relays. Listening on a relayed address asks the relay to
        // keep a connection open for us, and keeps that reservation renewed: this is what makes a
        // client reachable from outside its own network.
        let mut relays = HashSet::new();
        let mut relay_listeners = HashMap::new();
        for node in &config.bootstrap_nodes {
            if relays.insert(node.peer_id) {
                match swarm.listen_on(transport::relayed_address(node, peer_id)) {
                    Ok(listener) => {
                        relay_listeners.insert(node.peer_id, listener);
                    }
                    Err(e) => warn!("Failed to use {} as a relay: {e:#}", node.peer_id),
                }
            }
        }
        let status = Arc::new(std::sync::Mutex::new(NetworkStatus {
            has_bootstrap_nodes: !config.bootstrap_nodes.is_empty(),
            dht_ready: false,
            relay_reserved: false,
        }));

        // Peers whose key we learned earlier can be decrypted straight away, without a live key exchange.
        let mut encryption = MessageEncryption::new(peer_id, identity.x25519_secret().copied());
        for (peer, public_key) in storage.peer_keys()? {
            if let Err(e) = encryption.add_peer(peer, &public_key) {
                warn!("Dropping stored key of {peer}: {e:#}");
            }
        }

        let (command_tx, command_rx) = mpsc::channel(100);
        let (event_tx, _) = broadcast::channel(100);

        Ok(Self {
            swarm,
            command_rx,
            command_tx,
            event_tx,
            encryption,
            storage,
            local_peer_id: peer_id,
            ready_peers: HashSet::new(),
            dht_ready: false,
            bootstrap_nodes,
            bootstrap_started: false,
            pending_requests: HashMap::new(),
            outgoing_files: HashMap::new(),
            incoming_files: HashMap::new(),
            pending_mailbox_gets: HashMap::new(),
            pending_mailbox_puts: HashMap::new(),
            peer_lookups: HashMap::new(),
            addresses_published_at: None,
            lan_discovery: config.lan_discovery,
            relay_listeners,
            reservation_pending_since: None,
            status,
            downloads_dir: config.downloads_dir,
            mailbox_check_timer: tokio::time::interval(std::time::Duration::from_secs(
                mailbox::MAILBOX_CHECK_INTERVAL_SECS,
            )),
            // The first tick comes late: at startup the relay reservation dials the node
            // first, and a second dial of the node while that one is pending loses it.
            node_link_timer: tokio::time::interval_at(
                tokio::time::Instant::now() + NODE_LINK_RETRY,
                NODE_LINK_RETRY,
            ),
        })
    }

    /// The latest [`NetworkStatus`], updated while the network runs.
    pub fn network_status(&self) -> Arc<std::sync::Mutex<NetworkStatus>> {
        Arc::clone(&self.status)
    }

    pub fn command_sender(&self) -> mpsc::Sender<NetworkCommand> {
        self.command_tx.clone()
    }

    pub fn event_receiver(&self) -> broadcast::Receiver<NetworkEvent> {
        self.event_tx.subscribe()
    }

    pub fn listen(&mut self, addr: &str) -> Result<()> {
        self.swarm.listen_on(addr.parse()?)?;
        Ok(())
    }

    pub async fn run(&mut self) -> Result<()> {
        info!("🌐 Network started");

        loop {
            tokio::select! {
                // All senders gone: nothing can command the network any more.
                command = self.command_rx.recv() => match command {
                    Some(NetworkCommand::Shutdown) | None => break,
                    Some(command) => self.handle_command(command).await,
                },
                event = self.swarm.select_next_some() => self.handle_swarm_event(event).await,
                _ = self.mailbox_check_timer.tick() => {
                    self.check_mailbox();
                    self.republish_addresses();
                }
                _ = self.node_link_timer.tick() => self.maintain_node_links(),
            }
        }

        // sled flushes on its own every half second: make the last writes durable before exiting.
        let _ = self.swarm.behaviour_mut().kademlia.store_mut().flush();
        if let Err(e) = self.storage.flush() {
            warn!("Failed to flush storage on shutdown: {e:#}");
        }

        info!("🛑 Network stopped");
        Ok(())
    }

    fn emit(&self, event: NetworkEvent) {
        let _ = self.event_tx.send(event);
    }

    fn send_request(&mut self, peer: &PeerId, message: Message, pending: PendingRequest) {
        let request_id = self
            .swarm
            .behaviour_mut()
            .request_response
            .send_request(peer, message);
        self.pending_requests.insert(request_id, pending);
    }

    fn reply(&mut self, channel: ResponseChannel<Message>, message: Message) {
        let _ = self
            .swarm
            .behaviour_mut()
            .request_response
            .send_response(channel, message);
    }

    async fn handle_command(&mut self, command: NetworkCommand) {
        match command {
            NetworkCommand::SendMessage { peer_id, message } => {
                if message.trim().is_empty() || message.len() > MAX_MESSAGE_LEN {
                    warn!(
                        "Not sending message to {peer_id}: empty or longer than {MAX_MESSAGE_LEN} bytes"
                    );
                    return;
                }
                let message_id = new_message_id();
                let stored = StoredMessage {
                    id: message_id.clone(),
                    chat_id: peer_id.to_string(),
                    sender: self.local_peer_id.to_string(),
                    content: message.clone(),
                    timestamp: now(),
                    is_outgoing: true,
                    delivery_status: status::QUEUED.to_string(),
                    file_transfer_id: None,
                };
                if let Err(e) = self.storage.save_message(&stored) {
                    warn!("Failed to save message: {e:#}");
                }
                // A message stays queued until the peer confirms it; an unconfirmed one is sent again.
                // The queue key orders by time as finely as the clock allows.
                let queued_at = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
                if let Err(e) = self.storage.save_pending_message(
                    &peer_id.to_string(),
                    queued_at,
                    &message,
                    &message_id,
                ) {
                    warn!("Failed to queue message: {e:#}");
                }
                info!("📤 Message {message_id} for {peer_id} queued");

                if self.swarm.is_connected(&peer_id) {
                    self.deliver_pending_messages(&peer_id);
                } else {
                    self.publish_mailbox(&peer_id);
                    // The peer may be online without being connected to us yet.
                    self.find_peer(&peer_id);
                }
            }

            NetworkCommand::MarkRead { peer_id } => self.send_read_receipt(&peer_id),

            NetworkCommand::SendFile {
                peer_id,
                file_path,
                caption,
            } => self.send_file(peer_id, file_path, caption).await,

            NetworkCommand::SendCallSignal {
                peer_id,
                call_id,
                signal_json,
            } => {
                // Not tracked: a lost signal is not retried, the call UI handles that.
                self.swarm.behaviour_mut().request_response.send_request(
                    &peer_id,
                    Message::CallSignal {
                        call_id,
                        signal_json,
                    },
                );
            }

            NetworkCommand::Dial { address } => {
                info!("📞 Dialing {address}");
                if let Err(e) = self.swarm.dial(address) {
                    warn!("❌ Failed to dial: {e:#}");
                }
            }

            NetworkCommand::GetPeers => {
                info!(
                    "👥 Connected peers: {:?}",
                    self.swarm.connected_peers().collect::<Vec<_>>()
                );
            }

            NetworkCommand::SubscribeChannel { topic } => {
                info!("Subscribing to channel: {topic}");
                if let Err(e) = self.swarm.behaviour_mut().subscribe(&topic) {
                    warn!("Failed to subscribe: {e:#}");
                }
            }

            NetworkCommand::UnsubscribeChannel { topic } => {
                info!("Unsubscribing from channel: {topic}");
                if let Err(e) = self.swarm.behaviour_mut().unsubscribe(&topic) {
                    warn!("Failed to unsubscribe: {e:#}");
                }
            }

            NetworkCommand::PublishToChannel { topic, message } => {
                // Channels are public broadcasts rather than private chat, but their text still
                // does not belong in the log.
                info!("Publishing to channel {topic}");
                if let Err(e) = self
                    .swarm
                    .behaviour_mut()
                    .publish(&topic, message.into_bytes())
                {
                    warn!("Failed to publish: {e:#}");
                }
            }

            NetworkCommand::ListChannels => {
                info!(
                    "Subscribed channels: {:?}",
                    self.swarm.behaviour().subscriptions()
                );
            }

            NetworkCommand::Bootstrap => match self.swarm.behaviour_mut().bootstrap() {
                Ok(query_id) => info!("Bootstrap query started: {query_id:?}"),
                Err(e) => warn!("❌ Bootstrap failed: {e:#}"),
            },

            NetworkCommand::FindPeer { peer_id } => self.find_peer(&peer_id),

            NetworkCommand::GetDhtStats => {
                let mut kad_peers = Vec::new();
                for bucket in self.swarm.behaviour_mut().kademlia.kbuckets() {
                    for entry in bucket.iter() {
                        kad_peers.push(*entry.node.key.preimage());
                    }
                }
                info!(
                    "📊 DHT routing table: {} peers, {} connected",
                    kad_peers.len(),
                    self.swarm.connected_peers().count()
                );
                for peer in kad_peers.iter().take(10) {
                    info!("    - {peer}");
                }
            }

            NetworkCommand::Shutdown => {}
        }
    }

    // ── Text messages ─────────────────────────────────────────────────────────

    /// Sends the oldest message queued for `peer`, unless one is already on its way to it.
    /// One message in flight per peer: requests travel on separate streams, so only this keeps
    /// them arriving in the order they were written.
    fn deliver_pending_messages(&mut self, peer: &PeerId) {
        if !self.swarm.is_connected(peer) || !self.encryption.has_peer(peer) {
            return;
        }
        let in_flight = self.pending_requests.values().any(
            |pending| matches!(pending, PendingRequest::Message { peer_id, .. } if peer_id == peer),
        );
        if in_flight {
            return;
        }
        let next = self
            .storage
            .get_pending_messages(&peer.to_string())
            .ok()
            .and_then(|queued| queued.into_iter().next());
        let Some((message_id, content)) = next else {
            return;
        };
        let ciphertext =
            match self
                .encryption
                .encrypt(peer, content.as_bytes(), message_id.as_bytes())
            {
                Ok(ciphertext) => ciphertext,
                Err(e) => {
                    warn!("Not sending message {message_id} to {peer}: {e:#}");
                    return;
                }
            };
        info!("📤 Sending message {message_id} to {peer}");
        self.send_request(
            peer,
            Message::EncryptedText {
                message_id: message_id.clone(),
                ciphertext,
                timestamp: now(),
            },
            PendingRequest::Message {
                peer_id: *peer,
                message_id,
            },
        );
    }

    /// Stores and shows an incoming message. Returns `None` when it could not be accepted:
    /// no reply is sent, so the sender keeps the message queued.
    fn on_text(
        &mut self,
        peer: PeerId,
        message_id: &str,
        ciphertext: &[u8],
        timestamp: i64,
    ) -> Option<Message> {
        // The sender retries whatever is unconfirmed, so a message is stored and shown only once.
        if self.storage.message_exists(message_id).unwrap_or(false) {
            debug!("Message {message_id} from {peer} is already stored");
            return Some(Message::Pong);
        }
        let plaintext = match self
            .encryption
            .decrypt(&peer, ciphertext, message_id.as_bytes())
        {
            Ok(plaintext) => plaintext,
            Err(e) => {
                warn!("🔒 Cannot decrypt message {message_id} from {peer}: {e:#}");
                return None;
            }
        };
        let content = String::from_utf8_lossy(&plaintext).to_string();
        let message = StoredMessage {
            id: message_id.to_string(),
            chat_id: peer.to_string(),
            sender: peer.to_string(),
            content: content.clone(),
            timestamp,
            is_outgoing: false,
            delivery_status: status::DELIVERED.to_string(),
            file_transfer_id: None,
        };
        if let Err(e) = self.storage.save_message(&message) {
            warn!("Failed to save incoming message {message_id}: {e:#}");
            return None;
        }
        self.emit(NetworkEvent::MessageReceived {
            peer_id: peer,
            message_id: message_id.to_string(),
            message: content,
        });
        Some(Message::Pong)
    }

    /// The peer stored our message: it leaves the queue for good.
    fn on_text_confirmed(&mut self, peer: PeerId, message_id: String) {
        let chat_id = peer.to_string();
        if let Err(e) = self.storage.delete_pending_message(&chat_id, &message_id) {
            warn!("Failed to drop delivered message {message_id}: {e:#}");
        }
        if let Err(e) = self
            .storage
            .update_message_status(&message_id, status::DELIVERED)
        {
            warn!("Failed to update status of message {message_id}: {e:#}");
        }
        // The DHT copy is left to expire; the recipient ignores what it already has.
        if let Err(e) = self.storage.remove_outbox_message(&chat_id, &message_id) {
            warn!("Failed to update outbox for {peer}: {e:#}");
        }
        self.emit(NetworkEvent::MessageDelivered {
            peer_id: peer,
            message_id,
        });
        // The lane to this peer is free again: the next queued message follows.
        self.deliver_pending_messages(&peer);
    }

    // ── Key exchange ──────────────────────────────────────────────────────────

    /// Learns the peer's key and remembers the peer as one that speaks our protocol.
    fn establish_keys(&mut self, peer: PeerId, public_key: &[u8]) -> Option<()> {
        let Ok(key) = <[u8; 32]>::try_from(public_key) else {
            warn!("🔑 {peer} sent a public key of {} bytes", public_key.len());
            return None;
        };
        if let Err(e) = self.encryption.add_peer(peer, &key) {
            warn!("🔑 Rejected key exchange with {peer}: {e:#}");
            return None;
        }
        if let Err(e) = self.storage.save_peer_key(&peer, &key) {
            warn!("Failed to store the key of peer {peer}: {e:#}");
        }
        if let Err(e) = self.storage.save_seen_peer(&peer, now()) {
            warn!("Failed to remember peer {peer}: {e:#}");
        }
        debug!("🔑 Keys established with {peer}");
        // Announced once per connection, and only now that it is stored as a contact: the UI
        // reloads its contact and conversation lists on this event.
        if self.ready_peers.insert(peer) {
            self.emit(NetworkEvent::PeerConnected { peer_id: peer });
        }
        Some(())
    }

    /// The peer answered our key exchange and can decrypt now: everything that waited for it goes out.
    async fn on_key_exchange_response(&mut self, peer: PeerId, public_key: &[u8]) {
        if self.establish_keys(peer, public_key).is_none() {
            return;
        }
        self.deliver_pending_messages(&peer);
        self.send_pending_mailbox_acks(&peer);
        self.send_read_receipt(&peer);
        self.fetch_mailbox(&peer);
        self.send_pending_files(&peer).await;
    }

    fn send_pending_mailbox_acks(&mut self, peer: &PeerId) {
        let chat_id = peer.to_string();
        let acks = match self.storage.get_pending_mailbox_acks(&chat_id) {
            Ok(acks) => acks,
            Err(e) => {
                warn!("Failed to read pending mailbox ACKs: {e:#}");
                return;
            }
        };
        if acks.is_empty() {
            return;
        }
        info!(
            "📬 Acknowledging {} mailbox message(s) to {peer}",
            acks.len()
        );
        self.send_request(
            peer,
            Message::MailboxAck { message_ids: acks },
            PendingRequest::MailboxAck,
        );
    }

    /// Tells `peer` which of its messages we have read. The ids are kept until the peer
    /// confirms, so an unreachable peer gets the receipt later instead of never.
    fn send_read_receipt(&mut self, peer: &PeerId) {
        let chat_id = peer.to_string();
        let mut ids = match self.storage.get_pending_read_receipts(&chat_id) {
            Ok(ids) => ids,
            Err(e) => {
                warn!("Failed to read pending read receipts: {e:#}");
                return;
            }
        };
        match self.storage.unread_incoming(&chat_id) {
            Ok(unread) => ids.extend(unread),
            Err(e) => warn!("Failed to list unread messages of {peer}: {e:#}"),
        }
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return;
        }
        for message_id in &ids {
            if let Err(e) = self.storage.update_message_status(message_id, status::READ) {
                warn!("Failed to update status of message {message_id}: {e:#}");
            }
        }
        if let Err(e) = self
            .storage
            .save_pending_read_receipt(&chat_id, ids.clone())
        {
            warn!("Failed to keep the read receipt for {peer}: {e:#}");
        }
        // One receipt in flight per peer: its confirmation sends whatever was added meanwhile.
        let in_flight = self
            .pending_requests
            .values()
            .any(|pending| matches!(pending, PendingRequest::ReadReceipt { peer_id, .. } if *peer_id == *peer));
        if !in_flight && self.swarm.is_connected(peer) && self.encryption.has_peer(peer) {
            info!("👁 Telling {peer} that {} message(s) were read", ids.len());
            self.send_request(
                peer,
                Message::ReadReceipt {
                    message_ids: ids.clone(),
                },
                PendingRequest::ReadReceipt {
                    peer_id: *peer,
                    message_ids: ids,
                },
            );
        }
    }

    /// The peer read our messages.
    fn on_read_receipt(&mut self, peer: PeerId, message_ids: Vec<String>) {
        for message_id in &message_ids {
            if let Err(e) = self.storage.update_message_status(message_id, status::READ) {
                warn!("Failed to update status of message {message_id}: {e:#}");
            }
        }
        self.emit(NetworkEvent::MessagesRead {
            peer_id: peer,
            message_ids,
        });
    }

    /// The recipient read our mail: those messages are delivered.
    fn on_mailbox_ack(&mut self, peer: PeerId, message_ids: Vec<String>) {
        for message_id in &message_ids {
            if let Err(e) = self
                .storage
                .update_message_status(message_id, status::DELIVERED)
            {
                warn!("Failed to update status of message {message_id}: {e:#}");
            }
        }
        if let Err(e) = self.storage.delete_outbox_record(&peer.to_string()) {
            warn!("Failed to drop outbox of {peer}: {e:#}");
        }
        self.emit(NetworkEvent::MailboxDeliveryConfirmed {
            peer_id: peer,
            message_ids,
        });
    }

    // ── DHT mailbox ───────────────────────────────────────────────────────────

    // ── Addresses in the DHT ──────────────────────────────────────────────────

    /// Tells the DHT where this client is reached: its relayed addresses and, when a public
    /// address is confirmed, that one too. Local network addresses are not published.
    fn publish_addresses(&mut self) {
        let addresses: Vec<Multiaddr> = self.swarm.external_addresses().cloned().collect();
        if addresses.is_empty() {
            return;
        }
        let local = self.local_peer_id;
        let record = addresses::record(&local, &addresses, std::time::Instant::now());
        self.addresses_published_at = Some(std::time::Instant::now());
        match self
            .swarm
            .behaviour_mut()
            .kademlia
            .put_record(record, kad::Quorum::One)
        {
            Ok(_) => info!("📡 Publishing {} address(es) to the DHT", addresses.len()),
            Err(e) => debug!("Failed to publish the addresses: {e:?}"),
        }
    }

    /// Tells the DHT the addresses again when the last announcement is an hour old: nodes
    /// that were offline back then do not have the record yet.
    fn republish_addresses(&mut self) {
        let due = self
            .addresses_published_at
            .is_none_or(|at| at.elapsed() >= addresses::REPUBLISH_INTERVAL);
        if self.dht_ready && due {
            self.publish_addresses();
        }
    }

    /// Stores the state of the link to the network and reports it when it changed.
    fn refresh_status(&mut self) {
        let status = NetworkStatus {
            has_bootstrap_nodes: !self.bootstrap_nodes.is_empty(),
            dht_ready: self.dht_ready,
            relay_reserved: self.swarm.external_addresses().any(is_relayed),
        };
        let mut current = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != status {
            *current = status;
            drop(current);
            self.emit(NetworkEvent::NetworkStatus(status));
        }
    }

    fn is_node(&self, peer: &PeerId) -> bool {
        self.bootstrap_nodes
            .iter()
            .any(|node| node.peer_id == *peer)
    }

    fn connected_to_a_node(&self) -> bool {
        self.bootstrap_nodes
            .iter()
            .any(|node| self.swarm.is_connected(&node.peer_id))
    }

    /// Whether a relay lets other peers reach this client through `relay`.
    fn is_reserved_through(&self, relay: &PeerId) -> bool {
        self.swarm.external_addresses().any(|address| {
            is_relayed(address)
                && address
                    .iter()
                    .any(|part| matches!(part, Protocol::P2p(id) if id == *relay))
        })
    }

    /// Restores the link to every node: the connection to it and, through it, the relay
    /// reservation. Runs when a link is lost to be and periodically while one stays broken.
    fn maintain_node_links(&mut self) {
        let now = std::time::Instant::now();
        let nodes = self.bootstrap_nodes.clone();
        let mut unreserved = false;
        for node in &nodes {
            if !self.swarm.is_connected(&node.peer_id) {
                let opts = DialOpts::peer_id(node.peer_id)
                    .addresses(vec![node.address.clone()])
                    .condition(PeerCondition::Disconnected)
                    .build();
                if let Err(e) = self.swarm.dial(opts) {
                    debug!("Failed to dial the node {}: {e}", node.peer_id);
                }
                continue;
            }
            if self.is_reserved_through(&node.peer_id) {
                continue;
            }
            unreserved = true;
            // The listener of a lost reservation is gone and is simply asked for again. A
            // listener that is still open belongs to a reservation in flight: it is replaced
            // only when nothing came of it for a while.
            let listener = self.relay_listeners.get(&node.peer_id);
            let stalled = listener.is_some()
                && self
                    .reservation_pending_since
                    .is_some_and(|since| since.elapsed() >= RESERVATION_GRACE);
            if listener.is_some() && !stalled {
                continue;
            }
            info!("🔌 Asking {} again to relay for us", node.peer_id);
            self.relay_listeners
                .remove(&node.peer_id)
                .inspect(|listener| {
                    self.swarm.remove_listener(*listener);
                });
            match self
                .swarm
                .listen_on(transport::relayed_address(node, self.local_peer_id))
            {
                Ok(listener) => {
                    self.relay_listeners.insert(node.peer_id, listener);
                }
                Err(e) => warn!("Failed to use {} as a relay: {e:#}", node.peer_id),
            }
        }
        self.reservation_pending_since = unreserved.then_some(now);
    }

    /// Asks the DHT where `peer` is reached, unless a lookup for it is already running. The
    /// outcome is reported either way; the peer is dialled once its addresses are found.
    fn find_peer(&mut self, peer: &PeerId) {
        if self.peer_lookups.values().any(|p| p == peer) {
            return;
        }
        info!("🔍 Looking for {peer} in the DHT");
        let query = self
            .swarm
            .behaviour_mut()
            .kademlia
            .get_record(addresses::record_key(peer));
        self.peer_lookups.insert(query, *peer);
    }

    /// The peer an address lookup has found, once its record arrived.
    fn found_peer(&self, query: &kad::QueryId, record: &kad::Record) -> Option<PeerId> {
        let peer = *self.peer_lookups.get(query)?;
        (record.key == addresses::record_key(&peer)).then_some(peer)
    }

    /// Dials a peer on the addresses its DHT record names.
    /// Announces the addresses the DHT holds for `peer` and dials it on them.
    fn dial_found_peer(&mut self, peer: &PeerId, value: &[u8]) {
        let addresses = addresses::decode(value);
        if addresses.is_empty() {
            info!("🔍 {peer} published no addresses");
            self.emit(NetworkEvent::PeerAddressNotFound { peer_id: *peer });
            return;
        }
        info!(
            "🔍 {peer} is at {} address(es) from the DHT",
            addresses.len()
        );
        self.emit(NetworkEvent::PeerAddressFound {
            peer_id: *peer,
            addresses: addresses.iter().map(ToString::to_string).collect(),
        });
        for address in addresses {
            self.swarm
                .behaviour_mut()
                .kademlia
                .add_address(peer, address);
        }
        let opts = DialOpts::peer_id(*peer)
            .condition(PeerCondition::Disconnected)
            .build();
        match self.swarm.dial(opts) {
            // Already connected to the peer: there is nothing to dial.
            Err(libp2p::swarm::DialError::DialPeerConditionFalse(_)) | Ok(()) => {}
            Err(e) => warn!("❌ Failed to dial {peer} at its DHT addresses: {e}"),
        }
    }

    /// Looks for mail from every contact we are able to decrypt it from, and looks up the
    /// contacts we are not connected to.
    fn check_mailbox(&mut self) {
        let Ok(contacts) = self.storage.get_contacts() else {
            return;
        };
        let count = contacts.len();
        for contact in contacts {
            if let Ok(sender) = contact.peer_id.parse::<PeerId>() {
                self.fetch_mailbox(&sender);
                // A contact that came online is looked up and dialled, so what is queued for
                // it goes out directly instead of waiting in the mailbox.
                self.find_peer(&sender);
            }
        }
        debug!("📬 Mailbox check started for {count} contacts");
    }

    fn fetch_mailbox(&mut self, sender: &PeerId) {
        let Ok(key) = self.encryption.inbox_key(sender) else {
            return;
        };
        let query_id = self.swarm.behaviour_mut().kademlia.get_record(key);
        self.pending_mailbox_gets.insert(query_id, *sender);
    }

    /// Publishes everything still queued for `recipient` to the DHT, so the peer can read it
    /// while we are not directly connected. The record always carries the whole queue.
    fn publish_mailbox(&mut self, recipient: &PeerId) {
        let Ok(key) = self.encryption.outbox_key(recipient) else {
            return;
        };
        let pending = self
            .storage
            .get_pending_messages(&recipient.to_string())
            .unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        let timestamp = now();
        let mut entries = Vec::new();
        // Newest first: when the record is full, the oldest messages are the ones left out.
        for (message_id, content) in pending.into_iter().rev() {
            match self
                .encryption
                .encrypt(recipient, content.as_bytes(), message_id.as_bytes())
            {
                Ok(encrypted_content) => entries.push(mailbox::MailboxEntry {
                    message_id,
                    encrypted_content,
                    timestamp,
                }),
                Err(e) => warn!("Not publishing message {message_id} for {recipient}: {e:#}"),
            }
        }
        let data = match mailbox::fit_record(&mut entries) {
            Ok(data) if !entries.is_empty() => data,
            Ok(_) => return,
            Err(e) => {
                warn!("Not publishing mailbox for {recipient}: {e:#}");
                return;
            }
        };
        let record = kad::Record {
            key,
            value: data,
            publisher: Some(self.local_peer_id),
            expires: Some(
                std::time::Instant::now()
                    + std::time::Duration::from_secs(mailbox::MAILBOX_TTL_SECS),
            ),
        };
        match self
            .swarm
            .behaviour_mut()
            .kademlia
            .put_record(record, kad::Quorum::One)
        {
            Ok(query_id) => {
                let message_ids: Vec<String> = entries
                    .iter()
                    .map(|entry| entry.message_id.clone())
                    .collect();
                info!(
                    "📬 Publishing {} message(s) to the DHT mailbox for {recipient}",
                    message_ids.len()
                );
                self.pending_mailbox_puts
                    .insert(query_id, (*recipient, message_ids));
            }
            Err(e) => warn!("📬 Failed to put mailbox record for {recipient}: {e:#}"),
        }
    }

    fn on_mailbox_published(&mut self, peer: PeerId, message_ids: Vec<String>) {
        let chat_id = peer.to_string();
        let still_queued: HashSet<String> = self
            .storage
            .get_pending_messages(&chat_id)
            .unwrap_or_default()
            .into_iter()
            .map(|(message_id, _)| message_id)
            .collect();
        for message_id in message_ids
            .iter()
            .filter(|message_id| still_queued.contains(*message_id))
        {
            if let Err(e) = self
                .storage
                .update_message_status(message_id, status::DHT_PENDING)
            {
                warn!("Failed to update status of message {message_id}: {e:#}");
            }
        }
        if let Err(e) = self
            .storage
            .save_outbox_record(&chat_id, message_ids.clone())
        {
            warn!("Failed to save outbox record: {e:#}");
        }
        self.emit(NetworkEvent::MailboxPublished {
            peer_id: peer,
            message_ids,
        });
    }

    fn receive_mailbox(&mut self, sender: PeerId, value: &[u8]) {
        let entries = match mailbox::parse_record(value) {
            Ok(entries) => entries,
            Err(e) => {
                debug!("📬 Ignoring unreadable mailbox record from {sender}: {e:#}");
                return;
            }
        };
        let mut received = Vec::new();
        let mut ack_ids = Vec::new();
        for entry in entries {
            // Also covers mail that already arrived directly.
            if self
                .storage
                .message_exists(&entry.message_id)
                .unwrap_or(false)
            {
                continue;
            }
            let plaintext = match self.encryption.decrypt(
                &sender,
                &entry.encrypted_content,
                entry.message_id.as_bytes(),
            ) {
                Ok(plaintext) => plaintext,
                Err(e) => {
                    warn!(
                        "📬 Cannot decrypt mailbox message {} from {sender}: {e:#}",
                        entry.message_id
                    );
                    continue;
                }
            };
            let content = String::from_utf8_lossy(&plaintext).to_string();
            let message = StoredMessage {
                id: entry.message_id.clone(),
                chat_id: sender.to_string(),
                sender: sender.to_string(),
                content: content.clone(),
                timestamp: entry.timestamp,
                is_outgoing: false,
                delivery_status: status::DELIVERED.to_string(),
                file_transfer_id: None,
            };
            if let Err(e) = self.storage.save_message(&message) {
                warn!("Failed to save mailbox message {}: {e:#}", entry.message_id);
                continue;
            }
            received.push(MailboxMessage {
                id: entry.message_id.clone(),
                content,
                timestamp: entry.timestamp,
            });
            ack_ids.push(entry.message_id);
        }
        if !received.is_empty() {
            self.emit(NetworkEvent::MailboxMessagesReceived {
                peer_id: sender,
                messages: received,
            });
        }
        if !ack_ids.is_empty()
            && let Err(e) = self
                .storage
                .save_pending_mailbox_ack(&sender.to_string(), ack_ids)
        {
            warn!("Failed to save pending mailbox ACK: {e:#}");
        }
    }

    // ── Files: sending ────────────────────────────────────────────────────────

    async fn send_file(&mut self, peer_id: PeerId, file_path: PathBuf, caption: String) {
        let file_name = file_name_of(&file_path).to_string();
        let bytes = match tokio::fs::read(&file_path).await {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("Failed to read file {}: {e:#}", file_path.display());
                return;
            }
        };
        if bytes.len() as u64 > MAX_FILE_SIZE {
            warn!("Not sending {file_name}: larger than the {MAX_FILE_SIZE} byte limit");
            return;
        }

        let transfer_id = uuid::Uuid::new_v4().to_string();
        let message_id = new_message_id();
        // Before the first key exchange there is no key to encrypt with: the file then waits by path.
        let chunks = self
            .encryption
            .has_peer(&peer_id)
            .then(|| encrypt_chunks(&self.encryption, &peer_id, &transfer_id, &bytes))
            .and_then(|result| match result {
                Ok(chunks) => Some(chunks),
                Err(e) => {
                    warn!("Failed to encrypt {file_name} for {peer_id}: {e:#}");
                    None
                }
            });
        let ready = chunks.is_some() && self.swarm.is_connected(&peer_id);
        let delivery_status = if ready {
            status::IN_PROGRESS
        } else {
            status::QUEUED
        };
        let timestamp = now();
        let mime_type = mime_guess::from_path(&file_path)
            .first()
            .map(|mime| mime.to_string());
        let stored = StoredMessage {
            id: message_id.clone(),
            chat_id: peer_id.to_string(),
            sender: self.local_peer_id.to_string(),
            content: caption.clone(),
            timestamp,
            is_outgoing: true,
            delivery_status: delivery_status.to_string(),
            file_transfer_id: Some(transfer_id.clone()),
        };
        let transfer = FileTransfer {
            id: transfer_id.clone(),
            chat_id: peer_id.to_string(),
            file_name: file_name.clone(),
            file_size: bytes.len() as u64,
            total_chunks: Message::chunk_count(bytes.len() as u64),
            chunks_done: 0,
            local_path: None,
            is_outgoing: true,
            status: delivery_status.to_string(),
            timestamp,
            mime_type,
        };
        if let Err(e) = self
            .storage
            .save_message(&stored)
            .and_then(|()| self.storage.save_file_transfer(&transfer))
        {
            warn!("Failed to record file transfer {transfer_id}: {e:#}");
        }
        if !ready {
            // Read again from disk when the peer shows up.
            let path = file_path.to_string_lossy().to_string();
            if let Err(e) = self.storage.save_pending_file_transfer(
                &peer_id.to_string(),
                &transfer_id,
                &path,
                &caption,
            ) {
                warn!("Failed to queue file {transfer_id}: {e:#}");
            }
            info!("📬 Queued file {file_name} for {peer_id}");
        }
        if let Some(chunks) = chunks {
            self.outgoing_files.insert(
                transfer_id.clone(),
                OutgoingFile {
                    peer_id,
                    message_id,
                    file_name,
                    mime_type: transfer.mime_type.clone(),
                    caption,
                    chunks,
                    next: 0,
                },
            );
        }
        if ready {
            self.start_file(&transfer_id);
        }
    }

    /// Offers every file that was queued for `peer` while it was away.
    async fn send_pending_files(&mut self, peer: &PeerId) {
        let chat_id = peer.to_string();
        let pending = self
            .storage
            .get_pending_file_transfers(&chat_id)
            .unwrap_or_default();
        for (transfer_id, file_path, caption) in pending {
            let _ = self
                .storage
                .delete_pending_file_transfer(&chat_id, &transfer_id);
            // Not in memory any more (the app was restarted): rebuild it from the file on disk.
            if !self.outgoing_files.contains_key(&transfer_id)
                && let Err(e) = self
                    .load_outgoing_file(peer, &transfer_id, PathBuf::from(file_path), caption)
                    .await
            {
                warn!("Queued file {transfer_id} cannot be sent: {e:#}");
                self.fail_outgoing(&transfer_id, peer, &format!("{e:#}"));
                continue;
            }
            self.start_file(&transfer_id);
        }
    }

    async fn load_outgoing_file(
        &mut self,
        peer: &PeerId,
        transfer_id: &str,
        file_path: PathBuf,
        caption: String,
    ) -> Result<()> {
        let transfer = self
            .storage
            .get_file_transfer(transfer_id)?
            .with_context(|| format!("no record of transfer {transfer_id}"))?;
        let bytes = tokio::fs::read(&file_path)
            .await
            .with_context(|| format!("cannot read {} again", file_path.display()))?;
        ensure!(
            bytes.len() as u64 <= MAX_FILE_SIZE,
            "file grew beyond the {MAX_FILE_SIZE} byte limit"
        );
        let chunks = encrypt_chunks(&self.encryption, peer, transfer_id, &bytes)?;
        let message_id = self
            .storage
            .get_message_id_by_transfer(transfer_id)?
            .unwrap_or_else(|| transfer_id.to_string());
        self.outgoing_files.insert(
            transfer_id.to_string(),
            OutgoingFile {
                peer_id: *peer,
                message_id,
                file_name: transfer.file_name.clone(),
                mime_type: transfer.mime_type.clone(),
                caption,
                chunks,
                next: 0,
            },
        );
        Ok(())
    }

    fn start_file(&mut self, transfer_id: &str) {
        let Some(outgoing) = self.outgoing_files.get(transfer_id) else {
            return;
        };
        let (peer_id, offer) = (outgoing.peer_id, outgoing.offer(transfer_id));
        info!("📤 Offering file {} to {peer_id}", outgoing.file_name);
        self.send_request(
            &peer_id,
            offer,
            PendingRequest::FileOffer {
                transfer_id: transfer_id.to_string(),
            },
        );
        let _ = self
            .storage
            .update_file_transfer(transfer_id, |ft| ft.status = status::IN_PROGRESS.into());
    }

    /// Sends the next chunk, or announces completion once they are all acknowledged.
    fn send_next_chunk(&mut self, transfer_id: &str) {
        let request = self.outgoing_files.get(transfer_id).map(|outgoing| {
            let message = match outgoing.chunks.get(outgoing.next) {
                Some(data) => Message::FileChunk {
                    transfer_id: transfer_id.to_string(),
                    chunk_index: outgoing.next as u32,
                    data: data.clone(),
                },
                None => Message::FileComplete {
                    transfer_id: transfer_id.to_string(),
                },
            };
            (outgoing.peer_id, message)
        });
        let Some((peer_id, message)) = request else {
            return;
        };
        self.send_request(
            &peer_id,
            message,
            PendingRequest::FileChunk {
                transfer_id: transfer_id.to_string(),
            },
        );
    }

    fn on_chunk_acked(&mut self, transfer_id: &str, chunk_index: u32) {
        let progress = {
            let Some(outgoing) = self.outgoing_files.get_mut(transfer_id) else {
                return;
            };
            // Only the chunk in flight counts: a stray or replayed ACK cannot skip a chunk.
            if outgoing.next as u32 != chunk_index {
                return;
            }
            outgoing.next += 1;
            (
                outgoing.peer_id,
                outgoing.next as u32,
                outgoing.chunks.len() as u32,
            )
        };
        let (peer_id, chunks_done, total_chunks) = progress;
        self.report_progress(&peer_id, transfer_id, chunks_done, total_chunks);
        self.send_next_chunk(transfer_id);
    }

    /// The peer confirmed writing the whole file.
    fn complete_outgoing(&mut self, transfer_id: &str) {
        let Some(outgoing) = self.outgoing_files.remove(transfer_id) else {
            return;
        };
        let _ = self
            .storage
            .update_file_transfer(transfer_id, |ft| ft.status = status::COMPLETED.into());
        self.emit(NetworkEvent::FileTransferCompleted {
            peer_id: outgoing.peer_id,
            transfer_id: transfer_id.to_string(),
        });
    }

    fn fail_outgoing(&mut self, transfer_id: &str, peer_id: &PeerId, reason: &str) {
        self.outgoing_files.remove(transfer_id);
        let _ = self
            .storage
            .update_file_transfer(transfer_id, |ft| ft.status = status::FAILED.into());
        warn!("📤 File transfer {transfer_id} to {peer_id} failed: {reason}");
        self.emit(NetworkEvent::FileTransferFailed {
            peer_id: *peer_id,
            transfer_id: transfer_id.to_string(),
            reason: reason.to_string(),
        });
    }

    // ── Files: receiving ──────────────────────────────────────────────────────

    fn on_file_offer(&mut self, peer: PeerId, offer: &Message) -> Message {
        let Message::FileOffer {
            transfer_id,
            file_name,
            file_size,
            total_chunks,
            mime_type,
            caption,
            message_id,
        } = offer
        else {
            return Message::FileReject {
                transfer_id: String::new(),
                reason: "not a file offer".into(),
            };
        };
        let reject = |reason: String| Message::FileReject {
            transfer_id: transfer_id.clone(),
            reason,
        };

        // Everything below comes from the peer and decides what we allocate and where we write.
        if let Err(reason) = offer_problem(transfer_id, *file_size, *total_chunks) {
            info!("Refusing file from {peer}: {reason}");
            return reject(reason);
        }
        let queued_bytes: u64 = self
            .incoming_files
            .values()
            .map(|file| file.transfer.file_size)
            .sum();
        if queued_bytes + file_size > MAX_INCOMING_BYTES {
            info!("Refusing file from {peer}: too many incoming files at once");
            return reject("too many incoming files at once, try again later".to_string());
        }

        let timestamp = now();
        // `transfer_id` is a UUID here (checked above), so it is safe as a directory name.
        let file_name = safe_file_name(file_name).unwrap_or(transfer_id).to_string();
        let message = StoredMessage {
            id: message_id.clone(),
            chat_id: peer.to_string(),
            sender: peer.to_string(),
            content: caption.clone(),
            timestamp,
            is_outgoing: false,
            delivery_status: status::DELIVERED.to_string(),
            file_transfer_id: Some(transfer_id.clone()),
        };
        let transfer = FileTransfer {
            id: transfer_id.clone(),
            chat_id: peer.to_string(),
            file_name: file_name.clone(),
            file_size: *file_size,
            total_chunks: *total_chunks,
            chunks_done: 0,
            local_path: None,
            is_outgoing: false,
            status: status::IN_PROGRESS.to_string(),
            timestamp,
            mime_type: mime_type.clone(),
        };
        if let Err(e) = self
            .storage
            .save_message(&message)
            .and_then(|()| self.storage.save_file_transfer(&transfer))
        {
            warn!("Failed to record incoming file {transfer_id}: {e:#}");
            return reject("could not record the transfer".to_string());
        }

        let (total_chunks, file_size) = (*total_chunks, *file_size);
        self.incoming_files.insert(
            transfer_id.clone(),
            IncomingFile {
                peer_id: peer,
                transfer,
                chunks: HashMap::new(),
            },
        );
        info!("📥 Receiving {file_name} from {peer} ({file_size} bytes, {total_chunks} chunks)");
        self.report_progress(&peer, transfer_id, 0, total_chunks);
        Message::Pong
    }

    fn on_file_chunk(
        &mut self,
        peer: PeerId,
        transfer_id: &str,
        chunk_index: u32,
        data: &[u8],
    ) -> Message {
        let reject = |reason: String| Message::FileReject {
            transfer_id: transfer_id.to_string(),
            reason,
        };
        let decrypted = {
            let Some(incoming) = self.incoming_files.get_mut(transfer_id) else {
                return reject("unknown transfer".to_string());
            };
            if incoming.peer_id != peer || chunk_index >= incoming.transfer.total_chunks {
                Err("chunk does not belong to this transfer".to_string())
            } else {
                match self
                    .encryption
                    .decrypt(&peer, data, &chunk_aad(transfer_id, chunk_index))
                {
                    // The declared size bounds what a chunk may contain.
                    Ok(plaintext)
                        if plaintext.len()
                            == expected_chunk_len(incoming.transfer.file_size, chunk_index) =>
                    {
                        Ok((plaintext, incoming.transfer.total_chunks))
                    }
                    Ok(_) => Err("chunk has an unexpected size".to_string()),
                    Err(e) => Err(format!("cannot decrypt chunk {chunk_index}: {e}")),
                }
            }
        };
        let (plaintext, total_chunks) = match decrypted {
            Ok(chunk) => chunk,
            Err(reason) => {
                self.abort_incoming(transfer_id, reason.clone());
                return reject(reason);
            }
        };
        let chunks_done = {
            // `abort_incoming` may have dropped it only on the error path above.
            let Some(incoming) = self.incoming_files.get_mut(transfer_id) else {
                return reject("unknown transfer".to_string());
            };
            incoming.chunks.insert(chunk_index, plaintext);
            incoming.chunks.len() as u32
        };
        self.report_progress(&peer, transfer_id, chunks_done, total_chunks);
        Message::FileAck {
            transfer_id: transfer_id.to_string(),
            chunk_index,
        }
    }

    async fn on_file_complete(&mut self, peer: PeerId, transfer_id: &str) -> Message {
        let reject = |reason: &str| Message::FileReject {
            transfer_id: transfer_id.to_string(),
            reason: reason.to_string(),
        };
        let Some(mut incoming) = self.incoming_files.remove(transfer_id) else {
            return reject("unknown transfer");
        };
        let total_chunks = incoming.transfer.total_chunks as usize;
        if incoming.peer_id != peer || incoming.chunks.len() != total_chunks {
            let arrived = incoming.chunks.len();
            self.fail_incoming(
                incoming,
                format!("incomplete file: {arrived} of {total_chunks} chunks arrived"),
            );
            return reject("incomplete file");
        }

        let mut assembled = Vec::with_capacity(incoming.transfer.file_size as usize);
        for index in 0..total_chunks as u32 {
            if let Some(chunk) = incoming.chunks.remove(&index) {
                assembled.extend_from_slice(&chunk);
            }
        }
        // The directory is a UUID and the name is a bare file name: the file stays inside downloads.
        let out_dir = self.downloads_dir.join(transfer_id);
        let out_path = out_dir.join(&incoming.transfer.file_name);
        let written = async {
            tokio::fs::create_dir_all(&out_dir).await?;
            tokio::fs::write(&out_path, &assembled).await
        }
        .await;

        if let Err(e) = written {
            self.fail_incoming(incoming, format!("could not write the file: {e}"));
            return reject("could not write the file");
        }
        let file_path = out_path.to_string_lossy().to_string();
        let message_id = self
            .storage
            .get_message_id_by_transfer(transfer_id)
            .unwrap_or(None)
            .unwrap_or_else(|| transfer_id.to_string());
        let _ = self.storage.update_file_transfer(transfer_id, |ft| {
            ft.local_path = Some(file_path.clone());
            ft.status = status::COMPLETED.to_string();
        });
        info!("✅ File saved: {file_path}");
        self.emit(NetworkEvent::FileReceived {
            peer_id: peer,
            transfer_id: transfer_id.to_string(),
            message_id,
            file_name: incoming.transfer.file_name,
            file_path,
            size: incoming.transfer.file_size,
            mime_type: incoming.transfer.mime_type,
            caption: String::new(),
        });
        Message::Pong
    }

    fn abort_incoming(&mut self, transfer_id: &str, reason: String) {
        if let Some(incoming) = self.incoming_files.remove(transfer_id) {
            self.fail_incoming(incoming, reason);
        }
    }

    fn fail_incoming(&mut self, incoming: IncomingFile, reason: String) {
        warn!(
            "📥 File transfer {} from {} failed: {reason}",
            incoming.transfer.id, incoming.peer_id
        );
        let _ = self
            .storage
            .update_file_transfer(&incoming.transfer.id, |ft| {
                ft.status = status::FAILED.into()
            });
        self.emit(NetworkEvent::FileTransferFailed {
            peer_id: incoming.peer_id,
            transfer_id: incoming.transfer.id,
            reason,
        });
    }

    fn report_progress(
        &mut self,
        peer_id: &PeerId,
        transfer_id: &str,
        chunks_done: u32,
        total_chunks: u32,
    ) {
        if let Err(e) = self
            .storage
            .update_file_transfer(transfer_id, |ft| ft.chunks_done = chunks_done)
        {
            warn!("Failed to update file transfer {transfer_id}: {e:#}");
        }
        self.emit(NetworkEvent::FileTransferProgress {
            peer_id: *peer_id,
            transfer_id: transfer_id.to_string(),
            chunks_done,
            total_chunks,
        });
    }

    // ── Requests and responses on the wire ────────────────────────────────────

    /// `None` means "do not answer": the sender's request times out and it keeps its own state.
    async fn handle_request(
        &mut self,
        peer: PeerId,
        channel: ResponseChannel<Message>,
        request: Message,
    ) {
        let reply = match &request {
            Message::KeyExchange { public_key } => {
                self.establish_keys(peer, public_key)
                    .map(|()| Message::KeyExchange {
                        public_key: self.encryption.public_key().to_vec(),
                    })
            }
            Message::EncryptedText {
                message_id,
                ciphertext,
                timestamp,
            } => self.on_text(peer, message_id, ciphertext, *timestamp),
            Message::FileOffer { .. } => Some(self.on_file_offer(peer, &request)),
            Message::FileChunk {
                transfer_id,
                chunk_index,
                data,
            } => Some(self.on_file_chunk(peer, transfer_id, *chunk_index, data)),
            Message::FileComplete { transfer_id } => {
                Some(self.on_file_complete(peer, transfer_id).await)
            }
            Message::FileReject {
                transfer_id,
                reason,
            } => {
                self.fail_outgoing(transfer_id, &peer, reason);
                Some(Message::Pong)
            }
            Message::CallSignal {
                call_id,
                signal_json,
            } => {
                self.emit(NetworkEvent::CallSignalReceived {
                    peer_id: peer,
                    call_id: call_id.clone(),
                    signal_json: signal_json.clone(),
                });
                Some(Message::Pong)
            }
            Message::MailboxAck { message_ids } => {
                self.on_mailbox_ack(peer, message_ids.clone());
                Some(Message::Pong)
            }
            Message::ReadReceipt { message_ids } => {
                self.on_read_receipt(peer, message_ids.clone());
                Some(Message::Pong)
            }
            // `FileAck` only ever travels as a response to a chunk we sent.
            Message::Pong | Message::FileAck { .. } => None,
        };
        if let Some(reply) = reply {
            self.reply(channel, reply);
        }
    }

    async fn handle_response(
        &mut self,
        peer: PeerId,
        request_id: OutboundRequestId,
        response: Message,
    ) {
        let Some(pending) = self.pending_requests.remove(&request_id) else {
            return;
        };
        match (response, pending) {
            (Message::KeyExchange { public_key }, PendingRequest::KeyExchange) => {
                self.on_key_exchange_response(peer, &public_key).await
            }
            (Message::Pong, pending) => self.on_pong(peer, pending),
            (
                Message::FileAck {
                    transfer_id,
                    chunk_index,
                },
                PendingRequest::FileChunk {
                    transfer_id: expected,
                },
            ) if transfer_id == expected => self.on_chunk_acked(&transfer_id, chunk_index),
            (
                Message::FileReject {
                    transfer_id,
                    reason,
                },
                _,
            ) => self.fail_outgoing(&transfer_id, &peer, &reason),
            (response, pending) => {
                // A file transfer has exactly one request in flight: anything else leaves it hanging.
                if let PendingRequest::FileOffer { transfer_id }
                | PendingRequest::FileChunk { transfer_id } = &pending
                {
                    self.fail_outgoing(transfer_id, &peer, "unexpected response");
                } else {
                    warn!("Unexpected response from {peer}: {response:?} for {pending:?}");
                }
            }
        }
    }

    fn on_pong(&mut self, peer: PeerId, pending: PendingRequest) {
        match pending {
            PendingRequest::Message { message_id, .. } => self.on_text_confirmed(peer, message_id),
            PendingRequest::FileOffer { transfer_id } => self.send_next_chunk(&transfer_id),
            PendingRequest::FileChunk { transfer_id } => {
                // Chunks are acknowledged with `FileAck`; a `Pong` answers `FileComplete`.
                let complete = self
                    .outgoing_files
                    .get(&transfer_id)
                    .is_some_and(|outgoing| outgoing.next >= outgoing.chunks.len());
                if complete {
                    self.complete_outgoing(&transfer_id);
                }
            }
            PendingRequest::MailboxAck => {
                let _ = self.storage.delete_pending_mailbox_acks(&peer.to_string());
            }
            PendingRequest::ReadReceipt {
                peer_id,
                message_ids,
            } => {
                // Only what was sent is done; whatever was added meanwhile follows now.
                if let Err(e) = self
                    .storage
                    .remove_pending_read_receipts(&peer_id.to_string(), &message_ids)
                {
                    warn!("Failed to update the read receipts waiting for {peer_id}: {e:#}");
                }
                self.send_read_receipt(&peer_id);
            }
            PendingRequest::KeyExchange => {}
        }
    }

    /// The request never got answered: whatever waited on it is undone or kept for a retry.
    fn on_outbound_failure(
        &mut self,
        peer: PeerId,
        pending: PendingRequest,
        error: request_response::OutboundFailure,
    ) {
        match pending {
            // Stays queued; it is sent again after the next key exchange.
            PendingRequest::Message { message_id, .. } => {
                let _ = self
                    .storage
                    .update_message_status(&message_id, status::QUEUED);
            }
            PendingRequest::FileOffer { transfer_id }
            | PendingRequest::FileChunk { transfer_id } => {
                self.fail_outgoing(&transfer_id, &peer, &error.to_string())
            }
            // Peers that do not speak our protocol (bootstrap, DHT nodes) never answer these.
            PendingRequest::KeyExchange
            | PendingRequest::MailboxAck
            | PendingRequest::ReadReceipt { .. } => {
                debug!("Request to {peer} failed: {error:?}")
            }
        }
    }

    /// Enters the DHT through the configured nodes. Started once connected to one of them:
    /// the relay client's reservation is the first thing that dials a node, and a second
    /// dial of the same node while that one is pending makes the swarm drop the reservation.
    fn start_bootstrap(&mut self) {
        self.bootstrap_started = true;
        if let Err(e) = self.swarm.behaviour_mut().bootstrap() {
            warn!("Failed to start bootstrap: {e:#}");
        }
        // A relay reservation that was lost with the old connection is asked for again.
        self.node_link_timer.reset();
    }

    /// The peer is announced to the UI only after the key exchange
    async fn handle_swarm_event(&mut self, event: SwarmEvent<behaviour::MyBehaviourEvent>) {
        use libp2p::mdns;

        match event {
            // A relayed address means a reservation was accepted; a public one of our own was
            // confirmed by another node and is worth announcing.
            SwarmEvent::ExternalAddrConfirmed { address } => {
                if !is_relayed(&address) && self.dht_ready {
                    self.publish_addresses();
                }
                self.refresh_status();
            }
            // A reservation that expired or was refused is replaced by `maintain_node_links`.
            SwarmEvent::ExternalAddrExpired { .. } => self.refresh_status(),
            SwarmEvent::ListenerClosed { listener_id, .. } => {
                self.relay_listeners
                    .retain(|_, listener| *listener != listener_id);
                self.refresh_status();
            }
            SwarmEvent::NewListenAddr { address, .. } => {
                if address
                    .iter()
                    .any(|part| matches!(part, Protocol::P2pCircuit))
                {
                    info!("📡 Reachable through a relay: {address}");
                } else {
                    info!("📡 Listening on: {address}");
                }
                self.emit(NetworkEvent::ListenAddrAdded {
                    address: address.to_string(),
                });
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Mdns(mdns::Event::Discovered(
                peers,
            ))) => {
                for (peer_id, address) in peers {
                    if peer_id == self.local_peer_id || !self.lan_discovery {
                        continue;
                    }
                    info!("🔍 Discovered peer: {peer_id} at {address}");
                    self.emit(NetworkEvent::PeerDiscovered {
                        peer_id,
                        address: address.to_string(),
                    });
                    if !self.swarm.is_connected(&peer_id)
                        && let Err(e) = self.swarm.dial(address)
                    {
                        warn!("❌ Failed to dial peer {peer_id}: {e:#}");
                    }
                }
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Mdns(mdns::Event::Expired(
                peers,
            ))) => {
                for (peer_id, _) in peers {
                    debug!("😴 Peer expired: {peer_id}");
                }
            }

            SwarmEvent::ConnectionEstablished {
                peer_id, endpoint, ..
            } => {
                if !self.bootstrap_started && self.is_node(&peer_id) {
                    self.start_bootstrap();
                }
                let through_relay = endpoint.is_relayed();
                if through_relay {
                    self.emit(NetworkEvent::PeerConnectedViaRelay { peer_id });
                }
                info!(
                    "✅ Connected to {peer_id} {} at {}",
                    if through_relay {
                        "through a relay"
                    } else {
                        "directly"
                    },
                    endpoint.get_remote_address()
                );
                // The peer is announced to the UI only after the key exchange (`establish_keys`):
                // nodes that do not speak our protocol never are, and by then the peer is a contact.
                // Keys are exchanged on every connection: an unconnected peer is never assumed to hold ours.
                let public_key = self.encryption.public_key().to_vec();
                self.send_request(
                    &peer_id,
                    Message::KeyExchange { public_key },
                    PendingRequest::KeyExchange,
                );
            }

            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established,
                ..
            } => {
                if num_established > 0 {
                    return;
                }
                self.ready_peers.remove(&peer_id);
                info!("❌ Disconnected from {peer_id}");
                self.emit(NetworkEvent::PeerDisconnected { peer_id });
                // A file transfer is not resumed: it fails instead of staying "in progress" forever.
                let stalled: Vec<String> = self
                    .incoming_files
                    .values()
                    .filter(|file| file.peer_id == peer_id)
                    .map(|file| file.transfer.id.clone())
                    .collect();
                for transfer_id in stalled {
                    self.abort_incoming(&transfer_id, "connection lost".to_string());
                }
                // The way into the DHT is gone: enter it again once the node is back.
                if self.is_node(&peer_id) && !self.connected_to_a_node() {
                    self.bootstrap_started = false;
                    self.dht_ready = false;
                    warn!("📵 Lost the connection to the network node {peer_id}");
                    self.node_link_timer.reset();
                    self.refresh_status();
                }
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::RequestResponse(
                request_response::Event::Message { peer, message, .. },
            )) => match message {
                request_response::Message::Request {
                    request, channel, ..
                } => self.handle_request(peer, channel, request).await,
                request_response::Message::Response {
                    request_id,
                    response,
                    ..
                } => self.handle_response(peer, request_id, response).await,
            },

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::RequestResponse(
                request_response::Event::OutboundFailure {
                    peer,
                    request_id,
                    error,
                    ..
                },
            )) => {
                if let Some(pending) = self.pending_requests.remove(&request_id) {
                    debug!("Request to {peer} failed: {error:?}");
                    self.on_outbound_failure(peer, pending, error);
                }
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::RequestResponse(
                request_response::Event::InboundFailure { peer, error, .. },
            )) => {
                // `ResponseOmission` is ours on purpose: a request we could not accept is left unanswered.
                debug!("Inbound request from {peer} failed: {error:?}");
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Kademlia(event)) => {
                self.handle_kad_event(event)
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Gossipsub(
                gossipsub::Event::Message {
                    propagation_source,
                    message,
                    message_id: _,
                },
            )) => {
                let topic = message.topic.to_string();
                let text = String::from_utf8_lossy(&message.data);
                info!(
                    "📢 Channel message in {topic} from {propagation_source} ({} bytes)",
                    text.len()
                );
                self.emit(NetworkEvent::ChannelMessage {
                    topic,
                    peer_id: propagation_source,
                    message: text.to_string(),
                });
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Autonat(
                autonat::Event::StatusChanged { old, new },
            )) => {
                info!("🌐 NAT status changed: {old:?} -> {new:?}");
            }

            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Relay(
                relay::client::Event::ReservationReqAccepted {
                    relay_peer_id,
                    renewal,
                    ..
                },
            )) => {
                info!(
                    "🔌 Relay reservation {} by {relay_peer_id}",
                    if renewal { "renewed" } else { "accepted" }
                );
                self.emit(NetworkEvent::RelayReserved {
                    relay_peer_id,
                    renewed: renewal,
                });
                if self.dht_ready {
                    self.publish_addresses();
                }
            }
            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Relay(
                relay::client::Event::OutboundCircuitEstablished { relay_peer_id, .. },
            )) => {
                info!("🔌 Opened a connection through relay {relay_peer_id}");
            }
            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Relay(
                relay::client::Event::InboundCircuitEstablished { src_peer_id, .. },
            )) => {
                info!("🔌 {src_peer_id} reached us through a relay");
            }
            // After a relayed connection is up, both sides try to connect directly.
            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Dcutr(dcutr::Event {
                remote_peer_id,
                result,
            })) => match result {
                // The relayed connection is kept until it is closed; nothing to do here.
                Ok(_) => info!("⚡ Direct connection to {remote_peer_id} established"),
                Err(e) => {
                    debug!("No direct connection to {remote_peer_id}, staying on the relay: {e}")
                }
            },
            SwarmEvent::Behaviour(behaviour::MyBehaviourEvent::Identify(
                identify::Event::Received { peer_id, info, .. },
            )) => {
                for address in info.listen_addrs {
                    self.swarm
                        .behaviour_mut()
                        .kademlia
                        .add_address(&peer_id, address);
                }
            }

            other => debug!("{other:?}"),
        }
    }

    fn handle_kad_event(&mut self, event: kad::Event) {
        let kad::Event::OutboundQueryProgressed { id, result, .. } = event else {
            return;
        };
        match result {
            kad::QueryResult::Bootstrap(Ok(kad::BootstrapOk {
                num_remaining: 0, ..
            })) => {
                self.check_mailbox();
                // Bootstrap runs once per address of a bootstrap node: report readiness once.
                if !self.dht_ready {
                    info!("✅ Bootstrap completed, DHT is ready");
                    self.dht_ready = true;
                    self.emit(NetworkEvent::DhtReady);
                    self.refresh_status();
                    self.publish_addresses();
                }
            }
            kad::QueryResult::Bootstrap(Err(kad::BootstrapError::Timeout { .. })) => {
                warn!("⏱️ Bootstrap timeout, will retry");
            }
            kad::QueryResult::GetRecord(Ok(kad::GetRecordOk::FoundRecord(record))) => {
                if let Some(sender) = self.pending_mailbox_gets.remove(&id) {
                    self.receive_mailbox(sender, &record.record.value);
                } else if let Some(peer) = self.found_peer(&id, &record.record) {
                    // One record is enough: later ones from other nodes are ignored.
                    self.peer_lookups.remove(&id);
                    self.dial_found_peer(&peer, &record.record.value);
                }
            }
            kad::QueryResult::GetRecord(Ok(kad::GetRecordOk::FinishedWithNoAdditionalRecord {
                ..
            })) => {
                if let Some(peer) = self.peer_lookups.remove(&id) {
                    self.emit(NetworkEvent::PeerAddressNotFound { peer_id: peer });
                }
            }
            // "No record found" is the normal outcome of an empty mailbox.
            kad::QueryResult::GetRecord(Err(e)) => {
                if self.pending_mailbox_gets.remove(&id).is_none() {
                    match self.peer_lookups.remove(&id) {
                        Some(peer) => {
                            debug!("Address lookup for {peer} failed: {e:?}");
                            self.emit(NetworkEvent::PeerAddressNotFound { peer_id: peer });
                        }
                        None => debug!("GetRecord failed: {e:?}"),
                    }
                }
            }
            kad::QueryResult::PutRecord(Ok(_)) => {
                if let Some((peer, message_ids)) = self.pending_mailbox_puts.remove(&id) {
                    self.on_mailbox_published(peer, message_ids);
                }
            }
            kad::QueryResult::PutRecord(Err(e)) => {
                if let Some((peer, _)) = self.pending_mailbox_puts.remove(&id) {
                    warn!("📬 Failed to publish mailbox for {peer}: {e:?}");
                }
            }
            _ => {}
        }
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Message ids are time-ordered (UUIDv7): the history of a chat is keyed by time and then by id,
/// so two messages of the same second still keep the order they were written in.
fn new_message_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Last path component of `path`, or `file`.
fn file_name_of(path: &std::path::Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
}

/// A name received from a peer, reduced to a bare file name: no directories, no `..`, no absolute path.
fn safe_file_name(name: &str) -> Option<&str> {
    let name = std::path::Path::new(name).file_name()?.to_str()?;
    (!name.is_empty()).then_some(name)
}

/// Checks what a file offer claims about itself before anything is allocated or written for it.
fn offer_problem(transfer_id: &str, file_size: u64, total_chunks: u32) -> Result<(), String> {
    // The id names the download directory, so it must not contain path separators.
    if uuid::Uuid::parse_str(transfer_id).is_err() {
        return Err("transfer id is not a UUID".to_string());
    }
    if file_size > MAX_FILE_SIZE {
        return Err(format!(
            "file is larger than the {MAX_FILE_SIZE} byte limit"
        ));
    }
    if total_chunks != Message::chunk_count(file_size) {
        return Err("chunk count does not match the file size".to_string());
    }
    Ok(())
}

/// Size chunk `chunk_index` of a file must have once decrypted.
fn expected_chunk_len(file_size: u64, chunk_index: u32) -> usize {
    let start = chunk_index as u64 * FILE_CHUNK_SIZE as u64;
    file_size.saturating_sub(start).min(FILE_CHUNK_SIZE as u64) as usize
}

/// Chunks are bound to their transfer and position, so one cannot be replayed into another slot.
fn chunk_aad(transfer_id: &str, chunk_index: u32) -> Vec<u8> {
    format!("{transfer_id}:{chunk_index}").into_bytes()
}

fn encrypt_chunks(
    encryption: &MessageEncryption,
    peer: &PeerId,
    transfer_id: &str,
    bytes: &[u8],
) -> Result<Vec<Vec<u8>>> {
    bytes
        .chunks(FILE_CHUNK_SIZE)
        .enumerate()
        .map(|(index, chunk)| {
            encryption.encrypt(peer, chunk, &chunk_aad(transfer_id, index as u32))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity::Keypair;

    fn uuid() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn pair() -> (PeerId, PeerId, MessageEncryption, MessageEncryption) {
        let alice = PeerId::from(Keypair::generate_ed25519().public());
        let bob = PeerId::from(Keypair::generate_ed25519().public());
        let mut alice_keys = MessageEncryption::new(alice, None);
        let mut bob_keys = MessageEncryption::new(bob, None);
        alice_keys.add_peer(bob, &bob_keys.public_key()).unwrap();
        bob_keys.add_peer(alice, &alice_keys.public_key()).unwrap();
        (alice, bob, alice_keys, bob_keys)
    }

    // ── Pure helpers ──────────────────────────────────────────────────────────

    #[test]
    fn message_ids_sort_in_the_order_they_were_created() {
        let created: Vec<String> = (0..500).map(|_| new_message_id()).collect();
        let mut sorted = created.clone();
        sorted.sort();
        // A chat's history is keyed by time and then by id: same-second messages rely on this.
        assert_eq!(sorted, created);
    }

    #[test]
    fn file_names_from_peers_cannot_escape_the_download_directory() {
        for (given, expected) in [
            ("notes.txt", Some("notes.txt")),
            ("../../etc/passwd", Some("passwd")),
            ("/etc/hosts", Some("hosts")),
            ("a/b/c.bin", Some("c.bin")),
            ("..", None),
            (".", None),
            ("", None),
        ] {
            assert_eq!(safe_file_name(given), expected, "{given:?}");
        }
    }

    #[test]
    fn file_offers_are_checked_before_being_trusted() {
        offer_problem(&uuid(), FILE_CHUNK_SIZE as u64 + 1, 2).unwrap();
        offer_problem(&uuid(), 0, 0).unwrap();

        assert!(
            offer_problem("../../escape", 10, 1)
                .unwrap_err()
                .contains("UUID")
        );
        assert!(
            offer_problem(&uuid(), MAX_FILE_SIZE + 1, 8193)
                .unwrap_err()
                .contains("larger")
        );
        // A chunk count for another size, or a huge one that would loop forever, is refused.
        assert!(
            offer_problem(&uuid(), 10, u32::MAX)
                .unwrap_err()
                .contains("chunk count")
        );
        assert!(
            offer_problem(&uuid(), MAX_FILE_SIZE, 1)
                .unwrap_err()
                .contains("chunk count")
        );
    }

    #[test]
    fn expected_chunk_sizes_follow_the_file_size() {
        let size = 2 * FILE_CHUNK_SIZE as u64 + 5;
        assert_eq!(expected_chunk_len(size, 0), FILE_CHUNK_SIZE);
        assert_eq!(expected_chunk_len(size, 1), FILE_CHUNK_SIZE);
        assert_eq!(expected_chunk_len(size, 2), 5);
        assert_eq!(expected_chunk_len(0, 0), 0);
    }

    #[test]
    fn a_chunk_cannot_be_moved_to_another_slot_or_transfer() {
        let (alice, bob, alice_keys, bob_keys) = pair();
        let transfer_id = uuid();
        let chunk = b"a chunk of file data";
        let encrypted = alice_keys
            .encrypt(&bob, chunk, &chunk_aad(&transfer_id, 3))
            .unwrap();

        assert_eq!(
            bob_keys
                .decrypt(&alice, &encrypted, &chunk_aad(&transfer_id, 3))
                .unwrap(),
            chunk
        );
        assert!(
            bob_keys
                .decrypt(&alice, &encrypted, &chunk_aad(&transfer_id, 4))
                .is_err()
        );
        assert!(
            bob_keys
                .decrypt(&alice, &encrypted, &chunk_aad(&uuid(), 3))
                .is_err()
        );
    }

    #[test]
    fn outgoing_file_offer_describes_the_plaintext() {
        let (_, bob, alice_keys, _) = pair();
        let transfer_id = uuid();
        let bytes: Vec<u8> = (0..FILE_CHUNK_SIZE as u64 * 2 + 17)
            .map(|i| (i % 251) as u8)
            .collect();
        let outgoing = OutgoingFile {
            peer_id: bob,
            message_id: "m1".into(),
            file_name: "data.bin".into(),
            mime_type: None,
            caption: String::new(),
            chunks: encrypt_chunks(&alice_keys, &bob, &transfer_id, &bytes).unwrap(),
            next: 0,
        };
        let Message::FileOffer {
            file_size,
            total_chunks,
            ..
        } = outgoing.offer(&transfer_id)
        else {
            panic!("expected a file offer");
        };
        assert_eq!((file_size, total_chunks), (bytes.len() as u64, 3));
        offer_problem(&transfer_id, file_size, total_chunks).unwrap();
    }

    #[test]
    fn events_serialize_to_the_payload_shapes_the_ui_listens_for() {
        let peer_id = PeerId::from(Keypair::generate_ed25519().public());
        let received = serde_json::to_value(NetworkEvent::MessageReceived {
            peer_id,
            message_id: "m1".into(),
            message: "hi".into(),
        })
        .unwrap();
        assert_eq!(received["peer_id"], serde_json::json!(peer_id.to_string()));
        assert_eq!(
            (received["message_id"].clone(), received["message"].clone()),
            (serde_json::json!("m1"), serde_json::json!("hi"))
        );

        let mail = serde_json::to_value(NetworkEvent::MailboxMessagesReceived {
            peer_id,
            messages: vec![MailboxMessage {
                id: "m2".into(),
                content: "later".into(),
                timestamp: 42,
            }],
        })
        .unwrap();
        assert_eq!(
            mail["messages"][0],
            serde_json::json!({ "id": "m2", "content": "later", "timestamp": 42 })
        );
    }

    #[test]
    fn every_event_is_a_flat_payload_named_after_its_variant() {
        let peer_id = PeerId::from(Keypair::generate_ed25519().public());
        let events = vec![
            NetworkEvent::PeerDiscovered {
                peer_id,
                address: "/ip4/127.0.0.1/tcp/1".into(),
            },
            NetworkEvent::PeerConnected { peer_id },
            NetworkEvent::PeerDisconnected { peer_id },
            NetworkEvent::MessageReceived {
                peer_id,
                message_id: String::new(),
                message: String::new(),
            },
            NetworkEvent::ChannelMessage {
                topic: String::new(),
                peer_id,
                message: String::new(),
            },
            NetworkEvent::ListenAddrAdded {
                address: String::new(),
            },
            NetworkEvent::MessageDelivered {
                peer_id,
                message_id: String::new(),
            },
            NetworkEvent::FileReceived {
                peer_id,
                transfer_id: String::new(),
                message_id: String::new(),
                file_name: String::new(),
                file_path: String::new(),
                size: 0,
                mime_type: None,
                caption: String::new(),
            },
            NetworkEvent::FileTransferProgress {
                peer_id,
                transfer_id: String::new(),
                chunks_done: 0,
                total_chunks: 0,
            },
            NetworkEvent::FileTransferFailed {
                peer_id,
                transfer_id: String::new(),
                reason: String::new(),
            },
            NetworkEvent::FileTransferCompleted {
                peer_id,
                transfer_id: String::new(),
            },
            NetworkEvent::CallSignalReceived {
                peer_id,
                call_id: String::new(),
                signal_json: String::new(),
            },
            NetworkEvent::MailboxPublished {
                peer_id,
                message_ids: Vec::new(),
            },
            NetworkEvent::MailboxMessagesReceived {
                peer_id,
                messages: Vec::new(),
            },
            NetworkEvent::MailboxDeliveryConfirmed {
                peer_id,
                message_ids: Vec::new(),
            },
            NetworkEvent::MessagesRead {
                peer_id,
                message_ids: Vec::new(),
            },
            NetworkEvent::DhtReady,
            NetworkEvent::RelayReserved {
                relay_peer_id: peer_id,
                renewed: false,
            },
            NetworkEvent::PeerConnectedViaRelay { peer_id },
        ];
        let mut names: Vec<&str> = events.iter().map(|event| event.name()).collect();
        names.sort_unstable();
        // One subscription name per event: two events sharing a name would mix up their payloads.
        assert_eq!(names.iter().collect::<HashSet<_>>().len(), names.len());
        assert!(names.contains(&"call-signal") && names.contains(&"message-received"));

        for event in events {
            let payload = serde_json::to_value(&event).unwrap();
            let name = event.name();
            // Fields sit at the top level: there is no `{ "Variant": { ... } }` wrapper.
            assert!(payload["type"].is_string(), "{name}");
            // Every event about a peer says which one; the two network-wide ones do not.
            if payload.get("peer_id").is_some() {
                assert_eq!(
                    payload["peer_id"],
                    serde_json::json!(peer_id.to_string()),
                    "{name}"
                );
            }
        }
    }

    // ── Two real nodes in one process ─────────────────────────────────────────
    //
    // No bootstrap nodes: the nodes only know each other, through the address they listen on.

    struct Node {
        command_tx: mpsc::Sender<NetworkCommand>,
        events: broadcast::Receiver<NetworkEvent>,
        task: tokio::task::JoinHandle<()>,
        address: Multiaddr,
        peer_id: PeerId,
        identity: Identity,
        storage: Arc<Storage>,
    }

    fn temp_config(dir: &std::path::Path) -> NetworkConfig {
        NetworkConfig {
            kad_store_dir: dir.join("kad"),
            downloads_dir: dir.join("downloads"),
            bootstrap_nodes: vec![],
            lan_discovery: true,
        }
    }

    async fn wait_event(
        events: &mut broadcast::Receiver<NetworkEvent>,
        is_expected: impl Fn(&NetworkEvent) -> bool,
    ) -> NetworkEvent {
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(30), events.recv())
                .await
                .expect("timed out waiting for a network event")
                .expect("event channel closed");
            if is_expected(&event) {
                return event;
            }
        }
    }

    impl Node {
        /// Starts a node with a fresh identity and empty storage.
        async fn start() -> (tempfile::TempDir, Self) {
            let dir = tempfile::tempdir().unwrap();
            let identity = Identity::generate();
            let node = Self::start_in(dir.path(), identity).await;
            (dir, node)
        }

        async fn start_in(dir: &std::path::Path, identity: Identity) -> Self {
            let storage = Arc::new(Storage::new(&dir.join("db")).unwrap());
            let mut network =
                P2PNetwork::new(&identity, storage.clone(), temp_config(dir)).unwrap();
            network.listen("/ip4/127.0.0.1/tcp/0").unwrap();
            let command_tx = network.command_sender();
            let mut events = network.event_receiver();
            let task = tokio::spawn(async move {
                network.run().await.unwrap();
            });
            let address = match wait_event(&mut events, |event| {
                matches!(event, NetworkEvent::ListenAddrAdded { .. })
            })
            .await
            {
                NetworkEvent::ListenAddrAdded { address } => address.parse().unwrap(),
                _ => unreachable!("filtered by the predicate"),
            };
            Self {
                command_tx,
                events,
                task,
                address,
                peer_id: *identity.peer_id(),
                identity,
                storage,
            }
        }

        /// Stops the node; its storage and identity stay in `dir`.
        async fn stop(&mut self) {
            self.command_tx
                .send(NetworkCommand::Shutdown)
                .await
                .unwrap();
            (&mut self.task).await.unwrap();
        }

        async fn send(&self, command: NetworkCommand) {
            self.command_tx.send(command).await.unwrap();
        }

        async fn send_text(&self, to: PeerId, message: &str) {
            self.send(NetworkCommand::SendMessage {
                peer_id: to,
                message: message.to_string(),
            })
            .await;
        }

        async fn connect_to(&self, other: &Node) {
            self.send(NetworkCommand::Dial {
                address: other.address.clone(),
            })
            .await;
        }

        async fn await_event(
            &mut self,
            is_expected: impl Fn(&NetworkEvent) -> bool,
        ) -> NetworkEvent {
            wait_event(&mut self.events, is_expected).await
        }

        fn history(&self, chat: &PeerId) -> Vec<StoredMessage> {
            self.storage.get_messages(&chat.to_string(), 100).unwrap()
        }
    }

    async fn expect_peer_connected(node: &mut Node, peer: &Node) {
        let expected = peer.peer_id;
        node.await_event(|event| matches!(event, NetworkEvent::PeerConnected { peer_id } if *peer_id == expected)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_is_read_only_once_the_recipient_opens_the_conversation() {
        let (_alice_dir, mut alice) = Node::start().await;
        let (_bob_dir, mut bob) = Node::start().await;
        alice.connect_to(&bob).await;
        expect_peer_connected(&mut alice, &bob).await;

        alice.send_text(bob.peer_id, "hello bob").await;
        let NetworkEvent::MessageDelivered { message_id, .. } = alice
            .await_event(|event| matches!(event, NetworkEvent::MessageDelivered { .. }))
            .await
        else {
            panic!("expected a delivery confirmation");
        };
        bob.await_event(|event| matches!(event, NetworkEvent::MessageReceived { .. }))
            .await;

        // Stored on Bob's device is all that the sender knows at this point.
        assert_eq!(
            alice.history(&bob.peer_id)[0].delivery_status,
            status::DELIVERED
        );

        // Bob opens the conversation, then opens it again once it is already read.
        bob.send(NetworkCommand::MarkRead {
            peer_id: alice.peer_id,
        })
        .await;
        bob.send(NetworkCommand::MarkRead {
            peer_id: alice.peer_id,
        })
        .await;
        let NetworkEvent::MessagesRead {
            peer_id,
            message_ids,
        } = alice
            .await_event(|event| matches!(event, NetworkEvent::MessagesRead { .. }))
            .await
        else {
            panic!("expected a read receipt");
        };
        assert_eq!(
            (peer_id, message_ids),
            (bob.peer_id, vec![message_id.clone()])
        );
        assert_eq!(alice.history(&bob.peer_id)[0].delivery_status, status::READ);

        // The receipt was confirmed on Bob's side, and the second open had nothing left to report.
        wait_until(|| {
            bob.storage
                .get_pending_read_receipts(&alice.peer_id.to_string())
                .map(|ids| ids.is_empty())
                .unwrap_or(false)
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let repeated = std::iter::from_fn(|| alice.events.try_recv().ok())
            .any(|event| matches!(event, NetworkEvent::MessagesRead { .. }));
        assert!(!repeated, "an already read message was reported again");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_peer_is_announced_to_the_ui_only_once_it_is_a_contact() {
        let (_alice_dir, mut alice) = Node::start().await;
        let (_bob_dir, bob) = Node::start().await;
        alice.connect_to(&bob).await;
        expect_peer_connected(&mut alice, &bob).await;

        // The UI reloads its contact list on this event, so the contact has to exist by then.
        let contacts = alice.storage.get_contacts().unwrap();
        assert!(
            contacts
                .iter()
                .any(|contact| contact.peer_id == bob.peer_id.to_string() && !contact.is_manual),
            "peer is not in the contacts yet: {contacts:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn text_message_is_delivered_encrypted_and_confirmed() {
        let (_alice_dir, mut alice) = Node::start().await;
        let (_bob_dir, mut bob) = Node::start().await;
        alice.connect_to(&bob).await;
        expect_peer_connected(&mut alice, &bob).await;

        alice.send_text(bob.peer_id, "hello bob").await;
        let NetworkEvent::MessageDelivered {
            peer_id,
            message_id,
        } = alice
            .await_event(|event| matches!(event, NetworkEvent::MessageDelivered { .. }))
            .await
        else {
            panic!("expected a delivery confirmation");
        };
        let NetworkEvent::MessageReceived {
            peer_id: sender,
            message_id: received_id,
            message,
        } = bob
            .await_event(|event| matches!(event, NetworkEvent::MessageReceived { .. }))
            .await
        else {
            panic!("expected a received message");
        };

        assert_eq!(
            (peer_id, sender, received_id, message),
            (
                bob.peer_id,
                alice.peer_id,
                message_id.clone(),
                "hello bob".to_string()
            )
        );
        // Delivered means "stored on the other side": the queue is empty and both histories agree.
        assert!(
            alice
                .storage
                .get_pending_messages(&bob.peer_id.to_string())
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            alice.history(&bob.peer_id)[0].delivery_status,
            status::DELIVERED
        );
        assert_eq!(bob.history(&alice.peer_id)[0].content, "hello bob");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_is_transferred_with_its_bytes_intact() {
        let (alice_dir, mut alice) = Node::start().await;
        let (bob_dir, mut bob) = Node::start().await;
        alice.connect_to(&bob).await;
        expect_peer_connected(&mut alice, &bob).await;

        let path = alice_dir.path().join("photo.bin");
        let bytes: Vec<u8> = (0..FILE_CHUNK_SIZE as u64 * 2 + 1234)
            .map(|i| (i * 7 % 256) as u8)
            .collect();
        std::fs::write(&path, &bytes).unwrap();
        alice
            .send(NetworkCommand::SendFile {
                peer_id: bob.peer_id,
                file_path: path.clone(),
                caption: "look".into(),
            })
            .await;

        let NetworkEvent::FileTransferCompleted {
            peer_id,
            transfer_id,
        } = alice
            .await_event(|event| matches!(event, NetworkEvent::FileTransferCompleted { .. }))
            .await
        else {
            panic!("expected a completed transfer");
        };
        assert_eq!(peer_id, bob.peer_id);
        let NetworkEvent::FileReceived {
            file_path,
            message_id,
            ..
        } = bob
            .await_event(|event| matches!(event, NetworkEvent::FileReceived { .. }))
            .await
        else {
            panic!("expected a received file");
        };

        // Saved under the downloads directory of the recipient, with its original bytes.
        assert!(file_path.starts_with(bob_dir.path().join("downloads").to_str().unwrap()));
        assert_eq!(std::fs::read(&file_path).unwrap(), bytes);
        let message = &bob.history(&alice.peer_id)[0];
        assert_eq!(
            (message.content.as_str(), message.id.as_str()),
            ("look", message_id.as_str())
        );
        assert_eq!(
            alice
                .storage
                .get_file_transfer(&transfer_id)
                .unwrap()
                .unwrap()
                .status,
            status::COMPLETED
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn messages_sent_while_the_peer_is_away_are_delivered_after_a_restart() {
        let (alice_dir, mut alice) = Node::start().await;
        let (bob_dir, mut bob) = Node::start().await;
        alice.connect_to(&bob).await;
        expect_peer_connected(&mut alice, &bob).await;

        bob.stop().await;
        let bob_id = bob.peer_id;
        alice.await_event(|event| matches!(event, NetworkEvent::PeerDisconnected { peer_id } if *peer_id == bob_id)).await;

        alice.send_text(bob.peer_id, "first").await;
        alice.send_text(bob.peer_id, "second").await;
        // They wait in the queue; nothing claims they were delivered.
        let to = bob.peer_id;
        wait_until(|| {
            alice
                .storage
                .get_pending_messages(&to.to_string())
                .map(|pending| pending.len() == 2)
                .unwrap_or(false)
        })
        .await;
        let queued: Vec<String> = alice
            .history(&bob.peer_id)
            .iter()
            .map(|message| message.delivery_status.clone())
            .collect();
        assert_eq!(queued, [status::QUEUED, status::QUEUED]);
        assert_eq!(
            alice
                .storage
                .get_pending_messages(&bob.peer_id.to_string())
                .unwrap()
                .len(),
            2
        );

        // Both apps are restarted: the queue, and the keys needed to decrypt, come from disk.
        alice.stop().await;
        let alice_id = alice.peer_id;
        let (alice_identity, bob_identity) = (alice.identity.clone(), bob.identity.clone());
        // The old nodes still hold their databases open: drop them before reopening.
        drop(alice);
        drop(bob);
        let mut alice = Node::start_in(alice_dir.path(), alice_identity).await;
        let bob = Node::start_in(bob_dir.path(), bob_identity).await;
        alice.connect_to(&bob).await;

        let mut confirmed = Vec::new();
        for _ in 0..2 {
            let NetworkEvent::MessageDelivered { message_id, .. } = alice
                .await_event(|event| matches!(event, NetworkEvent::MessageDelivered { .. }))
                .await
            else {
                panic!("expected a delivery confirmation");
            };
            confirmed.push(message_id);
        }
        assert!(
            confirmed
                .iter()
                .all(|message_id| alice.storage.message_exists(message_id).unwrap())
        );

        let history = bob.history(&alice_id);
        let contents: Vec<&str> = history
            .iter()
            .map(|message| message.content.as_str())
            .collect();
        assert_eq!(contents, ["first", "second"]);
        assert!(
            history
                .iter()
                .all(|message| confirmed.contains(&message.id))
        );
        assert!(
            alice
                .storage
                .get_pending_messages(&bob.peer_id.to_string())
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_queued_for_an_absent_peer_is_sent_when_it_connects() {
        let (alice_dir, mut alice) = Node::start().await;
        let (_bob_dir, mut bob) = Node::start().await;

        let path = alice_dir.path().join("later.txt");
        std::fs::write(&path, b"better late than never").unwrap();
        let queued_path = path.clone();
        let to = bob.peer_id;
        alice
            .send(NetworkCommand::SendFile {
                peer_id: to,
                file_path: queued_path,
                caption: String::new(),
            })
            .await;
        // Give the command time to land in the queue before the peer shows up.
        wait_until(|| {
            alice
                .storage
                .get_pending_file_transfers(&to.to_string())
                .map(|pending| pending.len() == 1)
                .unwrap_or(false)
        })
        .await;

        alice.connect_to(&bob).await;
        alice
            .await_event(|event| matches!(event, NetworkEvent::FileTransferCompleted { .. }))
            .await;
        let NetworkEvent::FileReceived { file_path, .. } = bob
            .await_event(|event| matches!(event, NetworkEvent::FileReceived { .. }))
            .await
        else {
            panic!("expected a received file");
        };
        assert_eq!(
            std::fs::read(&file_path).unwrap(),
            b"better late than never"
        );
        assert!(
            alice
                .storage
                .get_pending_file_transfers(&to.to_string())
                .unwrap()
                .is_empty()
        );
    }

    /// State changes that emit no event (a file being queued) are observed through storage.
    async fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !condition() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for the state to change"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn keys_learned_earlier_are_usable_after_a_restart() {
        // Alice and Bob exchanged keys in an earlier run; Alice restarts and has Bob's key on disk.
        let alice_identity =
            Identity::from_keypair(Keypair::generate_ed25519()).with_x25519_secret([9u8; 32]);
        let bob_peer = PeerId::from(Keypair::generate_ed25519().public());
        let mut bob_keys = MessageEncryption::new(bob_peer, Some([7u8; 32]));
        let alice_peer = *alice_identity.peer_id();
        bob_keys
            .add_peer(
                alice_peer,
                &MessageEncryption::new(alice_peer, Some([9u8; 32])).public_key(),
            )
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(Storage::new(&dir.path().join("db")).unwrap());
        storage
            .save_peer_key(
                &bob_peer,
                &MessageEncryption::new(bob_peer, Some([7u8; 32])).public_key(),
            )
            .unwrap();
        let network = P2PNetwork::new(&alice_identity, storage, temp_config(dir.path())).unwrap();

        // No live key exchange needed: mail Bob left while Alice was away is readable at once.
        let ciphertext = bob_keys
            .encrypt(&alice_peer, b"while you were away", b"m1")
            .unwrap();
        assert_eq!(
            network
                .encryption
                .decrypt(&bob_peer, &ciphertext, b"m1")
                .unwrap(),
            b"while you were away"
        );
        assert_eq!(
            network.encryption.outbox_key(&bob_peer).unwrap(),
            bob_keys.inbox_key(&alice_peer).unwrap()
        );
    }

    #[tokio::test]
    async fn the_whole_queue_goes_into_one_mailbox_record() {
        // The record used to hold only the newest message, so each one overwrote the previous in the DHT.
        let dir = tempfile::tempdir().unwrap();
        let alice_identity =
            Identity::from_keypair(Keypair::generate_ed25519()).with_x25519_secret([9u8; 32]);
        let bob_peer = PeerId::from(Keypair::generate_ed25519().public());
        let storage = Arc::new(Storage::new(&dir.path().join("db")).unwrap());
        let mut network =
            P2PNetwork::new(&alice_identity, storage, temp_config(dir.path())).unwrap();
        network
            .establish_keys(
                bob_peer,
                &MessageEncryption::new(bob_peer, Some([7u8; 32])).public_key(),
            )
            .unwrap();

        for (message_id, content) in [("m1", "first"), ("m2", "second")] {
            network
                .storage
                .save_pending_message(&bob_peer.to_string(), 1, content, message_id)
                .unwrap();
        }
        network.publish_mailbox(&bob_peer);

        let published: Vec<(PeerId, Vec<String>)> =
            network.pending_mailbox_puts.values().cloned().collect();
        assert_eq!(published.len(), 1);
        let (recipient, message_ids) = &published[0];
        assert_eq!((*recipient, message_ids.len()), (bob_peer, 2));
        assert!(message_ids.contains(&"m1".to_string()) && message_ids.contains(&"m2".to_string()));
    }

    #[tokio::test]
    async fn a_peer_with_a_bad_or_unknown_key_establishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let identity = Identity::generate();
        let storage = Arc::new(Storage::new(&dir.path().join("db")).unwrap());
        let mut network = P2PNetwork::new(&identity, storage, temp_config(dir.path())).unwrap();
        let peer = PeerId::from(Keypair::generate_ed25519().public());

        assert!(network.establish_keys(peer, &[1u8; 16]).is_none());
        // u = 1 is the neutral element: a key exchange with it must be refused.
        let mut neutral = [0u8; 32];
        neutral[0] = 1;
        assert!(network.establish_keys(peer, &neutral).is_none());
        assert!(!network.encryption.has_peer(&peer));
        assert!(network.storage.get_contacts().unwrap().is_empty());

        // Only a peer that completed the exchange becomes a contact: random DHT nodes never do.
        let public_key = MessageEncryption::new(peer, None).public_key();
        assert!(network.establish_keys(peer, &public_key).is_some());
        assert_eq!(
            network.storage.peer_keys().unwrap(),
            vec![(peer, public_key)]
        );
        assert_eq!(network.storage.get_contacts().unwrap().len(), 1);
    }
}

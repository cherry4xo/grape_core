use crate::network::{NetworkCommand, NetworkEvent, NetworkStatus};
use crate::storage::{Storage, status};
use anyhow::Result;
use libp2p::{Multiaddr, PeerId};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{broadcast, mpsc};
use tracing::error;

const HELP: &str = "\nVideoCalls CLI
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
Commands:
  peers                                 - List connected peers
  send <peer_id|name> <msg>             - Send message to peer
  sendfile <peer|name> <path> [caption] - Send a file to peer
  dial <multiaddr>                      - Connect to peer
  history <peer_id|name> [limit]        - View chat history (default 20)
  search <query> [limit]                - Search messages (default 50)
  contacts                              - List manual contacts
  strangers                             - List peers met but not added to contacts
  contact add <peer_id> [name]          - Add/update contact
  contact rename <peer_id|name> <name>  - Rename contact
  contact remove <peer_id|name>         - Remove contact
  channel subscribe <topic>             - Subscribe to channel
  channel unsubscribe <topic>           - Unsubscribe from channel
  channel publish <topic> <msg>         - Publish to channel
  channel list                          - List subscribed channels
  bootstrap                             - Trigger DHT bootstrap
  findpeer <peer_id>                    - Look a peer up in the DHT
  dht                                   - Show DHT routing table stats
  nat                                   - Show how the NAT status is reported
  identity                              - Show where your PeerId is printed
  help                                  - Show this help
  quit                                  - Exit
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━";

/// One line telling the user how this device is attached to the network.
fn describe(status: NetworkStatus) -> String {
    match (
        status.has_bootstrap_nodes,
        status.dht_ready,
        status.relay_reserved,
    ) {
        (false, ..) => {
            "🌐 Local network only: set VIDEOCALLS_BOOTSTRAP to reach peers over the internet"
                .to_string()
        }
        (true, false, _) => "⏳ Connecting to the network node…".to_string(),
        (true, true, false) => "🌍 In the network; not reachable through a relay".to_string(),
        (true, true, true) => "🌍 In the network; reachable through a relay".to_string(),
    }
}

/// First characters of an id, for display: never panics on a short id.
fn short(id: &str) -> &str {
    let end = id
        .char_indices()
        .nth(8)
        .map_or(id.len(), |(index, _)| index);
    &id[..end]
}

pub struct CLI {
    command_tx: mpsc::Sender<NetworkCommand>,
    event_rx: broadcast::Receiver<NetworkEvent>,
    storage: Arc<Storage>,
}

impl CLI {
    pub fn new(
        command_tx: mpsc::Sender<NetworkCommand>,
        event_rx: broadcast::Receiver<NetworkEvent>,
        storage: Arc<Storage>,
    ) -> Self {
        Self {
            command_tx,
            event_rx,
            storage,
        }
    }

    /// Форматирует peer_id с именем контакта, если оно есть
    fn format_peer(&self, peer_id: &PeerId) -> String {
        match self.storage.get_contact(peer_id) {
            Ok(Some(contact)) => {
                if let Some(name) = contact.name {
                    format!("{} ({})", name, peer_id)
                } else {
                    peer_id.to_string()
                }
            }
            _ => peer_id.to_string(),
        }
    }

    /// Резолвит имя или peer_id в PeerId
    fn resolve_peer(&self, input: &str) -> Result<PeerId> {
        // Попробовать распарсить как PeerId
        match input.parse::<PeerId>() {
            Ok(pid) => Ok(pid),
            Err(_) => {
                // Если не PeerId, то искать по имени контакта
                match self.storage.find_contact_by_name(input) {
                    Ok(Some(contact)) => contact.peer_id.parse::<PeerId>().map_err(|_| {
                        anyhow::anyhow!("Invalid PeerId stored for contact: {}", input)
                    }),
                    Ok(None) => Err(anyhow::anyhow!(
                        "Contact not found: {}. Use PeerId or add contact first.",
                        input
                    )),
                    Err(e) => Err(anyhow::anyhow!("Failed to search contacts: {:?}", e)),
                }
            }
        }
    }

    /// Reads commands until stdin closes or the user quits.
    pub async fn run(&mut self) -> Result<()> {
        println!("{HELP}");

        let stdin = tokio::io::stdin();
        let mut reader = BufReader::new(stdin).lines();

        loop {
            tokio::select! {
                line = reader.next_line() => {
                    match line{
                        Ok(Some(line)) => {
                            match self.handle_command(&line).await {
                                Ok(quit) if quit => break,
                                Ok(_) => {}
                                Err(e) => error!("Command error: {}", e),
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            error!("Failed to read line: {}", e);
                            break;
                        }
                    }
                }

                event = self.event_rx.recv() => {
                    match event {
                        Ok(event) => self.handle_event(event),
                        Err(broadcast::error::RecvError::Closed) => break,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            error!("Event receiver lagged by {} messages", n);
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Returns `true` when the user asked to quit.
    async fn handle_command(&self, line: &str) -> Result<bool> {
        let parts: Vec<&str> = line.split_whitespace().collect();

        if parts.is_empty() {
            return Ok(false);
        }

        match parts[0] {
            "help" => println!("{HELP}\n"),

            "peers" => {
                self.command_tx.send(NetworkCommand::GetPeers).await?;
            }

            "send" => {
                if parts.len() < 3 {
                    println!("Usage: send <peer_id|name> <message>");
                    return Ok(false);
                }

                let peer_id = self.resolve_peer(parts[1])?;
                let message = parts[2..].join(" ");

                self.command_tx
                    .send(NetworkCommand::SendMessage { peer_id, message })
                    .await?;
            }

            "dial" => {
                if parts.len() < 2 {
                    println!("Usage: dial <multiaddr>");
                    return Ok(false);
                }

                let address: Multiaddr = parts[1]
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Invalid Multiaddr"))?;

                self.command_tx
                    .send(NetworkCommand::Dial { address })
                    .await?;
            }

            "identity" => {
                println!("Listening addresses and your PeerId are in the log lines above");
            }

            "quit" | "exit" => {
                self.command_tx.send(NetworkCommand::Shutdown).await?;
                println!("👋 Goodbye!");
                return Ok(true);
            }

            "channel" => {
                if parts.len() < 2 {
                    println!("Usage:");
                    println!("  channel subscribe <topic>");
                    println!("  channel unsubscribe <topic>");
                    println!("  channel publish <topic> <message>");
                    println!("  channel list");
                    return Ok(false);
                }

                match parts[1] {
                    "subscribe" => {
                        if parts.len() < 3 {
                            println!("Usage: channel subscribe <topic>");
                            return Ok(false);
                        }
                        let topic = parts[2];
                        self.command_tx
                            .send(NetworkCommand::SubscribeChannel {
                                topic: topic.to_string(),
                            })
                            .await?;
                    }
                    "unsubscribe" => {
                        if parts.len() < 3 {
                            println!("Usage: channel unsubscribe <topic>");
                            return Ok(false);
                        }
                        let topic = parts[2];
                        self.command_tx
                            .send(NetworkCommand::UnsubscribeChannel {
                                topic: topic.to_string(),
                            })
                            .await?;
                    }
                    "publish" => {
                        if parts.len() < 4 {
                            println!("Usage: channel publish <topic> <message>");
                            return Ok(false);
                        }
                        let topic = parts[2];
                        let message = parts[3..].join(" ");
                        self.command_tx
                            .send(NetworkCommand::PublishToChannel {
                                topic: topic.to_string(),
                                message,
                            })
                            .await?;
                    }
                    "list" => {
                        self.command_tx.send(NetworkCommand::ListChannels).await?;
                    }
                    _ => {
                        println!("Unknown channel command: {}", parts[1]);
                    }
                }
            }

            "history" => {
                if parts.len() < 2 {
                    println!("Usage: history <peer_id|name> [limit]");
                    return Ok(false);
                }

                let peer_id = self.resolve_peer(parts[1])?;

                let limit = if parts.len() >= 3 {
                    parts[2].parse().unwrap_or(20)
                } else {
                    20
                };

                let peer_display = self.format_peer(&peer_id);

                match self.storage.get_messages(&peer_id.to_string(), limit) {
                    Ok(messages) => {
                        if messages.is_empty() {
                            println!("\n📭 No messages found with {}\n", peer_display);
                        } else {
                            println!(
                                "\n📜 Chat history with {} (last {} messages):",
                                peer_display,
                                messages.len()
                            );
                            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

                            for msg in messages {
                                let timestamp = chrono::DateTime::from_timestamp(msg.timestamp, 0)
                                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                                    .unwrap_or_else(|| "Unknown".to_string());

                                let status_icon = if msg.is_outgoing {
                                    match msg.delivery_status.as_str() {
                                        status::QUEUED => " ⏳",
                                        status::DHT_PENDING => " ☁",
                                        status::SENT => " ✓",
                                        status::DELIVERED => " ✓✓",
                                        _ => "",
                                    }
                                } else {
                                    ""
                                };
                                let direction = if msg.is_outgoing { "→" } else { "←" };

                                let sender_display =
                                    if let Ok(sender_peer) = msg.sender.parse::<PeerId>() {
                                        self.format_peer(&sender_peer)
                                    } else {
                                        msg.sender.clone()
                                    };

                                println!(
                                    "[{}] {} {}: {}{}",
                                    timestamp, direction, sender_display, msg.content, status_icon
                                );
                            }

                            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
                        }
                    }
                    Err(e) => {
                        println!("❌ Failed to get history: {:?}", e);
                    }
                }
            }

            "contacts" => match self.storage.get_contacts() {
                Ok(contacts) => {
                    let manual: Vec<_> = contacts.iter().filter(|c| c.is_manual).collect();
                    if manual.is_empty() {
                        println!("\n📭 No contacts found\n");
                    } else {
                        println!("\n👥 Contacts ({}):", manual.len());
                        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                        for contact in manual {
                            let name = contact.name.as_deref().unwrap_or("Unknown");
                            let last_seen = contact
                                .last_seen
                                .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
                                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                                .unwrap_or_else(|| "Never".to_string());
                            println!(
                                "  {} | {} | Last seen: {}",
                                contact.peer_id, name, last_seen
                            );
                        }
                        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
                    }
                }
                Err(e) => println!("❌ Failed to get contacts: {:?}", e),
            },

            "strangers" => match self.storage.get_contacts() {
                Ok(contacts) => {
                    let strangers: Vec<_> = contacts.iter().filter(|c| !c.is_manual).collect();
                    if strangers.is_empty() {
                        println!("\n📭 No strangers seen yet\n");
                    } else {
                        println!("\n👤 Strangers ({}):", strangers.len());
                        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
                        for contact in strangers {
                            let last_seen = contact
                                .last_seen
                                .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
                                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                                .unwrap_or_else(|| "Never".to_string());
                            println!("  {} | Last seen: {}", contact.peer_id, last_seen);
                        }
                        println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
                    }
                }
                Err(e) => println!("❌ Failed to get strangers: {:?}", e),
            },

            "contact" => {
                if parts.len() < 2 {
                    println!("Usage:");
                    println!("  contact add <peer_id> [name]");
                    println!("  contact remove <peer_id>");
                    return Ok(false);
                }

                match parts[1] {
                    "add" => {
                        if parts.len() < 3 {
                            println!("Usage: contact add <peer_id|name> [new_name]");
                            return Ok(false);
                        }

                        let peer_id = self.resolve_peer(parts[2])?;

                        let name = if parts.len() >= 4 {
                            Some(parts[3..].join(" "))
                        } else {
                            None
                        };

                        let contact = crate::storage::Contact {
                            peer_id: peer_id.to_string(),
                            name,
                            last_seen: Some(chrono::Utc::now().timestamp()),
                            is_manual: true,
                        };

                        match self.storage.save_contact(&contact) {
                            Ok(_) => {
                                let display = self.format_peer(&peer_id);
                                println!("✅ Contact saved: {}", display);
                            }
                            Err(e) => {
                                println!("❌ Failed to save contact: {:?}", e);
                            }
                        }
                    }
                    "rename" => {
                        if parts.len() < 4 {
                            println!("Usage: contact rename <peer_id|name> <new_name>");
                            return Ok(false);
                        }

                        let peer_id = self.resolve_peer(parts[2])?;
                        let new_name = parts[3..].join(" ");

                        match self.storage.get_contact(&peer_id) {
                            Ok(Some(mut contact)) => {
                                contact.name = Some(new_name.clone());
                                match self.storage.save_contact(&contact) {
                                    Ok(_) => println!("✅ Contact renamed to: {}", new_name),
                                    Err(e) => println!("❌ Failed to rename contact: {:?}", e),
                                }
                            }
                            Ok(None) => println!("❌ Contact not found: {}", parts[2]),
                            Err(e) => println!("❌ Failed to get contact: {:?}", e),
                        }
                    }
                    "remove" => {
                        if parts.len() < 3 {
                            println!("Usage: contact remove <peer_id|name>");
                            return Ok(false);
                        }

                        let peer_id = self.resolve_peer(parts[2])?;

                        match self.storage.remove_contact(&peer_id) {
                            Ok(_) => {
                                println!("✅ Contact removed: {}", peer_id);
                            }
                            Err(e) => {
                                println!("❌ Failed to remove contact: {:?}", e);
                            }
                        }
                    }
                    _ => {
                        println!("Unknown contact command: {}", parts[1]);
                    }
                }
            }
            "search" => {
                if parts.len() < 2 {
                    println!("Usage: search <query> [limit]");
                    return Ok(false);
                }

                let query = parts[1];
                let limit = if parts.len() >= 3 {
                    parts[2].parse().unwrap_or(50)
                } else {
                    50
                };

                match self.storage.search_messages(query, limit) {
                    Ok(messages) => {
                        if messages.is_empty() {
                            println!("\n📭 No messages found for query: '{}'\n", query);
                        } else {
                            println!(
                                "\n🔍 Search results for '{}' ({} messages):",
                                query,
                                messages.len()
                            );
                            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");

                            for msg in messages {
                                let timestamp = chrono::DateTime::from_timestamp(msg.timestamp, 0)
                                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                                    .unwrap_or_else(|| "Unknown".to_string());

                                let direction = if msg.is_outgoing { "→" } else { "←" };

                                // Форматировать chat_id и sender с именами
                                let chat_display =
                                    if let Ok(chat_peer) = msg.chat_id.parse::<PeerId>() {
                                        self.format_peer(&chat_peer)
                                    } else {
                                        msg.chat_id.clone()
                                    };

                                let sender_display =
                                    if let Ok(sender_peer) = msg.sender.parse::<PeerId>() {
                                        self.format_peer(&sender_peer)
                                    } else {
                                        msg.sender.clone()
                                    };

                                println!(
                                    "[{}] {} {} | {}: {}",
                                    timestamp, direction, chat_display, sender_display, msg.content
                                );
                            }

                            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");
                        }
                    }
                    Err(e) => {
                        println!("❌ Failed to search messages: {:?}", e);
                    }
                }
            }
            "bootstrap" => {
                println!("🚀 Triggering DHT bootstrap...");
                self.command_tx.send(NetworkCommand::Bootstrap).await?;
            }
            "findpeer" => {
                if parts.len() < 2 {
                    println!("Usage: findpeer <peer_id>");
                    return Ok(false);
                }

                let peer_id: PeerId = parts[1]
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Invalid PeerId"))?;

                println!("🔍 Searching for peer {} in DHT...", peer_id);
                self.command_tx
                    .send(NetworkCommand::FindPeer { peer_id })
                    .await?;
            }
            "dht" => {
                println!("📊 Fetching DHT routing table stats...");
                self.command_tx.send(NetworkCommand::GetDhtStats).await?;
            }
            "nat" => {
                println!("🌐 NAT status changes appear in the log as 'NAT status changed'");
            }
            "sendfile" => {
                if parts.len() < 3 {
                    println!("Usage: sendfile <peer_id|name> <path> [caption]");
                    return Ok(false);
                }
                let peer_id = self.resolve_peer(parts[1])?;
                let file_path = std::path::PathBuf::from(parts[2]);
                if !file_path.exists() {
                    println!("❌ File not found: {}", parts[2]);
                    return Ok(false);
                }
                let caption = if parts.len() > 3 {
                    parts[3..].join(" ")
                } else {
                    String::new()
                };
                println!("📤 Sending file: {}", parts[2]);
                self.command_tx
                    .send(NetworkCommand::SendFile {
                        peer_id,
                        file_path,
                        caption,
                    })
                    .await?;
            }
            _ => {
                println!(
                    "Unknown command: {}. Type 'help' for available commands.",
                    parts[0]
                );
            }
        }

        Ok(false)
    }

    fn handle_event(&self, event: NetworkEvent) {
        match event {
            NetworkEvent::MessageReceived {
                peer_id, message, ..
            } => {
                println!(
                    "\n💬 Message from {}: {}\n",
                    self.format_peer(&peer_id),
                    message
                );
            }
            NetworkEvent::PeerConnected { peer_id } => {
                println!("\n✅ Peer connected: {}\n", self.format_peer(&peer_id));
            }
            NetworkEvent::PeerDisconnected { peer_id } => {
                println!("\n❌ Peer disconnected: {}\n", self.format_peer(&peer_id));
            }
            NetworkEvent::PeerDiscovered { peer_id, address } => {
                println!(
                    "\n🔍 Peer discovered: {} at {}\n",
                    self.format_peer(&peer_id),
                    address
                );
            }
            NetworkEvent::ListenAddrAdded { address } => {
                println!("\n📡 Listening on: {address}\n");
            }
            NetworkEvent::ChannelMessage {
                topic,
                peer_id,
                message,
            } => {
                println!(
                    "\n📢 Channel [{topic}] from {}: {}\n",
                    self.format_peer(&peer_id),
                    message
                );
            }
            NetworkEvent::MessageDelivered {
                peer_id,
                message_id,
            } => {
                println!(
                    "\n✓✓ Message {} delivered to {}\n",
                    short(&message_id),
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::FileReceived {
                peer_id,
                file_name,
                file_path,
                size,
                ..
            } => {
                println!(
                    "\n📎 File received from {}: {file_name} ({size} bytes)\n   Saved to: {file_path}\n",
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::FileTransferProgress {
                peer_id,
                transfer_id,
                chunks_done,
                total_chunks,
            } => {
                let pct = if total_chunks > 0 {
                    (chunks_done as f32 / total_chunks as f32 * 100.0) as u32
                } else {
                    0
                };
                println!(
                    "\n📊 Transfer [{}] with {}: {pct}% ({chunks_done}/{total_chunks})\n",
                    short(&transfer_id),
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::FileTransferFailed {
                peer_id,
                transfer_id,
                reason,
            } => {
                println!(
                    "\n❌ Transfer [{}] with {} failed: {reason}\n",
                    short(&transfer_id),
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::FileTransferCompleted {
                peer_id,
                transfer_id,
            } => {
                println!(
                    "\n✅ Transfer [{}] with {} completed\n",
                    short(&transfer_id),
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::CallSignalReceived {
                peer_id, call_id, ..
            } => {
                println!(
                    "\n📞 Call signal from {} (id: {})\n",
                    self.format_peer(&peer_id),
                    short(&call_id)
                );
            }
            NetworkEvent::MailboxPublished {
                peer_id,
                message_ids,
            } => {
                println!(
                    "\n📬 Published {} message(s) to the DHT mailbox for {}\n",
                    message_ids.len(),
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::MailboxMessagesReceived { peer_id, messages } => {
                for message in messages {
                    println!(
                        "\n📬 Offline message from {}: {}\n",
                        self.format_peer(&peer_id),
                        message.content
                    );
                }
            }
            NetworkEvent::MailboxDeliveryConfirmed {
                peer_id,
                message_ids,
            } => {
                println!(
                    "\n📬 {} fetched {} mailbox message(s)\n",
                    self.format_peer(&peer_id),
                    message_ids.len()
                );
            }
            NetworkEvent::PeerConnectedViaRelay { peer_id } => {
                println!(
                    "\n🔌 Connected to {} through a relay\n",
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::RelayReserved {
                relay_peer_id,
                renewed,
            } => {
                println!(
                    "\n🔌 Reachable through relay {relay_peer_id} (reservation {})\n",
                    if renewed { "renewed" } else { "accepted" }
                );
            }
            NetworkEvent::DhtReady => {}
            NetworkEvent::NetworkStatus(status) => {
                println!("\n{}\n", describe(status));
            }
            NetworkEvent::PeerAddressFound { peer_id, .. } => {
                println!(
                    "\n🔍 {} found in the DHT, connecting\n",
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::PeerAddressNotFound { peer_id } => {
                println!(
                    "\n🔍 {} is not in the DHT: not online lately, or never announced\n",
                    self.format_peer(&peer_id)
                );
            }
            NetworkEvent::MessagesRead {
                peer_id,
                message_ids,
            } => {
                println!(
                    "\n👁 {} read {} message(s)\n",
                    self.format_peer(&peer_id),
                    message_ids.len()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids_do_not_panic_on_short_input() {
        assert_eq!(short("12D3KooWabcdef0123"), "12D3KooW");
        assert_eq!(short("12D3"), "12D3");
        assert_eq!(short(""), "");
    }
}

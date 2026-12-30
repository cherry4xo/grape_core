use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const MAILBOX_TTL_SECS: u64 = 86_400; // 24 hours
pub const MAILBOX_CHECK_INTERVAL_SECS: u64 = 300; // 5 minutes
/// Safety margin under the 64 KiB Kademlia record limit.
pub const MAILBOX_MAX_RECORD_SIZE: usize = 60 * 1024;

/// One queued message, encrypted end-to-end for the recipient.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MailboxEntry {
    pub message_id: String,
    pub encrypted_content: Vec<u8>,
    pub timestamp: i64,
}

/// Serializes the DHT record for a sender→recipient mailbox. The record holds every message
/// still queued for the recipient, so each republish carries the whole queue, never just the latest.
/// Entries that do not fit are dropped from the front (the oldest ones).
pub fn fit_record(entries: &mut Vec<MailboxEntry>) -> Result<Vec<u8>> {
    let mut data = bincode::serialize(entries)?;
    while data.len() > MAILBOX_MAX_RECORD_SIZE && entries.len() > 1 {
        entries.remove(0);
        data = bincode::serialize(entries)?;
    }
    if data.len() > MAILBOX_MAX_RECORD_SIZE {
        bail!(
            "A queued message does not fit a mailbox record: {} bytes (max {})",
            data.len(),
            MAILBOX_MAX_RECORD_SIZE
        );
    }
    Ok(data)
}

pub fn parse_record(data: &[u8]) -> Result<Vec<MailboxEntry>> {
    bincode::deserialize(data).context("Failed to deserialize mailbox record")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::MessageEncryption;
    use libp2p::{PeerId, identity::Keypair};

    fn entry(message_id: &str, size: usize) -> MailboxEntry {
        MailboxEntry {
            message_id: message_id.into(),
            encrypted_content: vec![0u8; size],
            timestamp: 0,
        }
    }

    #[test]
    fn record_roundtrip_keeps_order() {
        let entries = vec![entry("m1", 10), entry("m2", 20)];
        let data = fit_record(&mut entries.clone()).unwrap();
        assert_eq!(parse_record(&data).unwrap(), entries);
        // An empty queue is an empty record.
        assert_eq!(
            parse_record(&fit_record(&mut vec![]).unwrap()).unwrap(),
            vec![]
        );
    }

    #[test]
    fn oversize_queue_drops_the_oldest_entries() {
        let mut entries: Vec<MailboxEntry> =
            (0..10).map(|i| entry(&format!("m{i}"), 11_000)).collect();
        let data = fit_record(&mut entries).unwrap();
        assert!(data.len() <= MAILBOX_MAX_RECORD_SIZE);
        // 11 000-byte entries do not fit 60 KiB: 5 do.
        assert_eq!(
            entries
                .iter()
                .map(|e| e.message_id.as_str())
                .collect::<Vec<_>>(),
            ["m5", "m6", "m7", "m8", "m9"]
        );
        assert_eq!(parse_record(&data).unwrap(), entries);
    }

    #[test]
    fn single_oversized_entry_is_an_error() {
        let mut entries = vec![entry("big", MAILBOX_MAX_RECORD_SIZE)];
        assert!(fit_record(&mut entries).is_err());
    }

    #[test]
    fn garbage_record_is_rejected() {
        assert!(parse_record(&[0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn entries_survive_the_dht_trip_and_only_the_recipient_can_read_them() {
        let sender_id = PeerId::from(Keypair::generate_ed25519().public());
        let recipient_id = PeerId::from(Keypair::generate_ed25519().public());
        let mut sender = MessageEncryption::new(sender_id, None);
        let mut recipient = MessageEncryption::new(recipient_id, None);
        sender
            .add_peer(recipient_id, &recipient.public_key())
            .unwrap();
        recipient.add_peer(sender_id, &sender.public_key()).unwrap();

        let messages = [
            ("msg-1", "Hello from offline!"),
            ("msg-2", "Second message"),
        ];
        let entries: Vec<MailboxEntry> = messages
            .iter()
            .map(|(id, content)| MailboxEntry {
                message_id: id.to_string(),
                encrypted_content: sender
                    .encrypt(&recipient_id, content.as_bytes(), id.as_bytes())
                    .unwrap(),
                timestamp: 1000,
            })
            .collect();

        let stored = fit_record(&mut entries.clone()).unwrap();
        let received = parse_record(&stored).unwrap();
        assert_eq!(received.len(), 2);
        for (entry, (_, content)) in received.iter().zip(messages) {
            let plaintext = recipient
                .decrypt(
                    &sender_id,
                    &entry.encrypted_content,
                    entry.message_id.as_bytes(),
                )
                .unwrap();
            assert_eq!(plaintext, content.as_bytes());

            // A stranger holding only the sender's public key cannot decrypt.
            let mut stranger =
                MessageEncryption::new(PeerId::from(Keypair::generate_ed25519().public()), None);
            stranger.add_peer(sender_id, &sender.public_key()).unwrap();
            assert!(
                stranger
                    .decrypt(
                        &sender_id,
                        &entry.encrypted_content,
                        entry.message_id.as_bytes()
                    )
                    .is_err()
            );
        }

        // Only the recipient can locate the mailbox the sender publishes to.
        assert_eq!(
            sender.outbox_key(&recipient_id).unwrap(),
            recipient.inbox_key(&sender_id).unwrap()
        );
    }
}

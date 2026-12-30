use anyhow::{Context, Result};
use libp2p::PeerId;
use serde::{Deserialize, Serialize};
use sled::Db;
use std::path::Path;
use std::str::FromStr;
use tracing::warn;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessage {
    pub id: String,
    pub chat_id: String,
    pub sender: String,
    pub content: String,
    pub timestamp: i64,
    pub is_outgoing: bool,
    pub delivery_status: String,
    pub file_transfer_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Contact {
    pub peer_id: String,
    pub name: Option<String>,
    pub last_seen: Option<i64>,
    pub is_manual: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTransfer {
    pub id: String,
    pub chat_id: String,
    pub file_name: String,
    pub file_size: u64,
    pub total_chunks: u32,
    pub chunks_done: u32,
    pub local_path: Option<String>,
    pub is_outgoing: bool,
    pub status: String,
    pub timestamp: i64,
    pub mime_type: Option<String>,
}

/// Bump when the on-disk layout changes and extend [`Storage::migrate`].
const SCHEMA_VERSION: &[u8] = b"2";

// Every tree is keyed so that a chat / peer is a key prefix: lookups are prefix scans, never full scans.
const MESSAGES: &str = "messages";
const MESSAGE_INDEX: &str = "message_index";
const PENDING_MESSAGES: &str = "pending_messages";
const PENDING_FILES: &str = "pending_file_transfers";
const CONTACTS: &str = "contacts";
const FILE_TRANSFERS: &str = "file_transfers";
const OUTBOX: &str = "outbox";
const PEER_KEYS: &str = "peer_keys";
const PENDING_ACKS: &str = "pending_mailbox_acks";
const PENDING_READ_RECEIPTS: &str = "pending_read_receipts";

/// Statuses of outgoing messages and file transfers, as stored and as shown by the UI.
/// `delivered` means "stored on the other device"; only `read` means somebody looked at it.
pub mod status {
    pub const QUEUED: &str = "queued";
    pub const SENT: &str = "sent";
    pub const DHT_PENDING: &str = "dht_pending";
    pub const DELIVERED: &str = "delivered";
    pub const READ: &str = "read";
    pub const IN_PROGRESS: &str = "in_progress";
    pub const COMPLETED: &str = "completed";
    pub const FAILED: &str = "failed";
}

pub struct Storage {
    db: Db,
}

impl Storage {
    pub fn new(path: &Path) -> Result<Self> {
        let storage = Self {
            db: sled::open(path).context("Failed to open database")?,
        };
        storage.migrate()?;
        Ok(storage)
    }

    /// v1 keys of `messages` were `{timestamp}_{chat_id}_{id}` (only searchable by a full scan).
    fn migrate(&self) -> Result<()> {
        let meta = self.tree("meta")?;
        if meta.get(b"schema_version")?.as_deref() == Some(SCHEMA_VERSION) {
            return Ok(());
        }

        let messages = self.tree(MESSAGES)?;
        let index = self.tree(MESSAGE_INDEX)?;
        for item in messages.iter() {
            let (key, value) = item?;
            if key.contains(&b'/') {
                continue;
            }
            let message: StoredMessage = match bincode::deserialize(&value) {
                Ok(message) => message,
                Err(e) => {
                    warn!("Dropping unreadable legacy message entry: {e}");
                    messages.remove(key)?;
                    continue;
                }
            };
            let new_key = message_key(&message);
            messages.insert(new_key.clone(), value.clone())?;
            index.insert(message.id.as_bytes(), new_key)?;
            messages.remove(key)?;
        }

        meta.insert(b"schema_version", SCHEMA_VERSION)?;
        Ok(())
    }

    fn tree(&self, name: &str) -> Result<sled::Tree> {
        Ok(self.db.open_tree(name)?)
    }

    // ── Messages ──────────────────────────────────────────────────────────────

    pub fn save_message(&self, message: &StoredMessage) -> Result<()> {
        let key = message_key(message);
        self.tree(MESSAGES)?
            .insert(key.clone(), bincode::serialize(message)?)?;
        let index = self.tree(MESSAGE_INDEX)?;
        index.insert(message.id.as_bytes(), key)?;
        if let Some(transfer_id) = &message.file_transfer_id {
            index.insert(transfer_index_key(transfer_id), message.id.as_bytes())?;
        }
        Ok(())
    }

    /// Newest `limit` messages of a chat, oldest first.
    pub fn get_messages(&self, chat_id: &str, limit: usize) -> Result<Vec<StoredMessage>> {
        let mut messages: Vec<StoredMessage> = self
            .tree(MESSAGES)?
            .scan_prefix(chat_prefix(chat_id))
            .rev()
            .take(limit)
            .map(|item| Ok(bincode::deserialize::<StoredMessage>(&item?.1)?))
            .collect::<Result<_>>()?;
        messages.reverse();
        Ok(messages)
    }

    pub fn message_exists(&self, message_id: &str) -> Result<bool> {
        Ok(self
            .tree(MESSAGE_INDEX)?
            .contains_key(message_id.as_bytes())?)
    }

    /// No-op for an unknown id.
    pub fn update_message_status(&self, message_id: &str, status: &str) -> Result<()> {
        let index = self.tree(MESSAGE_INDEX)?;
        let Some(key) = index.get(message_id.as_bytes())? else {
            return Ok(());
        };
        let messages = self.tree(MESSAGES)?;
        if let Some(value) = messages.get(&key)? {
            let mut message: StoredMessage = bincode::deserialize(&value)?;
            message.delivery_status = status.to_string();
            messages.insert(key, bincode::serialize(&message)?)?;
        }
        Ok(())
    }

    /// Chats that have messages, with the timestamp of their latest message, newest chat first.
    pub fn get_chat_peer_ids(&self) -> Result<Vec<(String, i64)>> {
        let mut latest: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        for item in self.tree(MESSAGES)?.iter() {
            let (_, value) = item?;
            let message: StoredMessage = bincode::deserialize(&value)?;
            let entry = latest.entry(message.chat_id).or_insert(i64::MIN);
            *entry = (*entry).max(message.timestamp);
        }
        let mut result: Vec<(String, i64)> = latest.into_iter().collect();
        result.sort_by(|a, b| b.1.cmp(&a.1));
        Ok(result)
    }

    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<StoredMessage>> {
        let query = query.to_lowercase();
        let mut messages = Vec::new();
        for item in self.tree(MESSAGES)?.iter().rev() {
            let (_, value) = item?;
            let message: StoredMessage = bincode::deserialize(&value)?;
            if message.content.to_lowercase().contains(&query) {
                messages.push(message);
                if messages.len() >= limit {
                    break;
                }
            }
        }
        Ok(messages)
    }

    /// The id of the message carrying `transfer_id`, if there is one.
    pub fn get_message_id_by_transfer(&self, transfer_id: &str) -> Result<Option<String>> {
        Ok(self
            .tree(MESSAGE_INDEX)?
            .get(transfer_index_key(transfer_id))?
            .and_then(|id| String::from_utf8(id.to_vec()).ok()))
    }

    // ── Pending (queued for offline peers) ───────────────────────────────────

    /// The key starts with the timestamp, so a peer's queue is read back in the order it was filled.
    pub fn save_pending_message(
        &self,
        peer_id: &str,
        timestamp: i64,
        content: &str,
        message_id: &str,
    ) -> Result<()> {
        let value = serde_json::to_vec(&PendingMessage {
            message_id: message_id.to_string(),
            content: content.to_string(),
        })?;
        self.tree(PENDING_MESSAGES)?.insert(
            peer_item_key(peer_id, &format!("{timestamp:020}_{message_id}")),
            value,
        )?;
        Ok(())
    }

    /// (message_id, content), oldest first.
    pub fn get_pending_messages(&self, peer_id: &str) -> Result<Vec<(String, String)>> {
        let prefix = chat_prefix(peer_id);
        self.tree(PENDING_MESSAGES)?
            .scan_prefix(prefix)
            .map(|item| -> Result<_> {
                let pending: PendingMessage = serde_json::from_slice(&item?.1)?;
                Ok((pending.message_id, pending.content))
            })
            .collect()
    }

    pub fn delete_pending_message(&self, peer_id: &str, message_id: &str) -> Result<()> {
        let tree = self.tree(PENDING_MESSAGES)?;
        let suffix = format!("_{message_id}").into_bytes();
        let key = tree
            .scan_prefix(chat_prefix(peer_id))
            .filter_map(|item| item.ok().map(|(key, _)| key))
            .find(|key| key.ends_with(&suffix));
        if let Some(key) = key {
            tree.remove(key)?;
        }
        Ok(())
    }

    pub fn save_pending_file_transfer(
        &self,
        peer_id: &str,
        transfer_id: &str,
        file_path: &str,
        caption: &str,
    ) -> Result<()> {
        let pending = PendingFile {
            transfer_id: transfer_id.to_string(),
            file_path: file_path.to_string(),
            caption: caption.to_string(),
        };
        let value = serde_json::to_vec(&pending)?;
        self.tree(PENDING_FILES)?
            .insert(peer_item_key(peer_id, transfer_id), value)?;
        Ok(())
    }

    /// (transfer_id, file_path, caption)
    pub fn get_pending_file_transfers(
        &self,
        peer_id: &str,
    ) -> Result<Vec<(String, String, String)>> {
        self.tree(PENDING_FILES)?
            .scan_prefix(chat_prefix(peer_id))
            .map(|item| -> Result<_> {
                let pending: PendingFile = serde_json::from_slice(&item?.1)?;
                Ok((pending.transfer_id, pending.file_path, pending.caption))
            })
            .collect()
    }

    pub fn delete_pending_file_transfer(&self, peer_id: &str, transfer_id: &str) -> Result<()> {
        self.tree(PENDING_FILES)?
            .remove(peer_item_key(peer_id, transfer_id))?;
        Ok(())
    }

    // ── Contacts and peer keys ────────────────────────────────────────────────

    pub fn save_contact(&self, contact: &Contact) -> Result<()> {
        let key = contact.peer_id.as_bytes();
        self.tree(CONTACTS)?
            .insert(key, bincode::serialize(contact)?)?;
        Ok(())
    }

    pub fn get_contact(&self, peer_id: &PeerId) -> Result<Option<Contact>> {
        self.tree(CONTACTS)?
            .get(peer_id.to_string().as_bytes())?
            .map(|value| Ok(bincode::deserialize::<Contact>(&value)?))
            .transpose()
    }

    pub fn get_contacts(&self) -> Result<Vec<Contact>> {
        self.tree(CONTACTS)?
            .iter()
            .map(|item| Ok(bincode::deserialize::<Contact>(&item?.1)?))
            .collect()
    }

    /// No-op for an unknown contact.
    pub fn rename_contact(&self, peer_id: &PeerId, name: Option<String>) -> Result<()> {
        if let Some(mut contact) = self.get_contact(peer_id)? {
            contact.name = name;
            self.save_contact(&contact)?;
        }
        Ok(())
    }

    pub fn remove_contact(&self, peer_id: &PeerId) -> Result<()> {
        self.tree(CONTACTS)?
            .remove(peer_id.to_string().as_bytes())?;
        Ok(())
    }

    pub fn find_contact_by_name(&self, name: &str) -> Result<Option<Contact>> {
        Ok(self.get_contacts()?.into_iter().find(|contact| {
            contact
                .name
                .as_deref()
                .is_some_and(|contact_name| contact_name.eq_ignore_ascii_case(name))
        }))
    }

    pub fn update_last_seen(&self, peer_id: &PeerId, timestamp: i64) -> Result<()> {
        if let Some(mut contact) = self.get_contact(peer_id)? {
            contact.last_seen = Some(timestamp);
            self.save_contact(&contact)?;
        }
        Ok(())
    }

    pub fn save_seen_peer(&self, peer_id: &PeerId, timestamp: i64) -> Result<()> {
        if self.get_contact(peer_id)?.is_none() {
            self.save_contact(&Contact {
                peer_id: peer_id.to_string(),
                name: None,
                last_seen: Some(timestamp),
                is_manual: false,
            })?;
        } else {
            self.update_last_seen(peer_id, timestamp)?;
        }
        Ok(())
    }

    /// Remembers a peer's static X25519 public key, so messages can be decrypted after a restart
    /// without a live key exchange.
    pub fn save_peer_key(&self, peer_id: &PeerId, public_key: &[u8; 32]) -> Result<()> {
        self.tree(PEER_KEYS)?
            .insert(peer_id.to_string().as_bytes(), public_key.to_vec())?;
        Ok(())
    }

    pub fn peer_keys(&self) -> Result<Vec<(PeerId, [u8; 32])>> {
        self.tree(PEER_KEYS)?
            .iter()
            .filter_map(|item| match item {
                Ok((key, value)) => decode_peer_key(&key, &value).map(Ok),
                Err(e) => Some(Err(e.into())),
            })
            .collect()
    }

    // ── File transfers ────────────────────────────────────────────────────────

    pub fn save_file_transfer(&self, ft: &FileTransfer) -> Result<()> {
        self.tree(FILE_TRANSFERS)?
            .insert(ft.id.as_bytes(), bincode::serialize(ft)?)?;
        Ok(())
    }

    pub fn get_file_transfer(&self, transfer_id: &str) -> Result<Option<FileTransfer>> {
        self.tree(FILE_TRANSFERS)?
            .get(transfer_id.as_bytes())?
            .map(|value| Ok(bincode::deserialize::<FileTransfer>(&value)?))
            .transpose()
    }

    pub fn get_file_transfers_for_chat(&self, chat_id: &str) -> Result<Vec<FileTransfer>> {
        let mut result: Vec<FileTransfer> = self
            .tree(FILE_TRANSFERS)?
            .iter()
            .map(|item| Ok(bincode::deserialize::<FileTransfer>(&item?.1)?))
            .collect::<Result<_>>()?;
        result.retain(|ft| ft.chat_id == chat_id);
        result.sort_by_key(|ft| ft.timestamp);
        Ok(result)
    }

    pub fn update_file_transfer(
        &self,
        transfer_id: &str,
        update: impl FnOnce(&mut FileTransfer),
    ) -> Result<()> {
        if let Some(value) = self.tree(FILE_TRANSFERS)?.get(transfer_id.as_bytes())? {
            let mut ft: FileTransfer = bincode::deserialize(&value)?;
            update(&mut ft);
            self.tree(FILE_TRANSFERS)?
                .insert(transfer_id.as_bytes(), bincode::serialize(&ft)?)?;
        }
        Ok(())
    }

    // ── DHT mailbox ───────────────────────────────────────────────────────────

    /// Replaces what we have published in the DHT mailbox for `recipient`.
    pub fn save_outbox_record(&self, recipient: &str, message_ids: Vec<String>) -> Result<()> {
        let value = serde_json::to_vec(&message_ids)?;
        self.tree(OUTBOX)?.insert(recipient.as_bytes(), value)?;
        Ok(())
    }

    pub fn get_outbox_record(&self, recipient: &str) -> Result<Option<Vec<String>>> {
        Ok(self
            .tree(OUTBOX)?
            .get(recipient.as_bytes())?
            .map(|value| serde_json::from_slice(&value))
            .transpose()?)
    }

    /// Drops `message_id` from the recipient's outbox; removes the record when nothing is left.
    pub fn remove_outbox_message(&self, recipient: &str, message_id: &str) -> Result<()> {
        if let Some(mut ids) = self.get_outbox_record(recipient)? {
            ids.retain(|id| id != message_id);
            if ids.is_empty() {
                self.delete_outbox_record(recipient)?;
            } else {
                self.save_outbox_record(recipient, ids)?;
            }
        }
        Ok(())
    }

    pub fn delete_outbox_record(&self, recipient: &str) -> Result<()> {
        self.tree(OUTBOX)?.remove(recipient.as_bytes())?;
        Ok(())
    }

    /// Merges `message_ids` into the mailbox ACKs awaiting a connection to `sender_peer_id`.
    pub fn save_pending_mailbox_ack(
        &self,
        sender_peer_id: &str,
        message_ids: Vec<String>,
    ) -> Result<()> {
        self.append_stored_ids(PENDING_ACKS, sender_peer_id, message_ids)
    }

    pub fn get_pending_mailbox_acks(&self, sender_peer_id: &str) -> Result<Vec<String>> {
        self.stored_ids(PENDING_ACKS, sender_peer_id)
    }

    pub fn delete_pending_mailbox_acks(&self, sender_peer_id: &str) -> Result<()> {
        self.tree(PENDING_ACKS)?.remove(sender_peer_id.as_bytes())?;
        Ok(())
    }

    /// Read receipts for `peer_id` that could not be delivered yet: the peer was unreachable.
    pub fn save_pending_read_receipt(&self, peer_id: &str, message_ids: Vec<String>) -> Result<()> {
        self.append_stored_ids(PENDING_READ_RECEIPTS, peer_id, message_ids)
    }

    pub fn get_pending_read_receipts(&self, peer_id: &str) -> Result<Vec<String>> {
        self.stored_ids(PENDING_READ_RECEIPTS, peer_id)
    }

    /// Drops `message_ids` from the read receipts waiting for `peer_id`; the rest stay.
    pub fn remove_pending_read_receipts(
        &self,
        peer_id: &str,
        message_ids: &[String],
    ) -> Result<()> {
        let remaining: Vec<String> = self
            .stored_ids(PENDING_READ_RECEIPTS, peer_id)?
            .into_iter()
            .filter(|id| !message_ids.contains(id))
            .collect();
        let tree = self.tree(PENDING_READ_RECEIPTS)?;
        if remaining.is_empty() {
            tree.remove(peer_id.as_bytes())?;
        } else {
            tree.insert(peer_id.as_bytes(), serde_json::to_vec(&remaining)?)?;
        }
        Ok(())
    }

    /// Ids of the messages received from `chat_id` that have not been read yet.
    /// shortcut: reads the whole conversation to filter it, upgrade to a read flag in the index
    /// once conversations reach tens of thousands of messages.
    pub fn unread_incoming(&self, chat_id: &str) -> Result<Vec<String>> {
        Ok(self
            .get_messages(chat_id, usize::MAX)?
            .into_iter()
            .filter(|message| !message.is_outgoing && message.delivery_status != status::READ)
            .map(|message| message.id)
            .collect())
    }

    /// A list of message ids stored per peer, to be sent when the peer is reachable.
    fn append_stored_ids(&self, tree: &str, peer_id: &str, message_ids: Vec<String>) -> Result<()> {
        let mut all_ids = self.stored_ids(tree, peer_id)?;
        all_ids.extend(message_ids);
        self.tree(tree)?
            .insert(peer_id.as_bytes(), serde_json::to_vec(&all_ids)?)?;
        Ok(())
    }

    fn stored_ids(&self, tree: &str, peer_id: &str) -> Result<Vec<String>> {
        let stored = self
            .tree(tree)?
            .get(peer_id.as_bytes())?
            .map(|value| serde_json::from_slice(&value))
            .transpose()?;
        Ok(stored.unwrap_or_default())
    }

    pub fn clear(&self) -> Result<()> {
        self.db.clear()?;
        Ok(())
    }

    /// Writes everything buffered by sled to disk.
    pub fn flush(&self) -> Result<()> {
        self.db.flush()?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct PendingMessage {
    message_id: String,
    content: String,
}

#[derive(Serialize, Deserialize)]
struct PendingFile {
    transfer_id: String,
    file_path: String,
    caption: String,
}

/// Prefix of everything belonging to `chat_id` in a tree. The trailing separator keeps
/// chat `ab` from matching chat `a`.
fn chat_prefix(chat_id: &str) -> Vec<u8> {
    format!("{chat_id}/").into_bytes()
}

/// Messages are ordered by time within a chat: `{chat_id}/{timestamp:020}_{message_id}`.
/// Message ids are time-ordered, which keeps same-second messages in the order they were written.
fn message_key(message: &StoredMessage) -> Vec<u8> {
    format!(
        "{}/{:020}_{}",
        message.chat_id, message.timestamp, message.id
    )
    .into_bytes()
}

fn peer_item_key(peer_id: &str, id: &str) -> Vec<u8> {
    format!("{peer_id}/{id}").into_bytes()
}

fn transfer_index_key(transfer_id: &str) -> Vec<u8> {
    format!("ft:{transfer_id}").into_bytes()
}

fn decode_peer_key(key: &[u8], value: &[u8]) -> Option<(PeerId, [u8; 32])> {
    let peer_id = PeerId::from_str(&String::from_utf8(key.to_vec()).ok()?).ok()?;
    let public_key: [u8; 32] = value[..].try_into().ok()?;
    Some((peer_id, public_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn random_peer_id() -> PeerId {
        PeerId::from(libp2p::identity::Keypair::generate_ed25519().public())
    }

    fn message(id: &str, chat_id: &str, timestamp: i64) -> StoredMessage {
        StoredMessage {
            id: id.into(),
            chat_id: chat_id.into(),
            sender: "peer".into(),
            content: format!("content of {id}"),
            timestamp,
            is_outgoing: false,
            delivery_status: "delivered".into(),
            file_transfer_id: None,
        }
    }

    #[test]
    fn messages_are_stored_per_chat_and_returned_oldest_first() {
        let storage = Storage::new(temp().path()).unwrap();
        // Chat "ab" must not leak into chat "a".
        for (id, chat, ts) in [
            ("a2", "a", 2),
            ("a1", "a", 1),
            ("b1", "ab", 3),
            ("c1", "c", 9),
        ] {
            storage.save_message(&message(id, chat, ts)).unwrap();
        }

        let chat_a = storage.get_messages("a", 10).unwrap();
        assert_eq!(
            chat_a.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["a1", "a2"]
        );

        // The limit keeps the newest messages.
        let latest = storage.get_messages("a", 1).unwrap();
        assert_eq!(latest[0].id, "a2");

        let chats = storage.get_chat_peer_ids().unwrap();
        assert_eq!(
            chats,
            [
                ("c".to_string(), 9),
                ("ab".to_string(), 3),
                ("a".to_string(), 2)
            ]
        );
    }

    #[test]
    fn messages_can_be_many_with_equal_timestamps() {
        let storage = Storage::new(temp().path()).unwrap();
        for i in 0..300 {
            storage
                .save_message(&message(&format!("m{i:04}"), "chat", 1000))
                .unwrap();
        }
        let all = storage.get_messages("chat", 1000).unwrap();
        assert_eq!(all.len(), 300);
        assert_eq!(all[0].id, "m0000");
        assert_eq!(storage.get_messages("chat", 0).unwrap().len(), 0);
    }

    #[test]
    fn status_is_updated_by_id_without_touching_other_chats() {
        let storage = Storage::new(temp().path()).unwrap();
        storage.save_message(&message("m1", "chat1", 1)).unwrap();
        storage.save_message(&message("m2", "chat2", 2)).unwrap();

        // Only the named message changes.
        storage.update_message_status("m1", "read").unwrap();
        assert_eq!(
            storage.get_messages("chat1", 10).unwrap()[0].delivery_status,
            "read"
        );
        assert_eq!(
            storage.get_messages("chat2", 10).unwrap()[0].delivery_status,
            "delivered"
        );

        // Unknown id is not an error.
        storage
            .update_message_status("missing", "delivered")
            .unwrap();
    }

    #[test]
    fn message_existence_and_transfer_lookup() {
        let storage = Storage::new(temp().path()).unwrap();
        assert!(!storage.message_exists("m1").unwrap());

        let mut with_file = message("m1", "chat", 1);
        with_file.file_transfer_id = Some("t1".into());
        storage.save_message(&with_file).unwrap();

        assert!(storage.message_exists("m1").unwrap());
        assert_eq!(
            storage.get_message_id_by_transfer("t1").unwrap().as_deref(),
            Some("m1")
        );
        assert_eq!(storage.get_message_id_by_transfer("missing").unwrap(), None);
    }

    /// sled releases its file lock shortly after its last handle is dropped, so retry briefly.
    fn reopen(path: &std::path::Path) -> Storage {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match Storage::new(path) {
                Ok(storage) => return storage,
                Err(e) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => panic!("could not reopen storage: {e:#}"),
            }
        }
    }

    #[test]
    fn legacy_v1_messages_are_rekeyed_once() {
        let dir = temp();
        {
            let db = sled::open(dir.path()).unwrap();
            db.open_tree("messages")
                .unwrap()
                .insert(
                    "1234567890_chat1_m1",
                    bincode::serialize(&message("m1", "chat1", 1234567890)).unwrap(),
                )
                .unwrap();
            db.flush().unwrap();
        }

        let storage = reopen(dir.path());
        assert_eq!(storage.get_messages("chat1", 10).unwrap()[0].id, "m1");
        assert!(storage.message_exists("m1").unwrap());
        assert_eq!(storage.tree("messages").unwrap().iter().count(), 1);

        // Reopening neither duplicates nor loses anything.
        storage.flush().unwrap();
        drop(storage);
        let storage = reopen(dir.path());
        assert_eq!(storage.get_messages("chat1", 10).unwrap().len(), 1);
        assert_eq!(storage.tree("messages").unwrap().iter().count(), 1);
        storage.save_message(&message("m2", "chat1", 5)).unwrap();
        assert_eq!(
            storage
                .get_messages("chat1", 10)
                .unwrap()
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["m2", "m1"]
        );
    }

    #[test]
    fn unreadable_legacy_entries_are_dropped_instead_of_failing_startup() {
        let dir = temp();
        {
            let db = sled::open(dir.path()).unwrap();
            db.open_tree("messages")
                .unwrap()
                .insert("123_chat1_x", b"not bincode")
                .unwrap();
            db.flush().unwrap();
        }
        let storage = reopen(dir.path());
        assert!(storage.get_messages("chat1", 10).unwrap().is_empty());
        assert_eq!(storage.tree("messages").unwrap().iter().count(), 0);
    }

    #[test]
    fn pending_messages_are_kept_per_peer() {
        let storage = Storage::new(temp().path()).unwrap();
        // Inserted out of order: the queue comes back oldest first.
        storage
            .save_pending_message("peer1", 300, "world", "mid2")
            .unwrap();
        storage
            .save_pending_message("peer1", 100, "hello", "mid1")
            .unwrap();
        storage
            .save_pending_message("peer10", 50, "other", "mid3")
            .unwrap();

        assert_eq!(
            storage.get_pending_messages("peer1").unwrap(),
            [
                ("mid1".to_string(), "hello".to_string()),
                ("mid2".to_string(), "world".to_string())
            ]
        );
        storage.delete_pending_message("peer1", "mid1").unwrap();
        assert_eq!(
            storage.get_pending_messages("peer1").unwrap(),
            [("mid2".to_string(), "world".to_string())]
        );
        // Deleting what is not there is not an error.
        storage.delete_pending_message("peer1", "mid1").unwrap();
        assert_eq!(storage.get_pending_messages("peer10").unwrap().len(), 1);
    }

    #[test]
    fn pending_file_transfers_are_kept_per_peer() {
        let storage = Storage::new(temp().path()).unwrap();
        storage
            .save_pending_file_transfer("peer1", "t1", "/tmp/a.txt", "see this")
            .unwrap();
        storage
            .save_pending_file_transfer("peer10", "t2", "/tmp/b.txt", "")
            .unwrap();

        assert_eq!(
            storage.get_pending_file_transfers("peer1").unwrap(),
            [(
                "t1".to_string(),
                "/tmp/a.txt".to_string(),
                "see this".to_string()
            )]
        );
        storage.delete_pending_file_transfer("peer1", "t1").unwrap();
        assert!(
            storage
                .get_pending_file_transfers("peer1")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn contact_operations() {
        let storage = Storage::new(temp().path()).unwrap();
        let peer_id = random_peer_id();
        assert!(storage.get_contact(&peer_id).unwrap().is_none());

        storage
            .save_contact(&Contact {
                peer_id: peer_id.to_string(),
                name: Some("Alice".into()),
                last_seen: None,
                is_manual: true,
            })
            .unwrap();
        assert!(storage.find_contact_by_name("alice").unwrap().is_some());

        storage
            .rename_contact(&peer_id, Some("Bob".into()))
            .unwrap();
        assert_eq!(
            storage
                .get_contact(&peer_id)
                .unwrap()
                .unwrap()
                .name
                .as_deref(),
            Some("Bob")
        );
        // Renaming an unknown contact is not an error.
        storage.rename_contact(&random_peer_id(), None).unwrap();

        storage.update_last_seen(&peer_id, 999).unwrap();
        assert_eq!(
            storage.get_contact(&peer_id).unwrap().unwrap().last_seen,
            Some(999)
        );

        storage.remove_contact(&peer_id).unwrap();
        assert!(storage.get_contact(&peer_id).unwrap().is_none());
    }

    #[test]
    fn seen_peer_is_added_once_and_keeps_its_name() {
        let storage = Storage::new(temp().path()).unwrap();
        let peer_id = random_peer_id();

        storage.save_seen_peer(&peer_id, 100).unwrap();
        storage.save_seen_peer(&peer_id, 200).unwrap();
        assert_eq!(
            storage.get_contact(&peer_id).unwrap().unwrap().last_seen,
            Some(200)
        );
        assert!(!storage.get_contact(&peer_id).unwrap().unwrap().is_manual);
    }

    #[test]
    fn peer_keys_roundtrip() {
        let storage = Storage::new(temp().path()).unwrap();
        let peer_id = random_peer_id();
        let public_key = [42u8; 32];

        storage.save_peer_key(&peer_id, &public_key).unwrap();
        assert_eq!(storage.peer_keys().unwrap(), vec![(peer_id, public_key)]);
    }

    #[test]
    fn file_transfers() {
        let storage = Storage::new(temp().path()).unwrap();
        let ft = FileTransfer {
            id: "ft1".into(),
            chat_id: "chat1".into(),
            file_name: "test.txt".into(),
            file_size: 1024,
            total_chunks: 4,
            chunks_done: 0,
            local_path: None,
            is_outgoing: true,
            status: "queued".into(),
            timestamp: 100,
            mime_type: Some("text/plain".into()),
        };
        storage.save_file_transfer(&ft).unwrap();
        assert_eq!(
            storage.get_file_transfer("ft1").unwrap().unwrap().file_name,
            "test.txt"
        );

        storage
            .update_file_transfer("ft1", |ft| ft.status = "in_progress".into())
            .unwrap();
        storage
            .update_file_transfer("ft1", |ft| ft.chunks_done = 2)
            .unwrap();
        storage.update_file_transfer("unknown", |_| {}).unwrap();

        let updated = storage.get_file_transfer("ft1").unwrap().unwrap();
        assert_eq!(
            (updated.status.as_str(), updated.chunks_done),
            ("in_progress", 2)
        );
        assert_eq!(
            storage.get_file_transfers_for_chat("chat1").unwrap().len(),
            1
        );
        assert!(
            storage
                .get_file_transfers_for_chat("chat2")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn search_finds_messages_across_chats() {
        let storage = Storage::new(temp().path()).unwrap();
        for (id, content) in [
            ("m0", "Hello world"),
            ("m1", "Goodbye world"),
            ("m2", "Hello rust"),
        ] {
            let mut msg = message(id, "chat1", id[1..].parse().unwrap());
            msg.content = content.into();
            storage.save_message(&msg).unwrap();
        }
        assert_eq!(storage.search_messages("hello", 10).unwrap().len(), 2);
        assert_eq!(storage.search_messages("goodbye", 10).unwrap().len(), 1);
        assert_eq!(storage.search_messages("hello", 1).unwrap().len(), 1);
    }

    #[test]
    fn outbox_tracks_what_is_in_the_dht_mailbox() {
        let storage = Storage::new(temp().path()).unwrap();
        assert_eq!(storage.get_outbox_record("peer1").unwrap(), None);

        storage
            .save_outbox_record("peer1", vec!["m1".into(), "m2".into()])
            .unwrap();
        storage.remove_outbox_message("peer1", "m1").unwrap();
        assert_eq!(
            storage.get_outbox_record("peer1").unwrap(),
            Some(vec!["m2".to_string()])
        );

        // Removing the last id drops the record; a message that is not there changes nothing.
        storage.remove_outbox_message("peer1", "m2").unwrap();
        assert_eq!(storage.get_outbox_record("peer1").unwrap(), None);
        storage.remove_outbox_message("peer1", "m2").unwrap();
        storage.delete_outbox_record("peer1").unwrap();

        storage
            .save_outbox_record("peer2", vec!["m3".into()])
            .unwrap();
        storage
            .save_outbox_record("peer2", vec!["m4".into()])
            .unwrap();
        assert_eq!(
            storage.get_outbox_record("peer2").unwrap(),
            Some(vec!["m4".to_string()])
        );
    }

    #[test]
    fn pending_mailbox_acks_accumulate_per_sender() {
        let storage = Storage::new(temp().path()).unwrap();
        assert!(
            storage
                .get_pending_mailbox_acks("sender1")
                .unwrap()
                .is_empty()
        );

        storage
            .save_pending_mailbox_ack("sender1", vec!["m1".into(), "m2".into()])
            .unwrap();
        storage
            .save_pending_mailbox_ack("sender1", vec!["m3".into()])
            .unwrap();
        storage
            .save_pending_mailbox_ack("sender2", vec!["m9".into()])
            .unwrap();

        assert_eq!(
            storage.get_pending_mailbox_acks("sender1").unwrap(),
            ["m1", "m2", "m3"]
        );
        storage.delete_pending_mailbox_acks("sender1").unwrap();
        assert!(
            storage
                .get_pending_mailbox_acks("sender1")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            storage.get_pending_mailbox_acks("sender2").unwrap(),
            vec!["m9".to_string()]
        );
    }

    #[test]
    fn read_receipts_track_what_the_peer_was_told() {
        let storage = Storage::new(temp().path()).unwrap();
        storage.save_message(&message("m1", "chat1", 1)).unwrap();
        storage.save_message(&message("m2", "chat1", 2)).unwrap();
        let mut outgoing = message("m3", "chat1", 3);
        outgoing.is_outgoing = true;
        storage.save_message(&outgoing).unwrap();
        let mut read = message("m4", "chat2", 4);
        read.delivery_status = status::READ.to_string();
        storage.save_message(&read).unwrap();

        // Only incoming messages that were not reported as read yet.
        assert_eq!(storage.unread_incoming("chat1").unwrap(), ["m1", "m2"]);
        assert_eq!(
            storage.unread_incoming("chat2").unwrap(),
            Vec::<String>::new()
        );

        storage
            .save_pending_read_receipt("peer1", vec!["m1".to_string(), "m2".to_string()])
            .unwrap();
        storage
            .save_pending_read_receipt("peer1", vec!["m5".to_string()])
            .unwrap();
        // A confirmation covers only the ids that were in that receipt.
        storage
            .remove_pending_read_receipts("peer1", &["m1".to_string(), "m2".to_string()])
            .unwrap();
        assert_eq!(storage.get_pending_read_receipts("peer1").unwrap(), ["m5"]);
        storage
            .remove_pending_read_receipts("peer1", &["m5".to_string()])
            .unwrap();
        assert!(
            storage
                .get_pending_read_receipts("peer1")
                .unwrap()
                .is_empty()
        );
    }
}

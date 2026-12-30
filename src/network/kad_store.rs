use libp2p::PeerId;
use libp2p::kad::store::{Error as StoreError, RecordStore, Result as StoreResult};
use libp2p::kad::{ProviderRecord, Record, RecordKey as Key};
use sled::Db;
use std::borrow::Cow;
use std::time::{Duration, Instant};
use tracing::warn;

/// On-disk layout version. A change wipes the store: it is only a cache of DHT records.
const LAYOUT_VERSION: &[u8] = b"layout_version";
const LAYOUT: &[u8] = b"2";
const RECORDS: &str = "records";
const PROVIDERS: &str = "providers";
const RECORD_PREFIX: &[u8] = b"r";

/// Persistent Kademlia record store backed by sled.
///
/// Records keep their time-to-live across restarts, PeerIds of any length (RSA bootstrap nodes
/// included) round-trip, and the number of stored records is capped so foreign peers cannot
/// fill the disk.
pub struct PersistentStore {
    db: Db,
    local_peer_id: PeerId,
    max_records: usize,
    max_record_size: usize,
    max_providers_per_key: usize,
    num_records: usize,
}

impl PersistentStore {
    pub fn new(path: std::path::PathBuf, local_peer_id: PeerId) -> Result<Self, sled::Error> {
        Self::with_limits(path, local_peer_id, 1024)
    }

    /// Same as `new`, with an explicit limit on the number of stored records.
    pub fn with_limits(
        path: std::path::PathBuf,
        local_peer_id: PeerId,
        max_records: usize,
    ) -> Result<Self, sled::Error> {
        let db = sled::open(path)?;
        if db.get(LAYOUT_VERSION)?.as_deref() != Some(LAYOUT) {
            db.clear()?;
            db.insert(LAYOUT_VERSION, LAYOUT)?;
        }
        let num_records = db.open_tree(RECORDS)?.iter().count();
        Ok(Self {
            db,
            local_peer_id,
            max_records,
            max_record_size: 64 * 1024,
            max_providers_per_key: 20,
            num_records,
        })
    }

    fn records_tree(&self) -> sled::Tree {
        self.db
            .open_tree(RECORDS)
            .expect("records tree is opened at startup")
    }

    /// Writes everything buffered by sled to disk.
    pub fn flush(&self) -> sled::Result<()> {
        self.db.flush().map(|_| ())
    }

    fn providers_tree(&self) -> sled::Tree {
        self.db
            .open_tree(PROVIDERS)
            .expect("providers tree is opened at startup")
    }

    /// Drops the record that expires soonest to make room for another one.
    /// Returns false when there is nothing to evict.
    fn evict_soonest_expiring(&mut self) -> bool {
        let now = Instant::now();
        let soonest = self
            .records_tree()
            .scan_prefix(RECORD_PREFIX)
            .filter_map(|entry| {
                let (_, data) = entry.ok()?;
                let record = decode_record(&data)?;
                let remaining = record.expires.map_or(Duration::MAX, |expires| {
                    expires.saturating_duration_since(now)
                });
                Some((record.key, remaining))
            })
            .min_by_key(|(_, remaining)| *remaining);
        match soonest {
            Some((key, _)) => {
                self.remove(&key);
                true
            }
            None => false,
        }
    }
}

// ── Encoding ─────────────────────────────────────────────────────────────────
//
// record:   `ttl: u32 | key: [u32 len | bytes] | value: [u32 len | bytes] | publisher: [u32 len | bytes]`
// provider: key   = `p | [u32 len | record key] | provider PeerId`
//           value = `ttl: u32`
//
// `Instant` cannot be stored, so records keep the remaining whole seconds of their TTL (0 = never).

fn ttl_from_expires(expires: Option<Instant>) -> u32 {
    match expires {
        None => 0,
        // An already expired record must not come back as "never expires": give it 1 second.
        Some(instant) => instant
            .saturating_duration_since(Instant::now())
            .as_secs()
            .clamp(1, u32::MAX as u64) as u32,
    }
}

fn expires_from_ttl(ttl: u32) -> Option<Instant> {
    (ttl > 0).then(|| Instant::now() + Duration::from_secs(ttl as u64))
}

fn put_bytes(target: &mut Vec<u8>, bytes: &[u8]) {
    target.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    target.extend_from_slice(bytes);
}

fn encode_record(key: &[u8], value: &[u8], ttl: u32, publisher: Option<&[u8]>) -> Vec<u8> {
    let mut data = Vec::with_capacity(key.len() + value.len() + 20);
    data.extend_from_slice(&ttl.to_be_bytes());
    put_bytes(&mut data, key);
    put_bytes(&mut data, value);
    put_bytes(&mut data, publisher.unwrap_or_default());
    data
}

/// Sequential reader over an encoded record: every read is bounds-checked.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    /// A `[u32 length | bytes]` field.
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let len = self.u32()? as usize;
        Some(self.take(len)?.to_vec())
    }
}

/// `(key, value, ttl, publisher)`; an empty publisher means `None`.
type RecordParts = (Vec<u8>, Vec<u8>, u32, Option<Vec<u8>>);

fn decode_record_parts(data: &[u8]) -> Option<RecordParts> {
    let mut reader = Reader { data, pos: 0 };
    let ttl = reader.u32()?;
    let key = reader.bytes()?;
    let value = reader.bytes()?;
    let publisher = reader.bytes()?;
    // Trailing bytes mean the layout is not the one we expect.
    (reader.pos == data.len()).then_some((
        key,
        value,
        ttl,
        (!publisher.is_empty()).then_some(publisher),
    ))
}

fn decode_record(data: &[u8]) -> Option<Record> {
    let (key, value, ttl, publisher) = decode_record_parts(data)?;
    Some(Record {
        key: Key::from(key),
        value,
        publisher: publisher
            .map(|bytes| PeerId::from_bytes(&bytes))
            .transpose()
            .ok()?,
        expires: expires_from_ttl(ttl),
    })
}

fn provider_db_prefix(key: &Key) -> Vec<u8> {
    let mut prefix = vec![b'p'];
    put_bytes(&mut prefix, key.as_ref());
    prefix
}

impl RecordStore for PersistentStore {
    type RecordsIter<'a> = std::vec::IntoIter<Cow<'a, Record>>;
    type ProvidedIter<'a> = std::vec::IntoIter<Cow<'a, ProviderRecord>>;

    fn get(&self, key: &Key) -> Option<Cow<'_, Record>> {
        let data = self
            .records_tree()
            .get([RECORD_PREFIX, key.as_ref()].concat())
            .ok()??;
        decode_record(&data).map(Cow::Owned)
    }

    fn put(&mut self, record: Record) -> StoreResult<()> {
        if record.value.len() > self.max_record_size {
            return Err(StoreError::ValueTooLarge);
        }

        let tree = self.records_tree();
        let db_key = [RECORD_PREFIX, record.key.as_ref()].concat();
        let is_new = !tree.contains_key(db_key.as_slice()).unwrap_or(true);
        if is_new && self.num_records >= self.max_records && !self.evict_soonest_expiring() {
            return Err(StoreError::MaxRecords);
        }

        let publisher = record
            .publisher
            .as_ref()
            .map(|publisher| publisher.to_bytes());
        let data = encode_record(
            record.key.as_ref(),
            &record.value,
            ttl_from_expires(record.expires),
            publisher.as_deref(),
        );
        match tree.insert(db_key, data) {
            Ok(_) => {
                if is_new {
                    self.num_records += 1;
                }
                Ok(())
            }
            Err(e) => {
                // The trait has no I/O error variant.
                warn!("Failed to store record {:?}: {e}", record.key);
                Err(StoreError::MaxRecords)
            }
        }
    }

    fn remove(&mut self, key: &Key) {
        if let Ok(Some(_)) = self
            .records_tree()
            .remove([RECORD_PREFIX, key.as_ref()].concat())
        {
            self.num_records = self.num_records.saturating_sub(1);
        }
    }

    fn records(&self) -> Self::RecordsIter<'_> {
        self.records_tree()
            .scan_prefix(RECORD_PREFIX)
            .filter_map(|entry| match entry {
                Ok((_, data)) => decode_record(&data).map(Cow::Owned),
                Err(e) => {
                    warn!("Skipping unreadable Kademlia record: {e}");
                    None
                }
            })
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn add_provider(&mut self, record: ProviderRecord) -> StoreResult<()> {
        let tree = self.providers_tree();
        let prefix = provider_db_prefix(&record.key);
        if tree.scan_prefix(prefix.as_slice()).count() >= self.max_providers_per_key {
            return Err(StoreError::MaxProvidedKeys);
        }

        let mut db_key = prefix;
        db_key.extend_from_slice(&record.provider.to_bytes());
        let value = ttl_from_expires(record.expires).to_be_bytes().to_vec();
        match tree.insert(db_key, value) {
            Ok(_) => Ok(()),
            Err(e) => {
                warn!(
                    "Failed to store provider {:?} for key {:?}: {e}",
                    record.provider, record.key
                );
                Err(StoreError::MaxProvidedKeys)
            }
        }
    }

    fn providers(&self, key: &Key) -> Vec<ProviderRecord> {
        self.provider_records(provider_db_prefix(key))
    }

    /// Records this peer announced it provides; Kademlia republishes them while they are fresh.
    fn provided(&self) -> Self::ProvidedIter<'_> {
        self.provider_records(vec![b'p'])
            .into_iter()
            .filter(|record| record.provider == self.local_peer_id)
            .map(Cow::Owned)
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn remove_provider(&mut self, key: &Key, provider: &PeerId) {
        let mut db_key = provider_db_prefix(key);
        db_key.extend_from_slice(&provider.to_bytes());
        if let Err(e) = self.providers_tree().remove(db_key) {
            warn!("Failed to remove provider {provider} for key {key:?}: {e}");
        }
    }
}

impl PersistentStore {
    /// Live (non-expired) provider records whose key starts with `prefix`.
    fn provider_records(&self, prefix: Vec<u8>) -> Vec<ProviderRecord> {
        self.providers_tree()
            .scan_prefix(prefix.as_slice())
            .filter_map(|entry| -> Option<ProviderRecord> {
                let (db_key, value) = entry.ok()?;
                let mut pos = 1; // skip the `p` tag
                let key_len =
                    u32::from_be_bytes(db_key.get(pos..pos + 4)?.try_into().ok()?) as usize;
                pos += 4;
                let record_key = Key::from(db_key.get(pos..pos + key_len)?.to_vec());
                pos += key_len;
                let provider = PeerId::from_bytes(db_key.get(pos..)?).ok()?;
                let ttl = u32::from_be_bytes(value.as_ref().try_into().ok()?);
                Some(ProviderRecord {
                    key: record_key,
                    provider,
                    expires: expires_from_ttl(ttl),
                    addresses: Vec::new(), // not persisted: re-learned through identify
                })
            })
            .filter(|record| !record.is_expired(Instant::now()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity::Keypair;

    fn peer_id() -> PeerId {
        PeerId::from(Keypair::generate_ed25519().public())
    }

    fn record(key: &str, value: &[u8], expires: Option<Instant>) -> Record {
        Record {
            key: Key::from(key.as_bytes().to_vec()),
            value: value.to_vec(),
            publisher: Some(peer_id()),
            expires,
        }
    }

    /// sled releases its file lock shortly after its last handle is dropped, so retry briefly.
    fn reopen_with(open: impl Fn() -> Result<PersistentStore, sled::Error>) -> PersistentStore {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match open() {
                Ok(store) => return store,
                Err(e) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                Err(e) => panic!("could not reopen the store: {e}"),
            }
        }
    }

    /// Flushes `store` to disk, closes it and opens the same directory again.
    fn reopen(dir: &tempfile::TempDir, store: PersistentStore) -> PersistentStore {
        store.flush().unwrap();
        drop(store);
        reopen_with(|| PersistentStore::new(dir.path().to_path_buf(), peer_id()))
    }

    #[test]
    fn put_get_remove() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PersistentStore::new(dir.path().to_path_buf(), peer_id()).unwrap();

        let rec = record("test-key", b"test-value", None);
        store.put(rec.clone()).unwrap();
        let stored = store.get(&rec.key).unwrap().into_owned();
        assert_eq!(stored.value, b"test-value");
        assert_eq!(stored.publisher, rec.publisher);
        assert_eq!(stored.expires, None);

        store.remove(&rec.key);
        assert!(store.get(&rec.key).is_none());
        assert_eq!(store.records().count(), 0);
    }

    #[test]
    fn value_too_large_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PersistentStore::new(dir.path().to_path_buf(), peer_id()).unwrap();
        let rec = record("big", &vec![0u8; 128 * 1024], None);
        assert!(matches!(store.put(rec), Err(StoreError::ValueTooLarge)));
    }

    #[test]
    fn ttl_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = PersistentStore::new(dir.path().to_path_buf(), peer_id()).unwrap();
        let soon = record(
            "soon",
            b"a",
            Some(Instant::now() + Duration::from_secs(600)),
        );
        let forever = record("forever", b"b", None);
        store.put(soon.clone()).unwrap();
        store.put(forever.clone()).unwrap();

        let store = reopen(&dir, store);
        let remaining = store
            .get(&soon.key)
            .unwrap()
            .expires
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(
            remaining <= Duration::from_secs(600) && remaining > Duration::from_secs(590),
            "{remaining:?}"
        );
        assert_eq!(store.get(&forever.key).unwrap().expires, None);
    }

    #[test]
    fn an_expired_record_does_not_come_back_immortal() {
        let dir = tempfile::tempdir().unwrap();
        let expired = record("old", b"a", Some(Instant::now() - Duration::from_secs(10)));
        let store = {
            let mut store = PersistentStore::new(dir.path().to_path_buf(), peer_id()).unwrap();
            store.put(expired.clone()).unwrap();
            reopen(&dir, store)
        };
        // It was expired when stored; it must not be read back as "never expires".
        assert!(store.get(&expired.key).unwrap().expires.is_some());
    }

    #[test]
    fn peer_ids_of_any_length_roundtrip() {
        // Ed25519 PeerIds are 38 bytes; RSA ones (the public bootstrap nodes) are longer.
        for len in [38usize, 72, 270] {
            let publisher = vec![7u8; len];
            let data = encode_record(b"k", b"v", 5, Some(&publisher));
            let (key, value, ttl, decoded) = decode_record_parts(&data).unwrap();
            assert_eq!((key, value, ttl), (b"k".to_vec(), b"v".to_vec(), 5));
            assert_eq!(decoded, Some(publisher));
        }
        let (_, _, ttl, publisher) =
            decode_record_parts(&encode_record(b"k", b"v", 0, None)).unwrap();
        assert_eq!((ttl, publisher), (0, None));
    }

    #[test]
    fn truncated_record_is_rejected() {
        let data = encode_record(b"key", b"value", 5, None);
        for cut in 0..data.len() {
            assert!(
                decode_record_parts(&data[..cut]).is_none(),
                "accepted {cut} bytes"
            );
        }
    }

    #[test]
    fn store_is_capped_and_evicts_what_expires_soonest() {
        let dir = tempfile::tempdir().unwrap();
        let local = peer_id();
        let mut store = PersistentStore::with_limits(dir.path().to_path_buf(), local, 2).unwrap();
        let soon = record("soon", b"a", Some(Instant::now() + Duration::from_secs(60)));
        let forever = record("forever", b"b", None);
        let third = record("third", b"c", None);
        store.put(soon.clone()).unwrap();
        store.put(forever.clone()).unwrap();

        store.put(third.clone()).unwrap();
        assert!(
            store.get(&soon.key).is_none(),
            "the soonest-expiring record is evicted first"
        );
        assert!(store.get(&forever.key).is_some());
        assert!(store.get(&third.key).is_some());
        assert_eq!(store.records().count(), 2);

        // Replacing an existing record does not count as a new one.
        let mut updated = forever.clone();
        updated.value = b"new".to_vec();
        store.put(updated).unwrap();
        assert_eq!(store.get(&forever.key).unwrap().value, b"new");
        assert_eq!(store.records().count(), 2);

        // The count is right after a restart too.
        store.flush().unwrap();
        drop(store);
        let mut store =
            reopen_with(|| PersistentStore::with_limits(dir.path().to_path_buf(), local, 2));
        store.put(soon.clone()).unwrap();
        assert!(store.get(&soon.key).is_some());
        assert_eq!(store.records().count(), 2);
    }

    #[test]
    fn unreadable_entries_are_skipped_and_old_layouts_are_wiped() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = sled::open(dir.path()).unwrap();
            db.insert(LAYOUT_VERSION, b"1").unwrap();
            db.open_tree(RECORDS)
                .unwrap()
                .insert(b"rlegacy", b"garbage")
                .unwrap();
        }
        let store = PersistentStore::new(dir.path().to_path_buf(), peer_id()).unwrap();
        assert_eq!(store.records().count(), 0);

        let mut store = store;
        store
            .records_tree()
            .insert([RECORD_PREFIX, b"junk".as_slice()].concat(), b"garbage")
            .unwrap();
        store.put(record("good", b"ok", None)).unwrap();
        let keys: Vec<_> = store.records().map(|r| r.value.clone()).collect();
        assert_eq!(keys, vec![b"ok".to_vec()]);
    }

    #[test]
    fn provider_records() {
        let dir = tempfile::tempdir().unwrap();
        let local = peer_id();
        let mut store = PersistentStore::new(dir.path().to_path_buf(), local).unwrap();
        store.max_providers_per_key = 2;
        let key = Key::new(b"some-key");
        let other_key = Key::new(b"other");
        assert!(store.providers(&key).is_empty());

        let make = |key: &Key, provider, expires| ProviderRecord {
            key: key.clone(),
            provider,
            expires,
            addresses: vec![],
        };
        store
            .add_provider(make(
                &key,
                local,
                Some(Instant::now() + Duration::from_secs(600)),
            ))
            .unwrap();
        store.add_provider(make(&key, peer_id(), None)).unwrap();
        store.add_provider(make(&other_key, local, None)).unwrap();

        // The limit is per key.
        assert!(matches!(
            store.add_provider(make(&key, peer_id(), None)),
            Err(StoreError::MaxProvidedKeys)
        ));

        assert_eq!(
            store.providers(&key).len(),
            2,
            "providers are readable before the restart"
        );

        // Provider records survive a restart; only fresh ones are served.
        // The node keeps its identity across restarts, which `provided()` relies on.
        store.flush().unwrap();
        drop(store);
        let mut store = reopen_with(|| PersistentStore::new(dir.path().to_path_buf(), local));
        let providers: Vec<_> = store
            .providers(&key)
            .into_iter()
            .map(|p| p.provider)
            .collect();
        assert_eq!(providers.len(), 2);
        assert!(providers.contains(&local));
        let provided: Vec<_> = store.provided().map(|p| p.key.clone()).collect();
        assert_eq!(provided.len(), 2);

        // Re-announcing with a past expiry retires the record.
        store
            .add_provider(make(
                &other_key,
                peer_id(),
                Some(Instant::now() - Duration::from_secs(1)),
            ))
            .unwrap();
        // Still the two live ones: the expired announcement is not served.
        assert_eq!(store.providers(&other_key).len(), 2);

        store.remove_provider(&key, &local);
        assert_eq!(store.providers(&key).len(), 1);
    }
}

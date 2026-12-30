use anyhow::{Context, Result, bail};
use libp2p::PeerId;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::HashMap;
use x25519_dalek::{PublicKey, StaticSecret};

const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// Raw X25519 output must not be used as an AES key directly: derive it with a domain-separated PRF.
fn derive_key(key: &[u8; 32], info: &[u8]) -> [u8; 32] {
    *blake3::keyed_hash(key, info).as_bytes()
}

fn aes_key(key: &[u8; 32]) -> Result<UnboundKey> {
    UnboundKey::new(&AES_256_GCM, key).context("Failed to create AES key")
}

fn random_secret() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("system RNG failure");
    bytes
}

/// Per-peer message encryption: X25519 shared secret → AES-256-GCM.
///
/// Wire format: `nonce (12 bytes, random) || ciphertext || tag (16 bytes)`.
/// There are no counters: a lost or reordered message cannot desynchronize the peers, and a nonce
/// is never reused under the same key.
pub struct MessageEncryption {
    local_peer_id: PeerId,
    my_secret: StaticSecret,
    my_public: PublicKey,
    /// AES key per peer, derived from the X25519 shared secret.
    peer_keys: HashMap<PeerId, [u8; 32]>,
}

impl MessageEncryption {
    /// `x25519_secret` is the static key derived from the seed; without one a random key is generated.
    pub fn new(local_peer_id: PeerId, x25519_secret: Option<[u8; 32]>) -> Self {
        let my_secret = StaticSecret::from(x25519_secret.unwrap_or_else(random_secret));
        let my_public = PublicKey::from(&my_secret);
        Self {
            local_peer_id,
            my_secret,
            my_public,
            peer_keys: HashMap::new(),
        }
    }

    pub fn public_key(&self) -> [u8; 32] {
        *self.my_public.as_bytes()
    }

    pub fn has_peer(&self, peer_id: &PeerId) -> bool {
        self.peer_keys.contains_key(peer_id)
    }

    /// Establishes the shared key from the peer's X25519 public key, which arrives over the
    /// Noise-authenticated libp2p channel and is therefore bound to `peer_id`.
    pub fn add_peer(&mut self, peer_id: PeerId, peer_public_key: &[u8; 32]) -> Result<()> {
        let shared = StaticSecret::from(self.my_secret.to_bytes())
            .diffie_hellman(&PublicKey::from(*peer_public_key));
        // A zero shared secret means the peer sent a low-order point; refuse it.
        if !shared.was_contributory() {
            bail!("Peer {peer_id} sent a public key that yields a zero shared secret");
        }
        self.peer_keys.insert(
            peer_id,
            derive_key(shared.as_bytes(), b"videocalls/message-key/v1"),
        );
        Ok(())
    }

    /// `aad` binds the ciphertext to its context (a message id, or a transfer id and chunk index),
    /// so it cannot be replayed as a different message or into a different chunk.
    pub fn encrypt(&self, peer_id: &PeerId, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let key = LessSafeKey::new(aes_key(self.peer_key(peer_id)?)?);

        let mut nonce_bytes = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| anyhow::anyhow!("Failed to generate nonce"))?;

        let mut body = plaintext.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad),
            &mut body,
        )
        .map_err(|_| anyhow::anyhow!("Encryption failed"))?;

        let mut out = nonce_bytes.to_vec();
        out.extend_from_slice(&body);
        Ok(out)
    }

    pub fn decrypt(&self, peer_id: &PeerId, ciphertext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let key = LessSafeKey::new(aes_key(self.peer_key(peer_id)?)?);
        if ciphertext.len() < NONCE_LEN + TAG_LEN {
            bail!("Ciphertext of {} bytes is too short", ciphertext.len());
        }
        let (nonce, body) = ciphertext.split_at(NONCE_LEN);
        let mut body = body.to_vec();
        // `open_in_place` verifies the tag and returns the plaintext without it.
        let plaintext = key
            .open_in_place(
                Nonce::try_assume_unique_for_key(nonce)?,
                Aad::from(aad),
                &mut body,
            )
            .map_err(|_| anyhow::anyhow!("Decryption failed"))?;
        Ok(plaintext.to_vec())
    }

    /// DHT record key of the mailbox we publish for `recipient`.
    pub fn outbox_key(&self, recipient: &PeerId) -> Result<libp2p::kad::RecordKey> {
        self.mailbox_key(recipient, true)
    }

    /// DHT record key of the mailbox `sender` publishes for us.
    pub fn inbox_key(&self, sender: &PeerId) -> Result<libp2p::kad::RecordKey> {
        self.mailbox_key(sender, false)
    }

    /// Mailbox keys derive from the pair's shared secret: only these two peers can compute the
    /// key or link it to a sender/recipient pair. The secret is the same for both, so the
    /// direction is encoded by the order of the two PeerIds: "published by the lower id for the
    /// higher one" and "published by the higher id for the lower one" are two different records.
    fn mailbox_key(
        &self,
        peer: &PeerId,
        published_by_local: bool,
    ) -> Result<libp2p::kad::RecordKey> {
        let pair_key = derive_key(self.peer_key(peer)?, b"videocalls/mailbox-key/v1");
        let low = if self.local_peer_id < *peer {
            self.local_peer_id
        } else {
            *peer
        };
        let publisher = if published_by_local {
            self.local_peer_id
        } else {
            *peer
        };
        let direction = if publisher == low {
            "low>high"
        } else {
            "high>low"
        };
        Ok(libp2p::kad::RecordKey::new(
            blake3::keyed_hash(&pair_key, direction.as_bytes()).as_bytes(),
        ))
    }

    fn peer_key(&self, peer_id: &PeerId) -> Result<&[u8; 32]> {
        self.peer_keys
            .get(peer_id)
            .with_context(|| format!("No shared key for peer {peer_id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity::Keypair;
    use std::collections::HashSet;

    fn random_peer_id() -> PeerId {
        PeerId::from(Keypair::generate_ed25519().public())
    }

    /// Two peers that completed a key exchange, each with its own view of the pair.
    struct Pair {
        alice: PeerId,
        bob: PeerId,
        alice_keys: MessageEncryption,
        bob_keys: MessageEncryption,
    }

    fn pair() -> Pair {
        let (alice, bob) = (random_peer_id(), random_peer_id());
        let mut alice_keys = MessageEncryption::new(alice, None);
        let mut bob_keys = MessageEncryption::new(bob, None);
        alice_keys.add_peer(bob, &bob_keys.public_key()).unwrap();
        bob_keys.add_peer(alice, &alice_keys.public_key()).unwrap();
        Pair {
            alice,
            bob,
            alice_keys,
            bob_keys,
        }
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let p = pair();
        let message = b"Hello, encrypted world!";
        let encrypted = p.alice_keys.encrypt(&p.bob, message, b"m1").unwrap();
        assert_eq!(encrypted.len(), message.len() + NONCE_LEN + TAG_LEN);
        assert_eq!(
            p.bob_keys.decrypt(&p.alice, &encrypted, b"m1").unwrap(),
            message
        );
    }

    #[test]
    fn nonces_are_never_reused() {
        let p = pair();
        let nonces: HashSet<[u8; NONCE_LEN]> = (0..200)
            .map(|_| {
                let ciphertext = p
                    .alice_keys
                    .encrypt(&p.bob, b"same plaintext", b"")
                    .unwrap();
                assert_eq!(
                    p.bob_keys.decrypt(&p.alice, &ciphertext, b"").unwrap(),
                    b"same plaintext"
                );
                ciphertext[..NONCE_LEN].try_into().unwrap()
            })
            .collect();
        assert_eq!(nonces.len(), 200);
    }

    #[test]
    fn a_seed_backed_key_is_stable() {
        let local = random_peer_id();
        let secret = [7u8; 32];
        assert_eq!(
            MessageEncryption::new(local, Some(secret)).public_key(),
            MessageEncryption::new(local, Some(secret)).public_key()
        );
    }

    #[test]
    fn low_order_public_key_is_rejected() {
        let local = random_peer_id();
        let mut keys = MessageEncryption::new(local, None);
        // u = 1 is the neutral element: the shared secret would be zero.
        let mut neutral = [0u8; 32];
        neutral[0] = 1;
        keys.add_peer(local, &neutral).unwrap_err();
        assert!(!keys.has_peer(&local));

        keys.add_peer(local, &[2u8; 32]).unwrap();
        assert!(keys.has_peer(&local));
    }

    #[test]
    fn unknown_peer_and_short_ciphertext_are_rejected() {
        let p = pair();
        let stranger = random_peer_id();
        assert!(p.alice_keys.encrypt(&stranger, b"hello", b"").is_err());
        assert!(p.alice_keys.decrypt(&stranger, &[0u8; 40], b"").is_err());
        assert!(p.alice_keys.outbox_key(&stranger).is_err());
        assert!(p.alice_keys.inbox_key(&stranger).is_err());
        // Too short to hold a nonce and a tag.
        assert!(
            p.alice_keys
                .decrypt(&p.bob, &[0u8; NONCE_LEN + TAG_LEN - 1], b"")
                .is_err()
        );
    }

    #[test]
    fn wrong_peer_tampering_and_replay_are_rejected() {
        let p = pair();
        let ciphertext = p
            .alice_keys
            .encrypt(&p.bob, b"for B only", b"msg-1")
            .unwrap();
        assert_eq!(
            p.bob_keys.decrypt(&p.alice, &ciphertext, b"msg-1").unwrap(),
            b"for B only"
        );

        // A third peer that knows Alice's public key still cannot read it.
        let mut stranger = MessageEncryption::new(random_peer_id(), None);
        stranger
            .add_peer(p.alice, &p.alice_keys.public_key())
            .unwrap();
        assert!(stranger.decrypt(&p.alice, &ciphertext, b"msg-1").is_err());

        let mut tampered = ciphertext.clone();
        tampered[NONCE_LEN] ^= 0xff;
        assert!(p.bob_keys.decrypt(&p.alice, &tampered, b"msg-1").is_err());

        // The same ciphertext presented as another message.
        assert!(p.bob_keys.decrypt(&p.alice, &ciphertext, b"msg-2").is_err());
    }

    #[test]
    fn mailbox_key_is_shared_by_a_pair_in_one_direction_only() {
        let mut p = pair();
        let carol = random_peer_id();
        let mut carol_keys = MessageEncryption::new(carol, None);
        carol_keys
            .add_peer(p.bob, &p.bob_keys.public_key())
            .unwrap();
        p.bob_keys
            .add_peer(carol, &carol_keys.public_key())
            .unwrap();

        // What one side publishes to is what the other side reads from, in both directions.
        assert_eq!(
            p.alice_keys.outbox_key(&p.bob).unwrap(),
            p.bob_keys.inbox_key(&p.alice).unwrap()
        );
        assert_eq!(
            p.bob_keys.outbox_key(&p.alice).unwrap(),
            p.alice_keys.inbox_key(&p.bob).unwrap()
        );

        // The two directions of a pair, and any other pair, get different records.
        assert_ne!(
            p.bob_keys.inbox_key(&p.alice).unwrap(),
            p.bob_keys.outbox_key(&p.alice).unwrap()
        );
        assert_ne!(
            p.bob_keys.outbox_key(&p.alice).unwrap(),
            p.bob_keys.outbox_key(&carol).unwrap()
        );
    }
}

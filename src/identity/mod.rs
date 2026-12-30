use anyhow::{Context, Result};
use libp2p::{PeerId, identity::Keypair};
use std::fs;
use std::path::Path;

#[derive(Clone)]
pub struct Identity {
    keypair: Keypair,
    peer_id: PeerId,
    x25519_secret: Option<[u8; 32]>,
}

impl Identity {
    pub fn generate() -> Self {
        let keypair = Keypair::generate_ed25519();
        let peer_id = PeerId::from(keypair.public());

        Self {
            keypair,
            peer_id,
            x25519_secret: None,
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let encoded = self
            .keypair
            .to_protobuf_encoding()
            .context("Failed to encode keypair")?;

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        crate::paths::write_private(path, &encoded).context("Failed to write keypair to file")?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).context("Failed to read keypair file")?;

        let keypair =
            Keypair::from_protobuf_encoding(&bytes).context("Failed to decode keypair")?;

        let peer_id = PeerId::from(keypair.public());

        Ok(Self {
            keypair,
            peer_id,
            x25519_secret: None,
        })
    }

    pub fn from_keypair(keypair: Keypair) -> Self {
        let peer_id = PeerId::from(keypair.public());
        Self {
            keypair,
            peer_id,
            x25519_secret: None,
        }
    }

    /// Identity behind a seed phrase: the Ed25519 key is the peer identity, the X25519 key encrypts messages.
    pub fn from_auth(auth: &crate::auth::AuthManager) -> Result<Self> {
        let keypair = auth.derive_keypair()?;
        Ok(Self::from_keypair(keypair).with_x25519_secret(auth.derive_x25519_secret()?))
    }

    /// Identity stored in `seed_path` without a password.
    /// `None` when there is no such file, i.e. it is missing, encrypted, or unreadable.
    pub fn from_seed_file(seed_path: &Path) -> Option<Self> {
        crate::auth::AuthManager::load(seed_path, None)
            .ok()
            .and_then(|auth| Self::from_auth(&auth).ok())
    }

    /// Identity for a node nobody logs into (the CLI): the unencrypted seed if there is one,
    /// otherwise the key file, generating it on first use.
    pub fn load_unattended(seed_path: &Path, identity_path: &Path) -> Result<Self> {
        match Self::from_seed_file(seed_path) {
            Some(identity) => Ok(identity),
            None => Self::load_or_generate(identity_path),
        }
    }

    pub fn with_x25519_secret(mut self, secret: [u8; 32]) -> Self {
        self.x25519_secret = Some(secret);
        self
    }

    pub fn x25519_secret(&self) -> Option<&[u8; 32]> {
        self.x25519_secret.as_ref()
    }

    pub fn load_or_generate(path: &Path) -> Result<Self> {
        if path.exists() {
            Self::load(path)
        } else {
            let identity = Self::generate();
            identity.save(path)?;
            Ok(identity)
        }
    }

    pub fn peer_id(&self) -> &PeerId {
        &self.peer_id
    }

    pub fn keypair(&self) -> &Keypair {
        &self.keypair
    }

    pub fn public_key_str(&self) -> String {
        self.peer_id.to_base58()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn test_generate_identity() {
        let identity = Identity::generate();
        assert!(!identity.peer_id().to_string().is_empty());
    }

    #[test]
    fn test_save_and_load() {
        let temp_dir = env::temp_dir();
        let path = temp_dir.join("test_identity.key");

        let identity1 = Identity::generate();
        identity1.save(&path).unwrap();

        let identity2 = Identity::load(&path).unwrap();

        assert_eq!(identity1.peer_id(), identity2.peer_id());

        fs::remove_file(path).ok();
    }

    #[test]
    fn test_load_or_generate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");

        // First call generates
        let id1 = Identity::load_or_generate(&path).unwrap();
        assert!(path.exists());

        // Second call loads the same identity
        let id2 = Identity::load_or_generate(&path).unwrap();
        assert_eq!(id1.peer_id(), id2.peer_id());
    }

    #[test]
    fn seed_backed_identity_carries_the_encryption_key() {
        let dir = tempfile::tempdir().unwrap();
        let seed_path = dir.path().join("seed.enc");

        // No seed yet: an unencrypted seed is not reported, an identity key file is used instead.
        let legacy_path = dir.path().join("identity.key");
        let unattended = Identity::load_unattended(&seed_path, &legacy_path).unwrap();
        assert_eq!(unattended.x25519_secret(), None);

        let mut auth = crate::auth::AuthManager::new();
        auth.import_mnemonic("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about").unwrap();
        auth.save(&seed_path, None).unwrap();
        let from_seed = Identity::load_unattended(&seed_path, &legacy_path).unwrap();
        assert_ne!(from_seed.peer_id(), unattended.peer_id());
        assert!(from_seed.x25519_secret().is_some());

        // A password-protected seed needs the user, so it is not loaded unattended.
        let encrypted_path = dir.path().join("locked.enc");
        auth.save(&encrypted_path, Some("pw")).unwrap();
        assert!(Identity::from_seed_file(&encrypted_path).is_none());
        assert!(Identity::from_seed_file(&dir.path().join("missing")).is_none());
    }
}

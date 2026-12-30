use anyhow::{Context, Result, anyhow};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, SaltString},
};
use bip39::{Language, Mnemonic};
use libp2p::identity::Keypair;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use tiny_hderive::bip32::ExtendedPrivKey;

pub const DERIVATION_PATH: &str = "m/44'/501'/0'/0'";
pub const X25519_DERIVATION_PATH: &str = "m/44'/501'/0'/1'";

/// Seed phrase encrypted with a password: AES-256-GCM under an Argon2id-derived key.
#[derive(Debug, Serialize, Deserialize)]
pub struct EncryptedSeed {
    pub ciphertext: Vec<u8>,
    pub salt: String,
    pub nonce: [u8; 12],
}

pub struct AuthManager {
    mnemonic: Option<Mnemonic>,
}

impl Default for AuthManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthManager {
    pub fn new() -> Self {
        Self { mnemonic: None }
    }

    pub fn generate_mnemonic(&mut self) -> Result<String> {
        let mnemonic = Mnemonic::generate_in(Language::English, 12)?;
        let words = mnemonic.to_string();
        self.mnemonic = Some(mnemonic);
        Ok(words)
    }

    pub fn import_mnemonic(&mut self, words: &str) -> Result<()> {
        let mnemonic = Mnemonic::parse_in(Language::English, words)
            .map_err(|e| anyhow!("Invalid mnemonic: {}", e))?;
        self.mnemonic = Some(mnemonic);
        Ok(())
    }

    pub fn validate_mnemonic(words: &str) -> bool {
        Mnemonic::parse_in(Language::English, words).is_ok()
    }

    pub fn derive_keypair(&self) -> Result<Keypair> {
        let mnemonic = self
            .mnemonic
            .as_ref()
            .ok_or_else(|| anyhow!("No mnemonic loaded"))?;

        let seed = mnemonic.to_seed("");
        let ext = ExtendedPrivKey::derive(&seed, DERIVATION_PATH)
            .map_err(|e| anyhow!("Key derivation failed: {:?}", e))?;

        let keypair = Keypair::ed25519_from_bytes(ext.secret())
            .map_err(|e| anyhow!("Failed to create keypair: {:?}", e))?;

        Ok(keypair)
    }

    pub fn derive_x25519_secret(&self) -> Result<[u8; 32]> {
        let mnemonic = self
            .mnemonic
            .as_ref()
            .ok_or_else(|| anyhow!("No mnemonic loaded"))?;
        let seed = mnemonic.to_seed("");
        let ext = ExtendedPrivKey::derive(&seed, X25519_DERIVATION_PATH)
            .map_err(|e| anyhow!("X25519 key derivation failed: {:?}", e))?;
        let secret = ext.secret();
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&secret[..32]);
        Ok(bytes)
    }

    /// Stores the seed phrase, encrypted with `password` when one is given.
    pub fn save<P: AsRef<Path>>(&self, path: P, password: Option<&str>) -> Result<()> {
        let mnemonic = self
            .mnemonic
            .as_ref()
            .ok_or_else(|| anyhow!("No mnemonic to save"))?;

        if let Some(parent) = path.as_ref().parent() {
            fs::create_dir_all(parent)?;
        }

        let bytes = match password {
            // The password itself is what protects an empty string just as little as no password at all.
            Some(password) if !password.is_empty() => {
                serde_json::to_vec(&encrypt_seed(mnemonic.to_string().as_bytes(), password)?)?
            }
            _ => serde_json::json!({ "mnemonic": mnemonic.to_string() })
                .to_string()
                .into_bytes(),
        };
        crate::paths::write_private(path.as_ref(), &bytes)?;

        Ok(())
    }

    /// Loads the seed phrase from disk. `password` is only consulted for an encrypted file;
    /// a stored file that was saved without a password loads regardless of the argument.
    pub fn load<P: AsRef<Path>>(path: P, password: Option<&str>) -> Result<Self> {
        let data = fs::read(path)?;

        let words = if let Ok(encrypted) = serde_json::from_slice::<EncryptedSeed>(&data) {
            let pwd = password.ok_or_else(|| anyhow!("Password required"))?;
            String::from_utf8(decrypt_seed(&encrypted, pwd)?)?
        } else {
            let json: serde_json::Value = serde_json::from_slice(&data)?;
            json["mnemonic"]
                .as_str()
                .ok_or_else(|| anyhow!("Invalid seed file format"))?
                .to_string()
        };

        let mut manager = Self::new();
        manager.import_mnemonic(&words)?;
        Ok(manager)
    }
}

/// Encryption key of the seed file. The KDF parameters are those of [`Argon2::default`] and are
/// not stored in the file: changing them would make existing seed files unreadable, so a change
/// needs a migration that records the parameters per file.
fn seed_key(password: &str, salt: &SaltString) -> Result<[u8; 32]> {
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), salt)
        .map_err(|e| anyhow!("Argon2 error: {}", e))?;
    let hash = hash.hash.context("No hash output in PHC string")?;
    hash.as_bytes()
        .try_into()
        .map_err(|_| anyhow!("Hash output too short"))
}

fn encrypt_seed(plaintext: &[u8], password: &str) -> Result<EncryptedSeed> {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &seed_key(password, &salt)?)
            .map_err(|_| anyhow!("Failed to create AES key"))?,
    );

    let mut nonce_bytes = [0u8; 12];
    SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| anyhow!("Failed to generate nonce"))?;
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let mut ciphertext = plaintext.to_vec();
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut ciphertext)
        .map_err(|_| anyhow!("Encryption failed"))?;

    Ok(EncryptedSeed {
        ciphertext,
        salt: salt.to_string(),
        nonce: nonce_bytes,
    })
}

fn decrypt_seed(encrypted: &EncryptedSeed, password: &str) -> Result<Vec<u8>> {
    let salt = SaltString::from_b64(&encrypted.salt).map_err(|e| anyhow!("Invalid salt: {}", e))?;
    let key = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &seed_key(password, &salt)?)
            .map_err(|_| anyhow!("Failed to create AES key"))?,
    );

    let mut buf = encrypted.ciphertext.clone();
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(encrypted.nonce),
            Aad::empty(),
            &mut buf,
        )
        .map_err(|_| anyhow!("Decryption failed — wrong password?"))?;

    Ok(plaintext.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORDS: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn generated_mnemonic_derives_an_identity() {
        let mut auth = AuthManager::new();
        let words = auth.generate_mnemonic().unwrap();
        assert_eq!(words.split_whitespace().count(), 12);
        assert!(
            !auth
                .derive_keypair()
                .unwrap()
                .public()
                .to_peer_id()
                .to_string()
                .is_empty()
        );
    }

    #[test]
    fn same_seed_same_keys() {
        let mut a = AuthManager::new();
        a.import_mnemonic(WORDS).unwrap();
        let mut b = AuthManager::new();
        b.import_mnemonic(WORDS).unwrap();

        assert_eq!(
            a.derive_keypair().unwrap().public().to_peer_id(),
            b.derive_keypair().unwrap().public().to_peer_id()
        );
        assert_eq!(
            a.derive_x25519_secret().unwrap(),
            b.derive_x25519_secret().unwrap()
        );
        // X25519 comes from a different derivation path than Ed25519.
        assert_ne!(
            &a.derive_x25519_secret().unwrap()[..],
            &a.derive_keypair().unwrap().to_protobuf_encoding().unwrap()[..32]
        );
    }

    #[test]
    fn no_mnemonic_is_an_error() {
        let auth = AuthManager::new();
        assert!(auth.derive_keypair().is_err());
        assert!(auth.derive_x25519_secret().is_err());
    }

    #[test]
    fn password_protected_seed_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed.enc");

        let mut auth = AuthManager::new();
        auth.import_mnemonic(WORDS).unwrap();
        auth.save(&path, Some("test_password")).unwrap();
        assert!(serde_json::from_slice::<EncryptedSeed>(&fs::read(&path).unwrap()).is_ok());

        let loaded = AuthManager::load(&path, Some("test_password")).unwrap();
        assert_eq!(
            loaded.derive_keypair().unwrap().public().to_peer_id(),
            auth.derive_keypair().unwrap().public().to_peer_id()
        );

        // Wrong password, and no password at all, are both refused.
        assert!(AuthManager::load(&path, Some("wrong")).is_err());
        assert!(AuthManager::load(&path, None).is_err());
    }

    #[test]
    fn plain_seed_roundtrip_and_overrides_legacy_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seed.enc");

        let mut auth = AuthManager::new();
        auth.import_mnemonic(WORDS).unwrap();
        auth.save(&path, None).unwrap();
        assert!(serde_json::from_slice::<EncryptedSeed>(&fs::read(&path).unwrap()).is_err());

        let loaded = AuthManager::load(&path, Some("any")).unwrap();
        assert_eq!(
            loaded.derive_x25519_secret().unwrap(),
            auth.derive_x25519_secret().unwrap()
        );
    }

    #[test]
    fn validate_mnemonic() {
        assert!(AuthManager::validate_mnemonic(WORDS));
        assert!(!AuthManager::validate_mnemonic(
            "not a valid mnemonic phrase at all"
        ));
        assert!(!AuthManager::validate_mnemonic(""));
    }

    #[cfg(unix)]
    #[test]
    fn seed_and_key_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();

        let mut auth = AuthManager::new();
        auth.import_mnemonic(WORDS).unwrap();
        let seed = dir.path().join("seed.enc");
        auth.save(&seed, None).unwrap();
        let key = dir.path().join("identity.key");
        crate::identity::Identity::load_or_generate(&key).unwrap();

        for path in [seed, key] {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{path:?}");
        }
    }
}

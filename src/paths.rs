//! Where the app keeps its data.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Locations of everything the app keeps on disk, all under one base directory.
#[derive(Debug, Clone)]
pub struct Paths {
    base_dir: PathBuf,
}

impl Paths {
    /// Layout for development and the CLI: `VIDEOCALLS_STORAGE_PATH`, or `.videocalls` in the
    /// directory the app was started from.
    pub fn local() -> Self {
        Self {
            base_dir: env_base_dir().unwrap_or_else(|| PathBuf::from(".videocalls")),
        }
    }

    /// Layout of an installed app: the OS application-data directory, which does not depend on
    /// where the app was launched from. `VIDEOCALLS_STORAGE_PATH` still wins.
    pub fn installed(system_dir: PathBuf) -> Self {
        Self {
            base_dir: env_base_dir().unwrap_or(system_dir),
        }
    }

    /// Everything under one explicitly chosen directory.
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Local database (messages, contacts, transfers, queues).
    pub fn db_dir(&self) -> PathBuf {
        self.base_dir.join("storage")
    }

    pub fn kad_store_dir(&self) -> PathBuf {
        self.db_dir().join("kad_store")
    }

    /// Files received from peers, one subdirectory per transfer.
    pub fn downloads_dir(&self) -> PathBuf {
        self.db_dir().join("downloads")
    }

    pub fn seed_path(&self) -> PathBuf {
        self.base_dir.join("seed.enc")
    }

    /// Legacy key file, used when there is no seed.
    pub fn identity_path(&self) -> PathBuf {
        self.base_dir.join("identity.key")
    }
}

fn env_base_dir() -> Option<PathBuf> {
    std::env::var_os("VIDEOCALLS_STORAGE_PATH")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Writes a file with the seed or a private key in it so that only its owner can read it.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_lives_under_the_base_directory() {
        let paths = Paths::new(Path::new("/data/videocalls"));
        assert_eq!(paths.base_dir(), Path::new("/data/videocalls"));
        assert_eq!(paths.db_dir(), Path::new("/data/videocalls/storage"));
        assert_eq!(
            paths.kad_store_dir(),
            Path::new("/data/videocalls/storage/kad_store")
        );
        assert_eq!(
            paths.downloads_dir(),
            Path::new("/data/videocalls/storage/downloads")
        );
        assert_eq!(paths.seed_path(), Path::new("/data/videocalls/seed.enc"));
        assert_eq!(
            paths.identity_path(),
            Path::new("/data/videocalls/identity.key")
        );
    }
}

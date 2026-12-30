# Videocalls

Decentralized peer-to-peer video calls, messaging, and file sharing — built with Rust, libp2p, Tauri, and React.

No servers. No accounts. Your keys, your data.

## Features

- **P2P networking** — libp2p with QUIC/TCP transport, Noise encryption, Kademlia DHT, mDNS discovery
- **Video & audio calls** — WebRTC with adaptive bitrate, ICE restart, DataChannel chat
- **Encrypted messaging** — end-to-end encrypted via X25519 + AES-256-GCM, offline queue and DHT mailbox
- **File transfers** — chunked P2P file sharing
- **Seed-phrase auth** — BIP39 mnemonic-based identity, HD key derivation, optional password protection
- **Offline-first** — sled local storage, message queuing
- **Channels** — GossipSub pub/sub (CLI only, not encrypted)

## Architecture

```
src/              Rust core library (P2P, crypto, storage, protocol)
src-tauri/        Tauri desktop bridge (commands, events)
ui/               React + TypeScript frontend
```

### Core modules

| Module | Description |
|--------|-------------|
| `network` | libp2p client: transport, behaviour, private Kademlia DHT, GossipSub |
| `node` | Server side of the network (`videocalls-node`): bootstrap, DHT server, relay — see [deploy/README.md](deploy/README.md) |
| `crypto` | X25519 key exchange, Ed25519 signatures, Blake3 hashing, Argon2 KDF |
| `identity` | Peer identity, BIP39 seed, HD derivation |
| `auth` | Seed encryption, session management |
| `storage` | sled (messages, contacts, transfers, queues, DHT records) |
| `protocol` | Wire protocol definitions, message types |
| `paths` | Data directory locations (seed, database, downloads) |

See [docs/FEATURES.md](docs/FEATURES.md) for a detailed description of what is implemented, and [docs/CODE_REVIEW.md](docs/CODE_REVIEW.md) for known issues.

## Prerequisites

- **Rust** >= 1.88 (edition 2024, let-chains)
- **Node.js** >= 18
- Platform dependencies for Tauri: [tauri.app/start/prerequisites](https://tauri.app/start/prerequisites/). The Tauri CLI comes with the UI (`@tauri-apps/cli`); a global install is not needed.

## Quick start

```bash
# Install UI dependencies
cd ui && npm install && cd ..

# Run in development mode (from the ui folder; the script changes to the repository root itself)
cd ui && npm run tauri:dev

# Build the desktop application
make build-app

# Run the network node (bootstrap, DHT server, relay) — see deploy/README.md
make build-node
```

How to run two nodes, what to try and what cannot be checked locally: [docs/LOCAL-TESTING.md](docs/LOCAL-TESTING.md).

The core library and the desktop crate form one Cargo workspace: `Cargo.lock` is tracked and both build into `target/`.

## Makefile

```bash
make check           # Everything a change should pass: fmt-check + lint + test
make test            # Run all tests (Rust + UI)
make test-rust       # cargo test --workspace
make test-ui         # vitest run
make test-ui-watch   # vitest in watch mode
make lint            # clippy -D warnings (both crates) + tsc --noEmit
make fmt             # cargo fmt --all
make build           # Build everything
make build-node      # videocalls-node: the server side of the network
make build-app       # Desktop installer (tauri build)
make help            # Show all targets
```

## Tech stack

| Layer | Stack |
|-------|-------|
| Networking | libp2p 0.56 (QUIC, TCP, Noise, Yamux, Kademlia, GossipSub, mDNS, Autonat, Identify) |
| Crypto | ed25519-dalek (via libp2p), x25519-dalek, AES-256-GCM (ring), blake3, argon2, bip39 |
| Storage | sled |
| Desktop | Tauri 2 |
| Frontend | React 18, TypeScript, Vite |
| Testing | `cargo test`, Vitest |

## License

[MIT](LICENSE)

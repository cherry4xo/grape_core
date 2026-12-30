use async_trait::async_trait;
use futures::prelude::*;
use libp2p::request_response::{self, ProtocolSupport};
use serde::{Deserialize, Serialize};
use std::io;

pub const FILE_CHUNK_SIZE: usize = 256 * 1024;
/// Files are buffered and encrypted in memory whole, so their size is capped.
pub const MAX_FILE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
/// Longer text messages would not fit a DHT mailbox record (see `network::mailbox`).
pub const MAX_MESSAGE_LEN: usize = 16 * 1024;
/// Largest frame we ever expect: a file chunk plus the GCM tag and the nonce, with headroom for metadata.
pub const MAX_FRAME_SIZE: usize = FILE_CHUNK_SIZE + 1024;

/// All payloads between peers. There is no plaintext variant: text always travels as `EncryptedText`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Message {
    /// X25519 public key (32 bytes), exchanged over the Noise-authenticated channel.
    KeyExchange {
        public_key: Vec<u8>,
    },

    /// `message_id` travels in the clear: it doubles as the AES-GCM AAD and lets the receiver drop duplicates.
    EncryptedText {
        message_id: String,
        ciphertext: Vec<u8>,
        timestamp: i64,
    },

    Pong,

    FileOffer {
        transfer_id: String,
        file_name: String,
        file_size: u64,
        total_chunks: u32,
        mime_type: Option<String>,
        caption: String,
        message_id: String,
    },
    FileChunk {
        transfer_id: String,
        chunk_index: u32,
        data: Vec<u8>,
    },
    FileAck {
        transfer_id: String,
        chunk_index: u32,
    },
    FileComplete {
        transfer_id: String,
    },
    /// The receiver refuses a file offer, or aborts a transfer it can no longer continue.
    FileReject {
        transfer_id: String,
        reason: String,
    },

    CallSignal {
        call_id: String,
        signal_json: String,
    },

    MailboxAck {
        message_ids: Vec<String>,
    },

    /// The recipient opened the conversation: these messages of ours have been read.
    ReadReceipt {
        message_ids: Vec<String>,
    },
}

impl Message {
    /// Number of chunks a file of `file_size` bytes is split into.
    pub fn chunk_count(file_size: u64) -> u32 {
        file_size.div_ceil(FILE_CHUNK_SIZE as u64) as u32
    }
}

#[derive(Debug, Clone)]
pub struct MessageProtocol;

impl MessageProtocol {
    pub const PROTOCOL_NAME: &'static str = "/videocalls/message/1.0.0";
}

impl AsRef<str> for MessageProtocol {
    fn as_ref(&self) -> &str {
        Self::PROTOCOL_NAME
    }
}

#[derive(Clone, Default)]
pub struct MessageCodec;

async fn read_frame<T: AsyncRead + Unpin + Send>(io: &mut T) -> io::Result<Message> {
    let mut len_bytes = [0u8; 4];
    io.read_exact(&mut len_bytes).await?;
    let len = u32::from_be_bytes(len_bytes) as usize;
    // The length comes from the remote peer: never allocate more than a legitimate frame needs.
    if len > MAX_FRAME_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {len}"),
        ));
    }
    let mut data = vec![0u8; len];
    io.read_exact(&mut data).await?;
    bincode::deserialize(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

async fn write_frame<T: AsyncWrite + Unpin + Send>(io: &mut T, message: Message) -> io::Result<()> {
    let data =
        bincode::serialize(&message).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    io.write_all(&(data.len() as u32).to_be_bytes()).await?;
    io.write_all(&data).await?;
    io.flush().await
}

#[async_trait]
impl request_response::Codec for MessageCodec {
    type Protocol = MessageProtocol;
    type Request = Message;
    type Response = Message;

    async fn read_request<T>(&mut self, _: &Self::Protocol, io: &mut T) -> io::Result<Self::Request>
    where
        T: AsyncRead + Unpin + Send,
    {
        read_frame(io).await
    }

    async fn read_response<T>(
        &mut self,
        _: &Self::Protocol,
        io: &mut T,
    ) -> io::Result<Self::Response>
    where
        T: AsyncRead + Unpin + Send,
    {
        read_frame(io).await
    }

    async fn write_request<T>(
        &mut self,
        _: &Self::Protocol,
        io: &mut T,
        req: Self::Request,
    ) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, req).await
    }

    async fn write_response<T>(
        &mut self,
        _: &Self::Protocol,
        io: &mut T,
        res: Self::Response,
    ) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write_frame(io, res).await
    }
}

pub fn create_behaviour() -> request_response::Behaviour<MessageCodec> {
    // The default 10 s is tight for a slow link or a peer that writes a large file to disk before
    // answering `FileComplete`.
    let config = request_response::Config::default()
        .with_request_timeout(std::time::Duration::from_secs(60));
    request_response::Behaviour::new(
        std::iter::once((MessageProtocol, ProtocolSupport::Full)),
        config,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::io::Cursor;
    use libp2p::request_response::Codec;

    fn all_variants() -> Vec<Message> {
        vec![
            Message::KeyExchange {
                public_key: vec![1, 2, 3],
            },
            Message::EncryptedText {
                message_id: "m1".into(),
                ciphertext: vec![4, 5, 6],
                timestamp: 456,
            },
            Message::Pong,
            Message::FileOffer {
                transfer_id: "t1".into(),
                file_name: "f.txt".into(),
                file_size: 1024,
                total_chunks: 4,
                mime_type: Some("text/plain".into()),
                caption: "cap".into(),
                message_id: "m1".into(),
            },
            Message::FileChunk {
                transfer_id: "t1".into(),
                chunk_index: 0,
                data: vec![7, 8],
            },
            Message::FileAck {
                transfer_id: "t1".into(),
                chunk_index: 0,
            },
            Message::FileComplete {
                transfer_id: "t1".into(),
            },
            Message::FileReject {
                transfer_id: "t1".into(),
                reason: "too large".into(),
            },
            Message::CallSignal {
                call_id: "c1".into(),
                signal_json: r#"{"type":"offer"}"#.into(),
            },
            Message::MailboxAck {
                message_ids: vec!["m1".into(), "m2".into()],
            },
            Message::ReadReceipt {
                message_ids: vec!["m1".into()],
            },
        ]
    }

    #[test]
    fn every_variant_roundtrips_through_bincode() {
        for msg in all_variants() {
            let encoded = bincode::serialize(&msg).unwrap();
            let decoded: Message = bincode::deserialize(&encoded).unwrap();
            assert_eq!(encoded, bincode::serialize(&decoded).unwrap());
        }
    }

    #[test]
    fn largest_legitimate_frame_fits_the_limit() {
        let chunk = Message::FileChunk {
            transfer_id: "x".repeat(64),
            chunk_index: u32::MAX,
            data: vec![0u8; FILE_CHUNK_SIZE + 28],
        };
        assert!(bincode::serialize(&chunk).unwrap().len() <= MAX_FRAME_SIZE);
    }

    #[test]
    fn chunk_count_matches_splitting() {
        assert_eq!(Message::chunk_count(0), 0);
        assert_eq!(Message::chunk_count(1), 1);
        assert_eq!(Message::chunk_count(FILE_CHUNK_SIZE as u64), 1);
        assert_eq!(Message::chunk_count(FILE_CHUNK_SIZE as u64 + 1), 2);
        assert_eq!(Message::chunk_count(MAX_FILE_SIZE), 8192);
        for size in [
            0,
            1,
            FILE_CHUNK_SIZE as u64 - 1,
            3 * FILE_CHUNK_SIZE as u64 + 5,
        ] {
            assert_eq!(
                Message::chunk_count(size) as usize,
                vec![0u8; size as usize].chunks(FILE_CHUNK_SIZE).len()
            );
        }
    }

    #[tokio::test]
    async fn codec_roundtrip_request_and_response() {
        let mut codec = MessageCodec;
        for msg in all_variants() {
            let mut buf = Vec::new();
            codec
                .write_request(&MessageProtocol, &mut Cursor::new(&mut buf), msg.clone())
                .await
                .unwrap();
            let decoded = codec
                .read_request(&MessageProtocol, &mut Cursor::new(&buf))
                .await
                .unwrap();
            assert_eq!(
                bincode::serialize(&decoded).unwrap(),
                bincode::serialize(&msg).unwrap()
            );

            let mut buf = Vec::new();
            codec
                .write_response(&MessageProtocol, &mut Cursor::new(&mut buf), msg.clone())
                .await
                .unwrap();
            let decoded = codec
                .read_response(&MessageProtocol, &mut Cursor::new(&buf))
                .await
                .unwrap();
            assert_eq!(
                bincode::serialize(&decoded).unwrap(),
                bincode::serialize(&msg).unwrap()
            );
        }
    }

    #[tokio::test]
    async fn oversized_frame_length_is_rejected_without_allocation() {
        // A peer announces a 4 GiB frame; the codec must refuse before reading the body.
        let announced = (u32::MAX).to_be_bytes();
        let mut codec = MessageCodec;
        let err = codec
            .read_request(&MessageProtocol, &mut Cursor::new(&announced))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let just_over = ((MAX_FRAME_SIZE + 1) as u32).to_be_bytes();
        let err = codec
            .read_response(&MessageProtocol, &mut Cursor::new(&just_over))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn garbage_frame_is_rejected() {
        let mut frame = (3u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&[0xff, 0xff, 0xff]);
        let mut codec = MessageCodec;
        let err = codec
            .read_request(&MessageProtocol, &mut Cursor::new(&frame))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}

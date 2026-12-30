import { useEffect, useRef } from 'react';
import { listen } from '@tauri-apps/api/event';

/**
 * Payloads of the network events the backend emits.
 * Field names come from the Rust side, hence snake_case.
 */

export interface PeerConnectedEvent {
  peer_id: string;
}

export interface PeerDiscoveredEvent {
  peer_id: string;
  address: string;
}

export interface MessageReceivedEvent {
  peer_id: string;
  message_id: string;
  message: string;
}

export interface MessageDeliveredEvent {
  peer_id: string;
  message_id: string;
}

export interface ChannelMessageEvent {
  topic: string;
  peer_id: string;
  message: string;
}

export interface FileReceivedEvent {
  peer_id: string;
  transfer_id: string;
  message_id: string;
  file_name: string;
  file_path: string;
  size: number;
  mime_type: string | null;
  caption: string;
}

export interface FileTransferProgressEvent {
  peer_id: string;
  transfer_id: string;
  chunks_done: number;
  total_chunks: number;
}

export interface FileTransferFailedEvent {
  peer_id: string;
  transfer_id: string;
  reason: string;
}

export interface FileTransferCompletedEvent {
  peer_id: string;
  transfer_id: string;
}

export interface MailboxMessage {
  id: string;
  content: string;
  timestamp: number;
}

export interface MailboxMessagesReceivedEvent {
  peer_id: string;
  messages: MailboxMessage[];
}

export interface MailboxMessageIdsEvent {
  peer_id: string;
  message_ids: string[];
}

/** The peer opened the conversation: these messages of ours have been read. */
export type MessagesReadEvent = MailboxMessageIdsEvent;

export function useNetworkEvents(callbacks: {
  onPeerConnected?: (event: PeerConnectedEvent) => void;
  onPeerDisconnected?: (event: PeerConnectedEvent) => void;
  /** A conversation may have appeared or changed for a peer other than the one that is open. */
  onConversationChanged?: () => void;
}) {
  const callbacksRef = useRef(callbacks);
  useEffect(() => {
    callbacksRef.current = callbacks;
  });

  useEffect(() => {
    const subscriptions = [
      listen<PeerConnectedEvent>('peer-connected', (event) => {
        callbacksRef.current.onPeerConnected?.(event.payload);
      }),
      listen<PeerConnectedEvent>('peer-disconnected', (event) => {
        callbacksRef.current.onPeerDisconnected?.(event.payload);
      }),
      ...[
        'message-received',
        'mailbox-messages-received',
        'file-received',
        'file-transfer-progress',
      ].map((name) => listen(name, () => callbacksRef.current.onConversationChanged?.())),
    ];
    return () => {
      subscriptions.forEach((subscription) => subscription.then((unlisten) => unlisten()));
    };
  }, []); // subscribe once on mount
}

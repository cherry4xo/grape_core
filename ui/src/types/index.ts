export interface Contact {
  peer_id: string;
  name: string | null;
  last_seen: number | null;
  is_manual: boolean;
}

export interface Message {
  id: string;
  chat_id: string;
  sender: string;
  content: string;
  timestamp: number;
  is_outgoing: boolean;
  /** `delivered` = stored on the other device, `read` = the other person saw it. */
  delivery_status: 'queued' | 'dht_pending' | 'sent' | 'delivered' | 'read';
  file_transfer_id?: string;
}

export interface FileTransfer {
  id: string;
  chat_id: string;
  file_name: string;
  file_size: number;
  total_chunks: number;
  chunks_done: number;
  local_path: string | null;
  is_outgoing: boolean;
  status: 'pending' | 'queued' | 'in_progress' | 'completed' | 'failed';
  timestamp: number;
  mime_type: string | null;
}

export interface PeerInfo {
  peer_id: string;
  addresses: string[];
}

export type CallType = 'audio' | 'video';

export type BitrateLevel = 'high' | 'medium' | 'low';

export interface CallChatMessage {
  id: string;
  text: string;
  timestamp: number;
  fromSelf: boolean;
}

/** Tells the peer what it is receiving from us; travels over the call's data channel. */
export interface CallMediaState {
  control: 'media';
  /** The peer gets no camera picture from us right now. */
  videoOff: boolean;
}

export type CallStatus = 'idle' | 'calling' | 'ringing' | 'connected' | 'ended';

export interface CallState {
  status: CallStatus;
  peerId: string | null;
  peerName: string | null;
  callId: string | null;
  callType: CallType;
  isMuted: boolean,
  isVideoOff: boolean;
  isSharingScreen: boolean;
  /** The peer switched its camera off: its picture is not to be shown. */
  remoteVideoOff: boolean;
  startTime: number | null;
  offerSdp?: string;
}

/** How this device is attached to the network; field names come from the Rust side. */
export interface NetworkStatus {
    has_bootstrap_nodes: boolean;
    dht_ready: boolean;
    relay_reserved: boolean;
}

/** The outcome of looking a peer up in the DHT. */
export interface PeerAddressFoundEvent {
    peer_id: string;
    addresses: string[];
}

export interface PeerAddressNotFoundEvent {
    peer_id: string;
}

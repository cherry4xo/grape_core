import { MY_PEER_ID, bc, knownPeers } from './peer-state';

export async function invoke(cmd: string, args?: Record<string, unknown>): Promise<unknown> {
  switch (cmd) {
    case 'auth_has_seed':
      return true;
    case 'auth_is_encrypted':
      return false;
    case 'auth_load_seed':
      return;
    case 'get_peer_id':
      return MY_PEER_ID;
    case 'get_contacts':
      return [...knownPeers.entries()].map(([id, p]) => ({
        peer_id: id,
        name: p.name,
        last_seen: Date.now(),
        is_manual: true,
      }));
    case 'get_chat_peers':
      return [];
    case 'get_messages':
      return [];
    case 'get_file_transfers':
      return [];
    case 'send_message':
      bc.postMessage({
        type: 'message',
        from: MY_PEER_ID,
        to: args?.peerId,
        message: args?.message,
      });
      return;
    case 'send_call_signal':
      bc.postMessage({
        type: 'signal',
        from: MY_PEER_ID,
        to: args?.peerId,
        callId: args?.callId,
        signalJson: args?.signalJson,
      });
      return;
    default:
      return;
  }
}

// Stable per-tab peer ID (each tab gets its own via sessionStorage)
const stored = sessionStorage.getItem('vc-mock-peer-id');
export const MY_PEER_ID = stored ?? `12D3KooW${crypto.randomUUID().replace(/-/g, '').slice(0, 40)}`;
if (!stored) sessionStorage.setItem('vc-mock-peer-id', MY_PEER_ID);

// BroadcastChannel for cross-tab communication
export const bc = new BroadcastChannel('vc-signaling');

// Known remote peers
export const knownPeers = new Map<string, { name: string }>();

// Event listener registry
type Callback = (event: { payload: unknown }) => void;
export const listeners = new Map<string, Set<Callback>>();

export function dispatchEvent(name: string, payload: unknown) {
  const set = listeners.get(name);
  if (!set) return;
  for (const cb of set) {
    try { cb({ payload }); } catch (e) { console.error(`[mock] listener error for ${name}:`, e); }
  }
}

export function addListener(name: string, cb: Callback): () => void {
  let set = listeners.get(name);
  if (!set) {
    set = new Set();
    listeners.set(name, set);
  }
  set.add(cb);
  return () => { set!.delete(cb); };
}

// BroadcastChannel message handler
bc.onmessage = (event) => {
  const { type, ...data } = event.data;
  if (type === 'announce' && data.peerId !== MY_PEER_ID) {
    knownPeers.set(data.peerId, { name: 'Browser Peer' });
    // Reply so newly opened tabs discover us
    bc.postMessage({ type: 'announce-reply', peerId: MY_PEER_ID });
    dispatchEvent('peer-connected', { peer_id: data.peerId });
  }
  if (type === 'announce-reply' && data.peerId !== MY_PEER_ID) {
    knownPeers.set(data.peerId, { name: 'Browser Peer' });
    dispatchEvent('peer-connected', { peer_id: data.peerId });
  }
  if (type === 'signal' && data.to === MY_PEER_ID) {
    dispatchEvent('call-signal', {
      peer_id: data.from,
      call_id: data.callId,
      signal_json: data.signalJson,
    });
  }
  if (type === 'message' && data.to === MY_PEER_ID) {
    dispatchEvent('message-received', {
      peer_id: data.from,
      message: data.message,
    });
  }
};

// Announce presence — delay to let React mount and register listeners first
function announce() {
  bc.postMessage({ type: 'announce', peerId: MY_PEER_ID });
}

// Immediate announce (discovered by already-open tabs whose listeners are ready)
announce();
// Delayed re-announce (gives THIS tab's React tree time to mount and subscribe)
setTimeout(announce, 500);
setTimeout(announce, 2000);

console.log(`[mock] Browser mode active. PeerId: ${MY_PEER_ID.slice(0, 16)}...`);

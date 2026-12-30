import { vi } from 'vitest';

// Exported references — set by constructors, allow tests to access PC/DC created inside the hook
export let lastCreatedPC: MockRTCPeerConnection | null = null;
export let lastCreatedDC: MockRTCDataChannel | null = null;

class MockMediaStreamTrack {
  kind: string;
  id: string;
  label: string;
  enabled = true;
  readyState: 'live' | 'ended' = 'live';
  onmute: (() => void) | null = null;
  onunmute: (() => void) | null = null;
  onended: (() => void) | null = null;

  constructor(kind: string) {
    this.kind = kind;
    this.id = crypto.randomUUID();
    this.label = `Mock ${kind} track`;
  }

  stop() {
    this.readyState = 'ended';
  }

  applyConstraints() {
    return Promise.resolve();
  }

  clone() {
    return new MockMediaStreamTrack(this.kind);
  }
}

class MockMediaStream {
  id: string;
  private tracks: MockMediaStreamTrack[];

  constructor(tracks?: MockMediaStreamTrack[]) {
    this.id = crypto.randomUUID();
    this.tracks = tracks ?? [];
  }

  getTracks() { return [...this.tracks]; }
  getAudioTracks() { return this.tracks.filter(t => t.kind === 'audio'); }
  getVideoTracks() { return this.tracks.filter(t => t.kind === 'video'); }
  addTrack(track: MockMediaStreamTrack) { this.tracks.push(track); }
  removeTrack(track: MockMediaStreamTrack) {
    this.tracks = this.tracks.filter(t => t.id !== track.id);
  }
}

class MockRTCPeerConnection {
  localDescription: RTCSessionDescription | null = null;
  remoteDescription: RTCSessionDescription | null = null;
  connectionState: RTCPeerConnectionState = 'new';
  signalingState: RTCSignalingState = 'stable';
  iceConnectionState: RTCIceConnectionState = 'new';
  iceGatheringState: RTCIceGatheringState = 'new';

  onicecandidate: ((ev: { candidate: RTCIceCandidate | null }) => void) | null = null;
  ontrack: ((ev: { track: MockMediaStreamTrack; streams: MockMediaStream[] }) => void) | null = null;
  onconnectionstatechange: (() => void) | null = null;
  oniceconnectionstatechange: (() => void) | null = null;
  onicegatheringstatechange: (() => void) | null = null;
  onsignalingstatechange: (() => void) | null = null;
  onnegotiationneeded: (() => void) | null = null;
  ondatachannel: ((ev: { channel: MockRTCDataChannel }) => void) | null = null;

  private senders: MockRTCSender[] = [];

  // ABR test support: populate this map before triggering ABR interval
  _statsEntries: Map<string, Record<string, unknown>> = new Map();

  constructor() {
    // eslint-disable-next-line @typescript-eslint/no-this-alias
    lastCreatedPC = this;
  }

  addTrack(track: MockMediaStreamTrack, _stream: MockMediaStream) {
    const sender = new MockRTCSender(track);
    this.senders.push(sender);
    return sender;
  }

  getSenders() { return [...this.senders]; }

  createOffer() {
    return Promise.resolve({ type: 'offer' as const, sdp: 'mock-offer-sdp' });
  }

  createAnswer() {
    return Promise.resolve({ type: 'answer' as const, sdp: 'mock-answer-sdp' });
  }

  setLocalDescription(desc: RTCSessionDescriptionInit) {
    this.localDescription = desc as RTCSessionDescription;
    this.signalingState = desc.type === 'offer' ? 'have-local-offer' : 'stable';
    return Promise.resolve();
  }

  setRemoteDescription(desc: RTCSessionDescriptionInit) {
    this.remoteDescription = desc as RTCSessionDescription;
    if (desc.type === 'offer') {
      this.signalingState = 'have-remote-offer';
    } else if (desc.type === 'answer') {
      this.signalingState = 'stable';
    }
    return Promise.resolve();
  }

  addIceCandidate = vi.fn().mockResolvedValue(undefined);

  restartIce = vi.fn();

  createDataChannel(label: string, _options?: RTCDataChannelInit) {
    const dc = new MockRTCDataChannel(label);
    lastCreatedDC = dc;
    return dc;
  }

  getStats() {
    return Promise.resolve(this._statsEntries);
  }

  close() {
    this.connectionState = 'closed';
    this.signalingState = 'closed';
  }
}

class MockRTCSender {
  track: MockMediaStreamTrack | null;
  constructor(track: MockMediaStreamTrack) { this.track = track; }
  getParameters() { return { encodings: [{}] }; }
  setParameters = vi.fn().mockResolvedValue(undefined);
  replaceTrack = vi.fn((t: MockMediaStreamTrack) => { this.track = t; return Promise.resolve(); });
}

class MockRTCDataChannel {
  label: string;
  readyState: RTCDataChannelState = 'open';
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: ((e: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  send = vi.fn();
  close() { this.readyState = 'closed'; }
  constructor(label: string) { this.label = label; }
}

export function setupWebRTCMocks() {
  lastCreatedPC = null;
  lastCreatedDC = null;

  globalThis.RTCPeerConnection = MockRTCPeerConnection as unknown as typeof RTCPeerConnection;
  globalThis.MediaStream = MockMediaStream as unknown as typeof MediaStream;

  Object.defineProperty(globalThis.navigator, 'mediaDevices', {
    value: {
      getUserMedia: vi.fn().mockResolvedValue(
        new MockMediaStream([
          new MockMediaStreamTrack('audio'),
          new MockMediaStreamTrack('video'),
        ])
      ),
      getDisplayMedia: vi.fn().mockResolvedValue(
        new MockMediaStream([new MockMediaStreamTrack('video')])
      ),
    },
    writable: true,
    configurable: true,
  });
}

export { MockRTCPeerConnection, MockMediaStream, MockMediaStreamTrack, MockRTCDataChannel, MockRTCSender };

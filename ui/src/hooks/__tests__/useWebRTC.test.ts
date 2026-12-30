import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { mockInvoke, mockListen } from '../../test/mocks/tauri';
import { lastCreatedPC, lastCreatedDC } from '../../test/mocks/webrtc';
import { useWebRTC } from '../useWebRTC';

// Capture the call-signal listener callback for simulating incoming signals
let signalCallback: ((event: { payload: { peer_id: string; call_id: string; signal_json: string } }) => void) | null = null;

beforeEach(() => {
  mockInvoke.mockReset();
  mockInvoke.mockResolvedValue(undefined);
  signalCallback = null;

  mockListen.mockReset();
  mockListen.mockImplementation((event: string, cb: (event: unknown) => void) => {
    if (event === 'call-signal') {
      signalCallback = cb as typeof signalCallback;
    }
    return Promise.resolve(() => {});
  });
});

describe('useWebRTC', () => {
  it('initial state is idle', () => {
    const { result } = renderHook(() => useWebRTC());
    expect(result.current.callState.status).toBe('idle');
    expect(result.current.callState.peerId).toBeNull();
    expect(result.current.callState.callId).toBeNull();
    expect(result.current.callState.isMuted).toBe(false);
    expect(result.current.callState.isVideoOff).toBe(false);
  });

  it('startCall transitions to calling', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer123', 'Alice', 'video');
    });

    expect(result.current.callState.status).toBe('calling');
    expect(result.current.callState.peerId).toBe('peer123');
    expect(result.current.callState.callType).toBe('video');
    expect(mockInvoke).toHaveBeenCalledWith(
      'send_call_signal',
      expect.objectContaining({ peerId: 'peer123' }),
    );
  });

  it('hangup sends signal and cleans up', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'audio');
    });

    await act(async () => {
      await result.current.hangup();
    });

    expect(result.current.callState.status).toBe('idle');
    // hangup sends a hangup signal
    const hangupCalls = mockInvoke.mock.calls.filter(
      (c: unknown[]) => c[0] === 'send_call_signal' && (c[1] as { signalJson: string }).signalJson.includes('hangup')
    );
    expect(hangupCalls.length).toBe(1);
  });

  it('rejectCall sends reject signal', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.rejectCall('peer1', 'call1');
    });

    expect(mockInvoke).toHaveBeenCalledWith('send_call_signal', {
      peerId: 'peer1',
      callId: 'call1',
      signalJson: JSON.stringify({ type: 'reject' }),
    });
    expect(result.current.callState.status).toBe('idle');
  });

  it('toggleMute toggles audio track', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'audio');
    });

    act(() => {
      result.current.toggleMute();
    });
    expect(result.current.callState.isMuted).toBe(true);

    act(() => {
      result.current.toggleMute();
    });
    expect(result.current.callState.isMuted).toBe(false);
  });

  it('toggleVideo toggles video track', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    act(() => {
      result.current.toggleVideo();
    });
    expect(result.current.callState.isVideoOff).toBe(true);

    act(() => {
      result.current.toggleVideo();
    });
    expect(result.current.callState.isVideoOff).toBe(false);
  });

  it('incoming offer sets ringing state', async () => {
    const onIncoming = vi.fn();
    renderHook(() => useWebRTC(onIncoming));

    expect(signalCallback).not.toBeNull();

    await act(async () => {
      signalCallback!({
        payload: {
          peer_id: 'remote-peer',
          call_id: 'call-abc',
          signal_json: JSON.stringify({ type: 'offer', sdp: 'v=0...', call_type: 'video' }),
        },
      });
    });

    expect(onIncoming).toHaveBeenCalledWith(
      expect.objectContaining({
        status: 'ringing',
        peerId: 'remote-peer',
        callId: 'call-abc',
        callType: 'video',
      }),
    );
  });

  it('answerCall transitions toward connected', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.answerCall('peer1', 'call1', 'v=0\r\n...', 'video');
    });

    // After answerCall, sendCallSignal should be called with an answer
    const answerCalls = mockInvoke.mock.calls.filter(
      (c: unknown[]) => c[0] === 'send_call_signal' && (c[1] as { signalJson: string }).signalJson.includes('answer')
    );
    expect(answerCalls.length).toBe(1);
  });
});

// ── Area 1: Signal Flow ─────────────────────────────────────────────────────
describe('useWebRTC — Signal Flow', () => {
  it('receiving answer sets remote description', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;
    expect(pc).not.toBeNull();

    // Simulate receiving answer from peer
    await act(async () => {
      signalCallback!({
        payload: {
          peer_id: 'peer1',
          call_id: result.current.callState.callId!,
          signal_json: JSON.stringify({ type: 'answer', sdp: 'remote-answer-sdp' }),
        },
      });
    });

    expect(pc.remoteDescription).toEqual(
      expect.objectContaining({ type: 'answer', sdp: 'remote-answer-sdp' }),
    );
  });

  it('ICE candidates buffered before answer, drained after', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;
    pc.addIceCandidate.mockClear();

    // Send ICE candidate before answer — should be buffered
    await act(async () => {
      signalCallback!({
        payload: {
          peer_id: 'peer1',
          call_id: result.current.callState.callId!,
          signal_json: JSON.stringify({
            type: 'ice_candidate',
            candidate: 'candidate:1 1 UDP 2130706431 192.168.1.1 5000 typ host',
            sdp_mid: '0',
            sdp_mline_index: 0,
          }),
        },
      });
    });

    // addIceCandidate should NOT have been called (buffered)
    expect(pc.addIceCandidate).not.toHaveBeenCalled();

    // Now send answer — should drain buffered candidates
    await act(async () => {
      signalCallback!({
        payload: {
          peer_id: 'peer1',
          call_id: result.current.callState.callId!,
          signal_json: JSON.stringify({ type: 'answer', sdp: 'remote-answer-sdp' }),
        },
      });
    });

    // After answer, the buffered candidate should be drained
    expect(pc.addIceCandidate).toHaveBeenCalledTimes(1);
  });

  it('receiving hangup signal triggers cleanup', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'audio');
    });

    expect(result.current.callState.status).toBe('calling');

    await act(async () => {
      signalCallback!({
        payload: {
          peer_id: 'peer1',
          call_id: result.current.callState.callId!,
          signal_json: JSON.stringify({ type: 'hangup' }),
        },
      });
    });

    expect(result.current.callState.status).toBe('idle');
  });

  it('receiving reject signal triggers cleanup', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'audio');
    });

    expect(result.current.callState.status).toBe('calling');

    await act(async () => {
      signalCallback!({
        payload: {
          peer_id: 'peer1',
          call_id: result.current.callState.callId!,
          signal_json: JSON.stringify({ type: 'reject' }),
        },
      });
    });

    expect(result.current.callState.status).toBe('idle');
  });
});

// ── Area 2: Connection State ─────────────────────────────────────────────────
describe('useWebRTC — Connection State', () => {
  it('connected state sets status and startTime', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;

    // Simulate connection established
    await act(async () => {
      pc.connectionState = 'connected';
      pc.onconnectionstatechange?.();
    });

    expect(result.current.callState.status).toBe('connected');
    expect(result.current.callState.startTime).not.toBeNull();
    expect(typeof result.current.callState.startTime).toBe('number');
  });

  it('disconnected starts watchdog, cleanup after 15s', async () => {
    vi.useFakeTimers();
    try {
      const { result } = renderHook(() => useWebRTC());

      await act(async () => {
        await result.current.startCall('peer1', null, 'video');
      });

      const pc = lastCreatedPC!;

      // First connect
      await act(async () => {
        pc.connectionState = 'connected';
        pc.onconnectionstatechange?.();
      });

      expect(result.current.callState.status).toBe('connected');

      // Set localDescription type to 'offer' so the hook thinks we're the offerer
      // (already set by startCall → setLocalDescription(offer))

      // Simulate disconnect
      await act(async () => {
        pc.connectionState = 'disconnected';
        pc.onconnectionstatechange?.();
      });

      // restartIce should be called (we are the offerer)
      expect(pc.restartIce).toHaveBeenCalled();

      // Status should still be connected (watchdog hasn't fired yet)
      expect(result.current.callState.status).toBe('connected');

      // Advance 15s — watchdog fires cleanup
      await act(async () => {
        vi.advanceTimersByTime(15_000);
      });

      expect(result.current.callState.status).toBe('idle');
    } finally {
      vi.useRealTimers();
    }
  });

  it('failed state immediately cleans up', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;

    // Simulate connected first
    await act(async () => {
      pc.connectionState = 'connected';
      pc.onconnectionstatechange?.();
    });

    expect(result.current.callState.status).toBe('connected');

    // Simulate failed
    await act(async () => {
      pc.connectionState = 'failed';
      pc.onconnectionstatechange?.();
    });

    expect(result.current.callState.status).toBe('idle');
  });
});

// ── Area 3: DataChannel ──────────────────────────────────────────────────────
describe('useWebRTC — DataChannel', () => {
  it('sendCallMessage sends JSON and updates callMessages', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const dc = lastCreatedDC!;
    expect(dc).not.toBeNull();

    act(() => {
      result.current.sendCallMessage('hello');
    });

    expect(dc.send).toHaveBeenCalledTimes(1);
    const sent = JSON.parse(dc.send.mock.calls[0][0]);
    expect(sent.text).toBe('hello');
    expect(sent.fromSelf).toBe(true);

    expect(result.current.callMessages).toHaveLength(1);
    expect(result.current.callMessages[0].fromSelf).toBe(true);
    expect(result.current.callMessages[0].text).toBe('hello');
  });

  it('sendCallMessage noop when DC not open', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const dc = lastCreatedDC!;
    dc.readyState = 'connecting';
    dc.send.mockClear();

    act(() => {
      result.current.sendCallMessage('hello');
    });

    expect(dc.send).not.toHaveBeenCalled();
    expect(result.current.callMessages).toHaveLength(0);
  });

  it('incoming DC message parsed with fromSelf:false', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const dc = lastCreatedDC!;

    // Simulate incoming message via DataChannel's onmessage handler
    await act(async () => {
      const msg = { id: 'msg-1', text: 'hi from peer', timestamp: Date.now(), fromSelf: true };
      dc.onmessage?.({ data: JSON.stringify(msg) } as MessageEvent);
    });

    expect(result.current.callMessages).toHaveLength(1);
    expect(result.current.callMessages[0].fromSelf).toBe(false);
    expect(result.current.callMessages[0].text).toBe('hi from peer');
  });
});

// ── Area 4: ABR ──────────────────────────────────────────────────────────────
describe('useWebRTC — ABR', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('ABR downgrades on high packet loss', async () => {
    vi.useFakeTimers();

    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;

    // Populate stats with high packet loss (>5%)
    pc._statsEntries = new Map([
      ['inbound-rtp-video', {
        type: 'inbound-rtp', kind: 'video',
        packetsReceived: 90, packetsLost: 10, // 10% loss
      }],
      ['candidate-pair', {
        type: 'candidate-pair', state: 'succeeded',
        currentRoundTripTime: 0.05,
      }],
    ]);

    // Simulate connected → starts ABR
    await act(async () => {
      pc.connectionState = 'connected';
      pc.onconnectionstatechange?.();
    });

    // Clear setParameters calls from initial applyBitrateLevel
    const videoSender = pc.getSenders().find(s => s.track?.kind === 'video');
    expect(videoSender).toBeDefined();
    videoSender!.setParameters.mockClear();

    // Skip grace period: 3 ticks × 2s = 6s
    await act(async () => {
      vi.advanceTimersByTime(6_000);
    });

    // Next tick triggers ABR evaluation with bad stats
    await act(async () => {
      vi.advanceTimersByTime(2_000);
    });

    // Should have downgraded: setParameters called with medium bitrate (800000)
    expect(videoSender!.setParameters).toHaveBeenCalled();
    const params = videoSender!.setParameters.mock.calls[0][0];
    expect(params.encodings[0].maxBitrate).toBe(800_000);
  });

  it('ABR upgrades after stable good conditions', async () => {
    vi.useFakeTimers();

    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;

    // Start with bad stats to force downgrade to medium first
    pc._statsEntries = new Map([
      ['inbound-rtp-video', {
        type: 'inbound-rtp', kind: 'video',
        packetsReceived: 90, packetsLost: 10,
      }],
      ['candidate-pair', {
        type: 'candidate-pair', state: 'succeeded',
        currentRoundTripTime: 0.05,
      }],
    ]);

    await act(async () => {
      pc.connectionState = 'connected';
      pc.onconnectionstatechange?.();
    });

    const videoSender = pc.getSenders().find(s => s.track?.kind === 'video');

    // Skip grace (6s) + one bad tick to downgrade to medium
    await act(async () => {
      vi.advanceTimersByTime(8_000); // 6s grace + 2s tick
    });

    // Now switch to good stats
    pc._statsEntries = new Map([
      ['inbound-rtp-video', {
        type: 'inbound-rtp', kind: 'video',
        packetsReceived: 1000, packetsLost: 0, // 0% loss
      }],
      ['candidate-pair', {
        type: 'candidate-pair', state: 'succeeded',
        currentRoundTripTime: 0.05, // 50ms RTT
      }],
    ]);

    videoSender!.setParameters.mockClear();

    // Need 10s of stable good conditions (stableSeconds >= 10), at 2s intervals = 5 ticks
    // Then the 6th tick evaluates canUp=true
    await act(async () => {
      vi.advanceTimersByTime(12_000); // 5 ticks accumulate to 10s, 6th tick triggers upgrade
    });

    // Should have upgraded
    expect(videoSender!.setParameters).toHaveBeenCalled();
    const calls = videoSender!.setParameters.mock.calls;
    const lastCall = calls[calls.length - 1][0];
    expect(lastCall.encodings[0].maxBitrate).toBe(2_500_000);
  });
});

// ── Area 5: Screen Share ─────────────────────────────────────────────────────
describe('useWebRTC — Screen Share', () => {
  it('toggleScreenShare replaces track and updates state', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;
    const videoSender = pc.getSenders().find(s => s.track?.kind === 'video');
    expect(videoSender).toBeDefined();

    // Toggle screen share ON
    await act(async () => {
      await result.current.toggleScreenShare();
    });

    expect(navigator.mediaDevices.getDisplayMedia).toHaveBeenCalled();
    expect(videoSender!.replaceTrack).toHaveBeenCalled();
    expect(result.current.callState.isSharingScreen).toBe(true);

    // Toggle screen share OFF — restore camera track
    videoSender!.replaceTrack.mockClear();

    await act(async () => {
      await result.current.toggleScreenShare();
    });

    expect(videoSender!.replaceTrack).toHaveBeenCalled();
    expect(result.current.callState.isSharingScreen).toBe(false);
  });
});

// ── Area 6: Renegotiation ────────────────────────────────────────────────────
describe('useWebRTC — Renegotiation', () => {
  it('renegotiation offer sends answer without changing state', async () => {
    const { result } = renderHook(() => useWebRTC());

    await act(async () => {
      await result.current.startCall('peer1', null, 'video');
    });

    const pc = lastCreatedPC!;

    // Simulate connected state
    await act(async () => {
      pc.connectionState = 'connected';
      pc.onconnectionstatechange?.();
    });

    expect(result.current.callState.status).toBe('connected');

    // Simulate receiving a renegotiation offer from peer
    // PC exists and signalingState is 'stable' (not closed) → renegotiation path
    mockInvoke.mockClear();

    await act(async () => {
      signalCallback!({
        payload: {
          peer_id: 'peer1',
          call_id: result.current.callState.callId!,
          signal_json: JSON.stringify({
            type: 'offer',
            sdp: 'renegotiation-offer-sdp',
            call_type: 'video',
          }),
        },
      });
    });

    // Should have sent an answer
    const answerCalls = mockInvoke.mock.calls.filter(
      (c: unknown[]) => c[0] === 'send_call_signal' && (c[1] as { signalJson: string }).signalJson.includes('answer')
    );
    expect(answerCalls.length).toBe(1);

    // Status should remain 'connected' — NOT 'ringing'
    expect(result.current.callState.status).toBe('connected');
  });
});

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { act, renderHook } from '@testing-library/react';
import { mockInvoke, mockListen } from '../../test/mocks/tauri';
import { lastCreatedDC } from '../../test/mocks/webrtc';
import { describeCallStats, useWebRTC } from '../useWebRTC';

const mediaState = (videoOff: boolean) => JSON.stringify({ control: 'media', videoOff });

beforeEach(() => {
    mockInvoke.mockReset();
    mockInvoke.mockResolvedValue(undefined);
    mockListen.mockReset();
    mockListen.mockImplementation(() => Promise.resolve(() => {}));
});

/** Starts a video call and returns the hook, with the data channel open. */
async function startVideoCall() {
    const { result } = renderHook(() => useWebRTC());
    await act(async () => { await result.current.startCall('peer1', null, 'video'); });
    return result;
}

const sent = (dc: { send: { mock: { calls: unknown[][] } } }) => dc.send.mock.calls.map(([data]) => data);

describe('useWebRTC — camera state told to the peer', () => {
    it('tells the peer when the camera is switched off and on again', async () => {
        const result = await startVideoCall();

        act(() => { result.current.toggleVideo(); });
        act(() => { result.current.toggleVideo(); });

        expect(sent(lastCreatedDC!)).toEqual([mediaState(true), mediaState(false)]);
    });

    it('tells the peer the current camera state when the channel opens', async () => {
        const result = await startVideoCall();
        const dc = lastCreatedDC!;
        dc.send.mockClear();

        await act(async () => { dc.onopen?.(); });

        expect(sent(dc)).toEqual([mediaState(false)]);
        expect(result.current.callState.remoteVideoOff).toBe(false);
    });

    it('shows no peer picture once the peer says its camera is off, and no chat message', async () => {
        const result = await startVideoCall();
        const dc = lastCreatedDC!;

        await act(async () => { dc.onmessage?.({ data: mediaState(true) } as MessageEvent); });

        expect(result.current.callState.remoteVideoOff).toBe(true);
        expect(result.current.callMessages).toHaveLength(0);

        await act(async () => { dc.onmessage?.({ data: mediaState(false) } as MessageEvent); });
        expect(result.current.callState.remoteVideoOff).toBe(false);
    });

    it('reports the screen, not the camera, while the screen is shared', async () => {
        const result = await startVideoCall();

        act(() => { result.current.toggleVideo(); });
        await act(async () => { await result.current.toggleScreenShare(); });
        await act(async () => { await result.current.toggleScreenShare(); });

        expect(result.current.callState.isSharingScreen).toBe(false);
        expect(sent(lastCreatedDC!)).toEqual([mediaState(true), mediaState(false), mediaState(true)]);
    });

    it('forgets the peer’s camera state when the call ends', async () => {
        const result = await startVideoCall();
        const dc = lastCreatedDC!;
        await act(async () => { dc.onmessage?.({ data: mediaState(true) } as MessageEvent); });
        expect(result.current.callState.remoteVideoOff).toBe(true);

        await act(async () => { await result.current.hangup(); });

        expect(result.current.callState.remoteVideoOff).toBe(false);
    });
});

describe('useWebRTC — screen sharing that cannot start', () => {
    it('tells the user instead of failing silently', async () => {
        const alert = vi.spyOn(window, 'alert').mockImplementation(() => {});
        (navigator.mediaDevices.getDisplayMedia as ReturnType<typeof vi.fn>).mockRejectedValueOnce(
            new DOMException('Not allowed', 'NotAllowedError'));
        const result = await startVideoCall();

        await act(async () => { await result.current.toggleScreenShare(); });

        expect(alert).toHaveBeenCalledTimes(1);
        expect(String(alert.mock.calls[0][0])).toContain('NotAllowedError');
        expect(result.current.callState.isSharingScreen).toBe(false);
    });
});

describe('describeCallStats', () => {
    const video = (bytes: number, frames: number, timestamp: number) => ({
        id: 'V', type: 'inbound-rtp', kind: 'video', bytesReceived: bytes, framesDecoded: frames,
        timestamp, frameWidth: 1280, frameHeight: 720, packetsLost: 12, totalFreezesDuration: 1.2,
    });
    const path = [
        { id: 'P', type: 'candidate-pair', nominated: true, state: 'succeeded',
          localCandidateId: 'L', remoteCandidateId: 'R', currentRoundTripTime: 0.0421 },
        { id: 'L', type: 'local-candidate', candidateType: 'host', protocol: 'udp', address: '192.168.1.192' },
        { id: 'R', type: 'remote-candidate', candidateType: 'host', protocol: 'tcp', address: '192.168.1.179' },
    ];
    const report = (records: { id: string }[]) =>
        new Map(records.map(record => [record.id, record])) as unknown as RTCStatsReport;

    it('names the network path from the first snapshot, and measures rates from the second', () => {
        const first = describeCallStats(report([video(0, 0, 1_000), ...path]), null);

        expect(first.line).toBe(
            '1280x720, lost 12, frozen for 1.2 s, '
            + 'via host udp 192.168.1.192 to host tcp 192.168.1.179, rtt 42 ms');

        const second = describeCallStats(report([video(150_000, 30, 2_000), ...path]), first.snapshot);
        expect(second.line).toContain('video 1200 kbit/s, 30 fps, 1280x720');
    });

    it('says nothing before there is a video stream to describe', () => {
        expect(describeCallStats(report([]), null)).toEqual({ line: '', snapshot: null });
    });
});

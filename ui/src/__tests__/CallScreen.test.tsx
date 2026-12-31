import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { CallScreen } from '../components/CallScreen';
import type { CallState } from '../types';

const CONNECTED: CallState = {
    status: 'connected', peerId: '12D3KooWPeer', peerName: null, callId: 'call', callType: 'video',
    isMuted: false, isVideoOff: false, isSharingScreen: false, remoteVideoOff: false,
    startTime: Date.now(),
};

function renderScreen(callState: CallState) {
    render(
        <CallScreen
            callState={callState}
            remoteVideoRef={{ current: null }}
            localVideoRef={{ current: null }}
            onHangup={vi.fn()}
            onToggleMute={vi.fn()}
            onToggleVideo={vi.fn()}
            onToggleScreen={vi.fn()}
            callMessages={[]}
            onSendCallMessage={vi.fn()}
        />,
    );
}

describe('CallScreen — the peer’s camera', () => {
    it('covers the picture with "Camera off" once the peer switched its camera off', () => {
        renderScreen({ ...CONNECTED, remoteVideoOff: true });

        expect(screen.getByRole('status').textContent).toBe('Camera off');
    });

    it('shows the picture while the peer’s camera is on', () => {
        renderScreen(CONNECTED);

        expect(screen.queryByRole('status')).toBeNull();
        expect(document.querySelector('.remote-video-off')).toBeNull();
    });
});

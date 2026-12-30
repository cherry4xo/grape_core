import { describe, expect, it } from 'vitest';
import { describeNetwork } from '../useNetworkStatus';

const ONLINE = { has_bootstrap_nodes: true, dht_ready: true, relay_reserved: true };

describe('describeNetwork', () => {
    it('tells the user which network they are in and how they are reachable', () => {
        expect(describeNetwork({ ...ONLINE, has_bootstrap_nodes: false }))
            .toEqual({ tone: 'local', text: 'Local network only' });
        expect(describeNetwork({ ...ONLINE, dht_ready: false }))
            .toEqual({ tone: 'pending', text: 'Connecting…' });
        expect(describeNetwork({ ...ONLINE, relay_reserved: false }))
            .toEqual({ tone: 'ok', text: 'Online — not reachable through a relay' });
        expect(describeNetwork(ONLINE)).toEqual({ tone: 'ok', text: 'Online — reachable through a relay' });
    });
});

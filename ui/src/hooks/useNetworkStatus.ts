import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { api } from '../api';
import type { NetworkStatus } from '../types';

/** What to show about the network, and which of the three looks it has. */
export function describeNetwork(status: NetworkStatus): { tone: 'ok' | 'pending' | 'local'; text: string } {
    if (!status.has_bootstrap_nodes) return { tone: 'local', text: 'Local network only' };
    if (!status.dht_ready) return { tone: 'pending', text: 'Connecting…' };
    return {
        tone: 'ok',
        text: status.relay_reserved ? 'Online — reachable through a relay' : 'Online — not reachable through a relay',
    };
}

/**
 * How this device is attached to the network, or null until the network is up.
 * The current state is asked for on mount: the change events alone could all have fired before.
 */
export function useNetworkStatus(): NetworkStatus | null {
    const [status, setStatus] = useState<NetworkStatus | null>(null);

    useEffect(() => {
        let cancelled = false;
        // Before the network starts there is no status to read yet.
        api.getNetworkStatus().then((current) => {
            if (!cancelled) setStatus(current);
        }).catch(() => {});
        const subscription = listen<NetworkStatus>('network-status', (event) => setStatus(event.payload));
        return () => {
            cancelled = true;
            void subscription.then((unlisten) => unlisten());
        };
    }, []);

    return status;
}

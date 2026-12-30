import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import App from '../App';
import { mockInvoke, mockListen } from '../test/mocks/tauri';

const ME = '12D3KooWMeMeMeMeMeMeMeMeMeMeMeMeMeMeMe';
const BOB = '12D3KooWBobBobBobBobBobBobBobBobBobBobBobBobBob';

type Handler = (event: { payload: unknown }) => void;
const handlers = new Map<string, Handler[]>();

const emit = (name: string, payload: unknown) => {
    const listeners = handlers.get(name) ?? [];
    if (listeners.length === 0) throw new Error(`the app does not listen to "${name}"`);
    act(() => listeners.forEach((listener) => listener({ payload })));
};

const ONLINE = { has_bootstrap_nodes: true, dht_ready: true, relay_reserved: true };

/** Makes `command` answer with `answer`; everything else behaves as an app without contacts. */
function answerWith(command: string, answer: unknown) {
    mockInvoke.mockImplementation(async (name: string) => {
        switch (name) {
            case command: return answer;
            case 'auth_has_seed': return true;
            case 'auth_is_encrypted': return false;
            case 'get_peer_id': return ME;
            case 'get_contacts':
            case 'get_chat_peers': return [];
            default: return undefined;
        }
    });
}

beforeEach(() => {
    handlers.clear();
    mockListen.mockReset();
    mockListen.mockImplementation((name: string, handler: Handler) => {
        handlers.set(name, [...(handlers.get(name) ?? []), handler]);
        return Promise.resolve(() => {});
    });
});

describe('App — network indicator', () => {
    it('shows the current state and follows its changes', async () => {
        answerWith('get_network_status', { ...ONLINE, dht_ready: false });
        render(<App />);

        expect((await screen.findByRole('status')).textContent).toContain('Connecting…');

        emit('network-status', ONLINE);
        expect(screen.getByRole('status').textContent).toContain('Online — reachable through a relay');

        emit('network-status', { ...ONLINE, relay_reserved: false });
        expect(screen.getByRole('status').textContent).toContain('Online — not reachable through a relay');
    });

    it('says so when no node is configured, instead of connecting forever', async () => {
        answerWith('get_network_status', { ...ONLINE, has_bootstrap_nodes: false });
        render(<App />);

        expect((await screen.findByRole('status')).textContent).toContain('Local network only');
    });

    it('shows nothing while the network is not up yet', async () => {
        // Before the user has an identity there is no network to ask.
        answerWith('get_network_status', Promise.reject(new Error('state not managed')));
        render(<App />);
        await screen.findByText('No contacts yet.');

        expect(screen.queryByRole('status')).toBeNull();
    });
});

describe('App — own ID', () => {
    it('copies the full ID, not the abbreviated one on screen', async () => {
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
        render(<App />);

        fireEvent.click(await screen.findByRole('button', { name: 'Copy your ID' }));

        await waitFor(() => expect(writeText).toHaveBeenCalledWith(ME));
        expect(screen.getByRole('button', { name: 'Copy your ID' }).textContent).toBe('Copied');
        expect(screen.getByTitle(ME).textContent).not.toContain(ME);
    });
});

describe('App — DHT search', () => {
    /** Searches for Bob once the list, and with it the search form, is on screen. */
    async function search() {
        render(<App />);
        fireEvent.change(await screen.findByPlaceholderText('Find peer by ID in DHT...'), { target: { value: ` ${BOB} ` } });
        fireEvent.click(screen.getByRole('button', { name: 'Search DHT' }));
    }

    it('looks the peer up and says when the DHT does not know it', async () => {
        await search();
        await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith('find_peer', { peerId: BOB }));

        emit('peer-address-not-found', { peer_id: BOB });

        expect((await screen.findByRole('status')).textContent).toContain('Not in the DHT');
        expect(screen.getByRole('button', { name: 'Search DHT' })).toBeTruthy();
    });

    it('says when the peer was found and is being connected to', async () => {
        await search();
        await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith('find_peer', { peerId: BOB }));

        emit('peer-address-found', { peer_id: BOB, addresses: ['/ip4/1.2.3.4/tcp/443/p2p-circuit/p2p/x'] });

        expect((await screen.findByRole('status')).textContent).toContain('Found in the DHT');
    });

    it('ignores the outcome of a lookup it did not ask for', async () => {
        await search();
        await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith('find_peer', { peerId: BOB }));

        emit('peer-address-not-found', { peer_id: '12D3KooWSomeoneElse' });

        expect(screen.queryByRole('status')).toBeNull();
    });
});

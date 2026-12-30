import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import App from '../App';
import { mockInvoke, mockListen } from '../test/mocks/tauri';
import type { Contact, Message } from '../types';

const BOB = '12D3KooWBobBobBobBobBobBobBobBobBobBobBobBobBob';

type Handler = (event: { payload: unknown }) => void;
const handlers = new Map<string, Handler[]>();
let conversations: Contact[] = [];
let contacts: Contact[] = [];
let history: Message[] = [];

const emit = (name: string, payload: unknown) => {
    const listeners = handlers.get(name) ?? [];
    if (listeners.length === 0) throw new Error(`the app does not listen to "${name}"`);
    act(() => listeners.forEach((listener) => listener({ payload })));
};

beforeEach(() => {
    handlers.clear();
    conversations = [];
    contacts = [];
    history = [];

    mockListen.mockReset();
    mockListen.mockImplementation((name: string, handler: Handler) => {
        handlers.set(name, [...(handlers.get(name) ?? []), handler]);
        return Promise.resolve(() => {});
    });

    mockInvoke.mockReset();
    mockInvoke.mockImplementation(async (command: string) => {
        switch (command) {
            case 'auth_has_seed': return true;
            case 'auth_is_encrypted': return false;
            case 'get_peer_id': return '12D3KooWMeMeMeMeMeMeMeMeMeMeMeMeMeMeMe';
            case 'get_contacts': return [...contacts];
            case 'get_chat_peers': return [...conversations];
            case 'get_messages': return [...history];
            case 'get_file_transfers': return [];
            default: return undefined;
        }
    });
});

describe('App — conversation list', () => {
    it('shows a conversation that starts with an incoming message', async () => {
        render(<App />);
        await screen.findByText('No contacts yet.');
        expect(screen.queryByText('Bob')).toBeNull();

        conversations = [{ peer_id: BOB, name: 'Bob', last_seen: 1, is_manual: false }];
        emit('message-received', { peer_id: BOB, message_id: 'm1', message: 'hi' });

        expect((await screen.findByText('Bob')).tagName).toBeTruthy();
    });

    it('lists a peer in Strangers once it is announced', async () => {
        render(<App />);
        await screen.findByText('No contacts yet.');

        contacts = [{ peer_id: BOB, name: 'Bob', last_seen: 1, is_manual: false }];
        emit('peer-connected', { peer_id: BOB });
        fireEvent.click(screen.getByRole('button', { name: /Strangers/ }));

        expect((await screen.findByText('Bob')).tagName).toBeTruthy();
    });

    it('loads the contact list only after its event subscriptions are in place', async () => {
        // Until the subscriptions exist, an event can fire and be missed; a load that ran
        // before subscribing would then show a stale list.
        const pending: Array<() => void> = [];
        mockListen.mockImplementation(
            () => new Promise<() => void>((resolve) => { pending.push(() => resolve(() => {})); }),
        );

        render(<App />);
        await waitFor(() => expect(pending.length).toBeGreaterThan(0));
        expect(mockInvoke.mock.calls.some(([command]) => command === 'get_contacts')).toBe(false);

        await act(async () => { pending.forEach((release) => release()); });
        await screen.findByText('No contacts yet.');
        expect(mockInvoke.mock.calls.some(([command]) => command === 'get_contacts')).toBe(true);
    });
});

describe('App — message statuses', () => {
    const message = (status: Message['delivery_status'], isOutgoing = true): Message => ({
        id: 'm1', chat_id: BOB, sender: isOutgoing ? 'me' : BOB, content: 'hi', timestamp: 1,
        is_outgoing: isOutgoing, delivery_status: status,
    });

    /** Opens the conversation with Bob once its message is on screen. */
    async function openConversationWith(message: Message) {
        conversations = [{ peer_id: BOB, name: 'Bob', last_seen: 1, is_manual: true }];
        history = [message];
        render(<App />);
        fireEvent.click(await screen.findByText('Bob'));
        await screen.findByText('hi');
    }

    it('calls a delivered message delivered, not read', async () => {
        // Reaching the other device says nothing about whether anybody looked at it.
        await openConversationWith(message('delivered'));
        expect((await screen.findByTitle('Delivered')).textContent).toContain('✓✓');
        expect(screen.queryByTitle('Read')).toBeNull();
    });

    it('marks a message as read when the peer reports having seen it', async () => {
        await openConversationWith(message('delivered'));

        emit('messages-read', { peer_id: BOB, message_ids: ['m1'] });

        expect((await screen.findByTitle('Read')).textContent).toContain('✓✓');
        expect(screen.queryByTitle('Delivered')).toBeNull();
    });

    it('ignores a read report about another message', async () => {
        await openConversationWith(message('delivered'));

        emit('messages-read', { peer_id: BOB, message_ids: ['someone-elses-message'] });

        await screen.findByTitle('Delivered');
        expect(screen.queryByTitle('Read')).toBeNull();
    });

    it('reports an opened conversation as read to the backend', async () => {
        await openConversationWith(message('delivered', false));

        await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith('mark_read', { peerId: BOB }));
    });
});

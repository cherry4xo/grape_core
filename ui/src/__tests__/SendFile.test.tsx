import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import App from '../App';
import { mockInvoke, mockListen } from '../test/mocks/tauri';
import type { Contact } from '../types';

const BOB = '12D3KooWBobBobBobBobBobBobBobBobBobBobBobBobBob';

/** Opens the conversation with Bob and returns its "Send file" button. */
async function openChat() {
    const conversations: Contact[] = [{ peer_id: BOB, name: 'Bob', last_seen: 1, is_manual: true }];
    mockInvoke.mockImplementation(async (command: string) => {
        switch (command) {
            case 'auth_has_seed': return true;
            case 'auth_is_encrypted': return false;
            case 'get_peer_id': return '12D3KooWMeMeMeMeMeMeMeMeMeMeMeMeMeMeMe';
            case 'get_contacts': return [];
            case 'get_chat_peers': return conversations;
            case 'get_messages':
            case 'get_file_transfers': return [];
            default: return undefined;
        }
    });
    render(<App />);
    fireEvent.click(await screen.findByText('Bob'));
    return screen.findByTitle('Send file');
}

/** Makes the file dialog answer with `chosen`, leaving every other command as it was. */
function fileDialogAnswers(chosen: string | null) {
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((command: string, args?: object) =>
        command === 'pick_file' ? Promise.resolve(chosen) : base(command, args));
}

beforeEach(() => {
    mockInvoke.mockReset();
    mockListen.mockReset();
    mockListen.mockImplementation(() => Promise.resolve(() => {}));
});

describe('App — sending a file', () => {
    it('asks the backend for the file and sends the one the user chose', async () => {
        const attach = await openChat();
        fileDialogAnswers('/home/me/report.pdf');

        fireEvent.click(attach);

        await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith(
            'send_file', { peerId: BOB, filePath: '/home/me/report.pdf', caption: '' }));
    });

    it('sends nothing when the user cancels the dialog', async () => {
        const attach = await openChat();
        fileDialogAnswers(null);

        fireEvent.click(attach);

        await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith('pick_file'));
        expect(mockInvoke.mock.calls.some(([command]) => command === 'send_file')).toBe(false);
    });
});

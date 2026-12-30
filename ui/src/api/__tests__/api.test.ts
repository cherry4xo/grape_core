import { describe, it, expect, beforeEach } from 'vitest';
import { mockInvoke } from '../../test/mocks/tauri';
import { api } from '../index';

beforeEach(() => {
  mockInvoke.mockReset();
});

describe('api — contacts', () => {
  it('getContacts calls invoke with correct command', async () => {
    mockInvoke.mockResolvedValue([]);
    await api.getContacts();
    expect(mockInvoke).toHaveBeenCalledWith('get_contacts');
  });

  it('addContact passes peerId and name', async () => {
    mockInvoke.mockResolvedValue(undefined);
    await api.addContact('peer123', 'Alice');
    expect(mockInvoke).toHaveBeenCalledWith('add_contact', { peerId: 'peer123', name: 'Alice' });
  });
});

describe('api — files', () => {
  it('pickFile asks the backend for a file and returns its path', async () => {
    mockInvoke.mockResolvedValue('/home/me/report.pdf');
    await expect(api.pickFile()).resolves.toBe('/home/me/report.pdf');
    expect(mockInvoke).toHaveBeenCalledWith('pick_file');
  });
});

describe('api — messages', () => {
  it('sendMessage passes peerId and message', async () => {
    mockInvoke.mockResolvedValue(undefined);
    await api.sendMessage('peer1', 'hello');
    expect(mockInvoke).toHaveBeenCalledWith('send_message', { peerId: 'peer1', message: 'hello' });
  });

  it('searchMessages passes query and limit', async () => {
    mockInvoke.mockResolvedValue([]);
    await api.searchMessages('test', 10);
    expect(mockInvoke).toHaveBeenCalledWith('search_messages', { query: 'test', limit: 10 });
  });
});

describe('api — calls', () => {
  it('sendCallSignal passes all params', async () => {
    mockInvoke.mockResolvedValue(undefined);
    await api.sendCallSignal('peer1', 'call1', '{"type":"offer"}');
    expect(mockInvoke).toHaveBeenCalledWith('send_call_signal', {
      peerId: 'peer1',
      callId: 'call1',
      signalJson: '{"type":"offer"}',
    });
  });
});

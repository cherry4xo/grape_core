import { useEffect, useState, useRef, useCallback } from 'react';
import { listen } from '@tauri-apps/api/event';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { api } from '../api';
import type {
  FileReceivedEvent,
  FileTransferCompletedEvent,
  FileTransferFailedEvent,
  FileTransferProgressEvent,
  MailboxMessageIdsEvent,
  MailboxMessagesReceivedEvent,
  MessageDeliveredEvent,
  MessageReceivedEvent,
  MessagesReadEvent,
} from '../hooks/useNetworkEvents';
import type { Contact, Message, FileTransfer, CallType } from '../types';

interface ChatAreaProps {
  contact: Contact;
  onStartCall: (callType: CallType) => void;
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

function isImage(mimeType: string | null, fileName: string): boolean {
  if (mimeType?.startsWith('image/')) return true;
  return /\.(jpg|jpeg|png|gif|webp|svg|bmp)$/i.test(fileName);
}

/** What the status of an outgoing item means. "Delivered" is stored on the other device;
 *  only "Read" says that somebody looked at it. */
type StatusBadge = { icon: string; label: string };

const MESSAGE_STATUSES: Record<string, StatusBadge> = {
  queued: { icon: '⏳', label: 'Queued' },
  dht_pending: { icon: '☁', label: 'Published to the mailbox' },
  sent: { icon: '✓', label: 'Sent' },
  delivered: { icon: '✓✓', label: 'Delivered' },
  read: { icon: '✓✓', label: 'Read' },
};

const FILE_STATUSES: Record<string, StatusBadge> = {
  pending: MESSAGE_STATUSES.queued,
  queued: MESSAGE_STATUSES.queued,
  in_progress: { icon: '✓', label: 'Sending' },
  completed: { icon: '✓✓', label: 'Delivered' },
  failed: { icon: '✗', label: 'Failed' },
};

function statusBadge(status: string, isFile: boolean): StatusBadge | null {
  const table = isFile ? FILE_STATUSES : MESSAGE_STATUSES;
  return Object.prototype.hasOwnProperty.call(table, status) ? table[status] : null;
}

export function ChatArea({ contact, onStartCall }: ChatAreaProps) {
  const [messages, setMessages] = useState<Message[]>([]);
  const [fileTransfers, setFileTransfers] = useState<FileTransfer[]>([]);
  const [inputValue, setInputValue] = useState('');
  const [loading, setLoading] = useState(true);
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const contactRef = useRef(contact);
  const isInitialLoad = useRef(true);

  useEffect(() => { contactRef.current = contact; });

  const loadAll = useCallback(async () => {
    try {
      const [msgs, transfers] = await Promise.all([
        api.getMessages(contact.peer_id),
        api.getFileTransfers(contact.peer_id),
      ]);
      setMessages(msgs);
      setFileTransfers(transfers);
    } catch (e) {
      console.error('Failed to load chat:', e);
    } finally {
      setLoading(false);
    }
  }, [contact.peer_id]);

  useEffect(() => {
    setLoading(true);
    setMessages([]);
    setFileTransfers([]);
    isInitialLoad.current = true;
    loadAll();
  }, [contact.peer_id]);

  useEffect(() => {
    // Every handler below only concerns the conversation that is currently open.
    const forThisContact = <T extends { peer_id: string }>(name: string, handler: (payload: T) => void) =>
      listen<T>(name, (event) => {
        if (event.payload.peer_id === contactRef.current.peer_id) handler(event.payload);
      });

    // The stored records are the source of truth for anything that is not a live progress update.
    const reloadTransfers = () => {
      api.getFileTransfers(contactRef.current.peer_id).then(setFileTransfers).catch(console.error);
    };
    const reloadMessages = () => {
      api.getMessages(contactRef.current.peer_id).then(setMessages).catch(console.error);
    };

    const subscriptions = [
      forThisContact<MessageReceivedEvent>('message-received', ({ peer_id, message_id, message }) => {
        setMessages(prev => [...prev, {
          id: message_id,
          chat_id: peer_id,
          sender: peer_id,
          content: message,
          timestamp: Math.floor(Date.now() / 1000),
          is_outgoing: false,
          delivery_status: 'delivered',
        }]);
      }),

      forThisContact<MessageDeliveredEvent>('message-delivered', ({ message_id }) => {
        setMessages(prev =>
          prev.map(m => m.id === message_id ? { ...m, delivery_status: 'delivered' as const } : m)
        );
      }),

      forThisContact<FileTransferProgressEvent>('file-transfer-progress', ({ transfer_id, chunks_done, total_chunks }) => {
        setFileTransfers(prev => prev.map(ft =>
          ft.id === transfer_id
            ? { ...ft, chunks_done, total_chunks, status: 'in_progress' as const }
            : ft
        ));
      }),

      forThisContact<FileReceivedEvent>('file-received', () => {
        reloadTransfers();
        reloadMessages();
      }),

      forThisContact<FileTransferFailedEvent>('file-transfer-failed', reloadTransfers),
      forThisContact<FileTransferCompletedEvent>('file-transfer-completed', reloadTransfers),

      forThisContact<MailboxMessagesReceivedEvent>('mailbox-messages-received', reloadMessages),

      forThisContact<MailboxMessageIdsEvent>('mailbox-published', ({ message_ids }) => {
        setMessages(prev =>
          prev.map(m =>
            m.delivery_status === 'queued' && message_ids.includes(m.id)
              ? { ...m, delivery_status: 'dht_pending' as const }
              : m
          )
        );
      }),

      forThisContact<MailboxMessageIdsEvent>('mailbox-delivery-confirmed', ({ message_ids }) => {
        setMessages(prev =>
          prev.map(m => message_ids.includes(m.id) ? { ...m, delivery_status: 'delivered' as const } : m)
        );
      }),

      forThisContact<MessagesReadEvent>('messages-read', ({ message_ids }) => {
        setMessages(prev =>
          prev.map(m => m.is_outgoing && message_ids.includes(m.id) ? { ...m, delivery_status: 'read' as const } : m)
        );
      }),
    ];

    return () => {
      subscriptions.forEach((subscription) => subscription.then((unlisten) => unlisten()));
    };
  }, []);

  // While this conversation is open and the window is visible, its messages count as read.
  useEffect(() => {
    const reportRead = () => {
      if (document.visibilityState === 'visible') api.markRead(contact.peer_id).catch(console.error);
    };
    reportRead();
    document.addEventListener('visibilitychange', reportRead);
    return () => document.removeEventListener('visibilitychange', reportRead);
  }, [contact.peer_id, messages]);

  useEffect(() => {
    if (isInitialLoad.current) {
      isInitialLoad.current = false;
      // On initial load, scroll instantly without animation
      messagesEndRef.current?.scrollIntoView({ behavior: 'instant' });
      return;
    }
    messagesEndRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [messages, fileTransfers]);

  const handleSendMessage = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!inputValue.trim()) return;

    const tempId = crypto.randomUUID();
    const content = inputValue;

    setMessages(prev => [...prev, {
      id: tempId,
      chat_id: contact.peer_id,
      sender: 'me',
      content,
      timestamp: Math.floor(Date.now() / 1000),
      is_outgoing: true,
      delivery_status: 'sent',
    }]);
    setInputValue('');

    try {
      await api.sendMessage(contact.peer_id, content);
      const data = await api.getMessages(contact.peer_id);
      setMessages(data);
    } catch (error) {
      console.error('Failed to send message:', error);
      setMessages(prev => prev.filter(m => m.id !== tempId));
      setInputValue(content);
      alert('Failed to send message: ' + error);
    }
  };

  const handleFilePick = async () => {
    const selected = await openDialog({ multiple: false, directory: false });
    if (!selected) return;
    const filePath = selected as string;
    const fileName = filePath.split('/').pop() || filePath.split('\\').pop() || 'file';

    const tempTransferId = crypto.randomUUID();
    const tempMsgId = crypto.randomUUID();

    setFileTransfers(prev => [...prev, {
      id: tempTransferId,
      chat_id: contact.peer_id,
      file_name: fileName,
      file_size: 0,
      total_chunks: 0,
      chunks_done: 0,
      local_path: null,
      is_outgoing: true,
      status: 'pending',
      timestamp: Math.floor(Date.now() / 1000),
      mime_type: null,
    }]);
    setMessages(prev => [...prev, {
      id: tempMsgId,
      chat_id: contact.peer_id,
      sender: 'me',
      content: '',
      timestamp: Math.floor(Date.now() / 1000),
      is_outgoing: true,
      delivery_status: 'sent',
      file_transfer_id: tempTransferId,
    }]);

    try {
      await api.sendFile(contact.peer_id, filePath, '');
      const [msgs, transfers] = await Promise.all([
        api.getMessages(contact.peer_id),
        api.getFileTransfers(contact.peer_id),
      ]);
      setMessages(msgs);
      setFileTransfers(transfers);
    } catch (err) {
      setFileTransfers(prev => prev.filter(ft => ft.id !== tempTransferId));
      setMessages(prev => prev.filter(m => m.id !== tempMsgId));
      alert('Failed to send file: ' + err);
    }
  };

  const ftMap = new Map(fileTransfers.map(ft => [ft.id, ft]));

  if (loading) {
    return (
      <div className="chat-area">
        <div className="chat-header">
          <div className="chat-header-info">
            <h2>{contact.name || 'Unknown'}</h2>
            <p className="peer-id">{contact.peer_id}</p>
          </div>
          <div className="chat-header-actions">
            <button className="call-btn" onClick={() => onStartCall('audio')} title="Audio call">📞</button>
            <button className="call-btn" onClick={() => onStartCall('video')} title="Video call">📹</button>
          </div>
        </div>
        <div className="messages-container"><p>Loading messages...</p></div>
      </div>
    );
  }

  return (
    <div className="chat-area">
      <div className="chat-header">
        <div className="chat-header-info">
          <h2>{contact.name || 'Unknown'}</h2>
          <p className="peer-id">{contact.peer_id}</p>
        </div>
        <div className="chat-header-actions">
          <button className="call-btn" onClick={() => onStartCall('audio')} title="Audio call">📞</button>
          <button className="call-btn" onClick={() => onStartCall('video')} title="Video call">📹</button>
        </div>
      </div>

      <div className="messages-container">
        {messages.length === 0 ? (
          <p className="no-messages">No messages yet. Send a message to start the conversation!</p>
        ) : (
          messages.map((msg) => {
            const ft = msg.file_transfer_id ? ftMap.get(msg.file_transfer_id) : undefined;
            return (
              <div key={msg.id} className={`message ${msg.is_outgoing ? 'outgoing' : 'incoming'}`}>
                {ft ? (
                  <FileAttachment ft={ft} caption={msg.content} />
                ) : (
                  <div className="message-content">{msg.content}</div>
                )}
                <div className="message-time">
                  {new Date(msg.timestamp * 1000).toLocaleTimeString()}
                  {msg.is_outgoing && (() => {
                    const key = ft ? ft.status : msg.delivery_status;
                    const badge = statusBadge(key, Boolean(ft));
                    return badge ? (
                      <span className={`delivery-status ${key}`} title={badge.label}>{badge.icon}</span>
                    ) : null;
                  })()}
                </div>
              </div>
            );
          })
        )}
        <div ref={messagesEndRef} />
      </div>

      <form className="message-input-form" onSubmit={handleSendMessage}>
        <button type="button" className="attach-button" onClick={handleFilePick} title="Send file">
          📎
        </button>
        <input
          type="text"
          value={inputValue}
          onChange={(e) => setInputValue(e.target.value)}
          placeholder="Type a message..."
          className="message-input"
        />
        <button type="submit" className="send-button">Send</button>
      </form>
    </div>
  );
}

function FileAttachment({ ft, caption }: { ft: FileTransfer; caption: string }) {
  const pct = ft.total_chunks > 0
    ? Math.round((ft.chunks_done / ft.total_chunks) * 100)
    : 0;
  const isImg = isImage(ft.mime_type, ft.file_name);

  return (
    <div className="file-attachment">
      <div className="file-doc">
        <span className="file-icon">{isImg ? '🖼' : '📎'}</span>
        <div className="file-doc-info">
          <span className="file-name">{ft.file_name}</span>
          <span className="file-size">{formatBytes(ft.file_size)}</span>
        </div>
        {ft.status === 'completed' && ft.local_path && (
          <button className="open-file-button" onClick={() => api.openFile(ft.local_path!)}>
            Open
          </button>
        )}
      </div>
      {ft.status === 'in_progress' && (
        <div className="progress-bar-container">
          <div className="progress-bar" style={{ width: `${pct}%` }} />
          <span className="progress-text">{pct}%</span>
        </div>
      )}
      {(ft.status === 'queued' || ft.status === 'pending') && (
        <span className="file-status">⏳ Queued</span>
      )}
      {ft.status === 'failed' && <span className="file-status error">✗ Failed</span>}
      {caption && <div className="file-caption">{caption}</div>}
    </div>
  );
}

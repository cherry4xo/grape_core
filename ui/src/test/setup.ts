import { vi } from 'vitest';
import './mocks/tauri';
import { setupWebRTCMocks } from './mocks/webrtc';

// jsdom has no layout, so it does not implement scrolling; components that scroll into view
// (the chat) only need the call not to throw.
Element.prototype.scrollIntoView = vi.fn();

setupWebRTCMocks();

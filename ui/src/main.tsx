import React from 'react';
import ReactDOM from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import App from './App';

// The webview console is not visible on its own: mirror it into the application log, where the
// call diagnostics (`[WebRTC]` lines) can be read next to the network log. Debug builds only:
// the backend drops everything else.
for (const level of ['log', 'warn', 'error'] as const) {
    const original = console[level].bind(console);
    console[level] = (...args: unknown[]) => {
        original(...args);
        const message = args.map(String).join(' ');
        void invoke('frontend_log', { level, message }).catch(() => {});
    };
}

// Also shows that the webview came up: a content security policy that is too strict leaves it blank.
console.log("[ui] started");

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>
);

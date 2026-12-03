import React from 'react';
import ReactDOM from 'react-dom/client';
import { createTauriHostBridge, registerHostBridge } from '@axon/ui-core/hostBridge';
import { syncThemeFromBackend } from '@axon/ui-core/theme';
import { App } from './App';
import './tokens.css';

const mobileBridge = createTauriHostBridge('app');
if (mobileBridge !== null) {
  registerHostBridge(mobileBridge);
}

void syncThemeFromBackend();

ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);

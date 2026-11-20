import { isTauri } from '@tauri-apps/api/core';
import {
  parseServerMessage,
  serializeMessage,
  type ClientToServerMessage,
  type ServerToClientMessage,
} from '@ssp/shared';

export type ConnectionState = 'idle' | 'connecting' | 'open' | 'closed' | 'error';

const SIGNALING_URL_STORAGE_KEY = 'ssp:signaling-url';

export interface SignalingClientCallbacks {
  onOpen?: () => void;
  onMessage?: (message: ServerToClientMessage) => void;
  onStateChange?: (state: ConnectionState) => void;
  onClose?: (event: CloseEvent) => void;
}

export function isPackagedDesktopApp(): boolean {
  return (
    isTauri() &&
    (window.location.hostname === 'tauri.localhost' ||
      window.location.hostname.endsWith('.tauri.localhost'))
  );
}

export function getSavedSignalingUrl(): string {
  try {
    return window.localStorage.getItem(SIGNALING_URL_STORAGE_KEY)?.trim() ?? '';
  } catch {
    return '';
  }
}

export function saveSignalingUrl(url: string): void {
  try {
    const clean = url.trim();
    if (clean) {
      window.localStorage.setItem(SIGNALING_URL_STORAGE_KEY, clean);
    } else {
      window.localStorage.removeItem(SIGNALING_URL_STORAGE_KEY);
    }
  } catch {
    // Ignore storage failures
  }
}

export function resolveSignalingUrl(): string {
  const saved = getSavedSignalingUrl();
  if (saved && isPackagedDesktopApp()) {
    return saved;
  }
  const override = import.meta.env.VITE_WS_URL;
  if (override) {
    return override;
  }
  if (isPackagedDesktopApp()) {
    return 'ws://localhost:3001/ws';
  }
  const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${protocol}//${window.location.host}/ws`;
}

/**
 * Resolves the public HTTP(S) origin to embed in "Copy Invite Link".
 * In a packaged Tauri app (`http://tauri.localhost`), derives the web origin
 * from the configured Signaling Server URL (e.g. `wss://foo.trycloudflare.com/ws`
 * -> `https://foo.trycloudflare.com`).
 */
export function resolvePublicWebOrigin(): string {
  if (!isPackagedDesktopApp()) {
    return window.location.origin;
  }
  try {
    const wsUrl = new URL(resolveSignalingUrl());
    const httpProto = wsUrl.protocol === 'wss:' ? 'https:' : 'http:';
    return `${httpProto}//${wsUrl.host}`;
  } catch {
    return window.location.origin;
  }
}

export class SignalingClient {
  private ws: WebSocket | null = null;
  private state: ConnectionState = 'idle';
  private readonly callbacks: SignalingClientCallbacks;
  private readonly url: string;

  constructor(callbacks: SignalingClientCallbacks, url = resolveSignalingUrl()) {
    this.callbacks = callbacks;
    this.url = url;
  }

  getState(): ConnectionState {
    return this.state;
  }

  connect(): void {
    this.disconnect();
    this.setState('connecting');

    const ws = new WebSocket(this.url);
    this.ws = ws;

    ws.addEventListener('open', () => {
      if (this.ws !== ws) return;
      this.setState('open');
      this.callbacks.onOpen?.();
    });

    ws.addEventListener('message', (event: MessageEvent<string>) => {
      if (this.ws !== ws || typeof event.data !== 'string') return;
      const parsed = parseServerMessage(event.data);
      if (parsed) {
        this.callbacks.onMessage?.(parsed);
      }
    });

    ws.addEventListener('error', () => {
      if (this.ws !== ws) return;
      this.setState('error');
    });

    ws.addEventListener('close', (event) => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.setState('closed');
      this.callbacks.onClose?.(event);
    });
  }

  send(message: ClientToServerMessage): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    this.ws.send(serializeMessage(message));
    return true;
  }

  disconnect(): void {
    if (!this.ws) {
      return;
    }
    const ws = this.ws;
    this.ws = null;
    ws.close(1000, 'Client disconnected');
    this.setState('closed');
  }

  private setState(next: ConnectionState): void {
    if (this.state === next) return;
    this.state = next;
    this.callbacks.onStateChange?.(next);
  }
}

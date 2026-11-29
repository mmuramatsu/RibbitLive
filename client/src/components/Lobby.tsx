import { useState, type FormEvent } from 'react';
import { sanitizeRoomId, sanitizeUserName } from '@ribbitlive/shared';
import {
  isPackagedDesktopApp,
  resolveSignalingUrl,
  saveSignalingUrl,
} from '../services/signalingClient';

interface LobbyProps {
  initialRoomId: string;
  moderationNotice?: string | null;
  isJoining?: boolean;
  onJoin: (roomId: string, userName: string) => void;
}

function generateRoomId(): string {
  const words = ['amber', 'cedar', 'cobalt', 'coral', 'delta', 'nova', 'pulse', 'ridge'];
  const word = words[Math.floor(Math.random() * words.length)] ?? 'room';
  const suffix = Math.random().toString(36).slice(2, 6);
  return `${word}-${suffix}`;
}

export function Lobby({
  initialRoomId,
  moderationNotice,
  isJoining = false,
  onJoin,
}: LobbyProps) {
  const isPackagedDesktop = isPackagedDesktopApp();
  const [roomId, setRoomId] = useState(initialRoomId);
  const [userName, setUserName] = useState('');
  const [serverUrl, setServerUrl] = useState(() =>
    isPackagedDesktop ? resolveSignalingUrl() : '',
  );
  const [validationError, setValidationError] = useState<string | null>(null);

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const cleanRoom = sanitizeRoomId(roomId);
    const cleanName = sanitizeUserName(userName);

    if (!cleanRoom) {
      setValidationError('Please enter a Room ID (letters, numbers, hyphens, or underscores).');
      return;
    }
    if (!cleanName) {
      setValidationError('Please enter a display name.');
      return;
    }
    if (isPackagedDesktop) {
      const cleanUrl = serverUrl.trim();
      if (!/^wss?:\/\/.+/i.test(cleanUrl)) {
        setValidationError('Signaling server URL must start with ws:// or wss://');
        return;
      }
      saveSignalingUrl(cleanUrl);
    }

    setValidationError(null);
    onJoin(cleanRoom, cleanName);
  };

  return (
    <main className="lobby-shell">
      <section className="lobby-card">
        <div className="lobby-brand">
          <span className="brand-dot" aria-hidden="true" />
          <h1>Ribbit Live</h1>
          <span className="badge-subtle">P2P Screen Share</span>
        </div>

        <p className="lobby-subtitle">
          Join an ephemeral room to share your screen with system or tab audio over direct WebRTC
          peer-to-peer connections.
        </p>

        {moderationNotice && (
          <p className="inline-error" role="alert" style={{ marginBottom: '1rem' }}>
            {moderationNotice}
          </p>
        )}

        <form className="lobby-form" onSubmit={handleSubmit}>
          <div className="field">
            <label htmlFor="display-name">Display Name</label>
            <input
              id="display-name"
              type="text"
              value={userName}
              onChange={(e) => setUserName(e.target.value)}
              placeholder="e.g. Alex"
              maxLength={40}
              autoFocus
              required
            />
          </div>

          <div className="field">
            <label htmlFor="room-id">Room ID</label>
            <div className="room-input-row">
              <input
                id="room-id"
                type="text"
                value={roomId}
                onChange={(e) => setRoomId(e.target.value)}
                placeholder="e.g. design-review"
                maxLength={64}
                required
              />
              <button
                type="button"
                className="btn btn-secondary"
                onClick={() => setRoomId(generateRoomId())}
              >
                Generate
              </button>
            </div>
          </div>

          {isPackagedDesktop && (
            <div className="field">
              <label htmlFor="signaling-url">Signaling Server</label>
              <input
                id="signaling-url"
                type="text"
                value={serverUrl}
                onChange={(e) => setServerUrl(e.target.value)}
                placeholder="ws://localhost:3001/ws"
                required
              />
            </div>
          )}

          {validationError && (
            <p className="inline-error" role="alert">
              {validationError}
            </p>
          )}

          <button type="submit" className="btn btn-primary btn-full" disabled={isJoining}>
            {isJoining
              ? 'Joining Room...'
              : initialRoomId
                ? `Join Room "${initialRoomId}"`
                : 'Join or Create Room'}
          </button>
        </form>

        <footer className="lobby-footnote">
          No accounts, no recordings, zero idle media bandwidth. Optimal for 1 broadcaster and up to
          3–4 concurrent viewers.
        </footer>
      </section>
    </main>
  );
}

import { useEffect, useState } from 'react';
import { sanitizeRoomId } from '@ssp/shared';
import { Lobby } from './components/Lobby';
import { RoomView } from './components/RoomView';

interface ActiveSession {
  roomId: string;
  userName: string;
}

function readRoomIdFromLocation(): string {
  const match = /^\/room\/([^/]+)\/?$/.exec(window.location.pathname);
  if (!match?.[1]) {
    return '';
  }
  try {
    return sanitizeRoomId(decodeURIComponent(match[1]));
  } catch {
    return '';
  }
}

export function App() {
  const [urlRoomId, setUrlRoomId] = useState<string>(() => readRoomIdFromLocation());
  const [session, setSession] = useState<ActiveSession | null>(null);

  useEffect(() => {
    const onPopState = () => {
      const nextRoomId = readRoomIdFromLocation();
      setUrlRoomId(nextRoomId);
      if (!nextRoomId) {
        setSession(null);
      }
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, []);

  const handleJoin = (roomId: string, userName: string) => {
    const targetPath = `/room/${encodeURIComponent(roomId)}`;
    if (window.location.pathname !== targetPath) {
      window.history.pushState(null, '', targetPath);
    }
    setUrlRoomId(roomId);
    setSession({ roomId, userName });
  };

  const handleLeave = () => {
    if (window.location.pathname !== '/') {
      window.history.pushState(null, '', '/');
    }
    setUrlRoomId('');
    setSession(null);
  };

  if (!session) {
    return <Lobby initialRoomId={urlRoomId} onJoin={handleJoin} />;
  }

  return (
    <RoomView
      roomId={session.roomId}
      userName={session.userName}
      onLeaveRoom={handleLeave}
    />
  );
}

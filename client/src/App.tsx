import { useCallback, useEffect, useState } from 'react';
import { sanitizeRoomId } from '@ribbitlive/shared';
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
  const [hasJoinedRoom, setHasJoinedRoom] = useState(false);
  const [moderationNotice, setModerationNotice] = useState<string | null>(null);

  useEffect(() => {
    const onPopState = () => {
      const nextRoomId = readRoomIdFromLocation();
      setUrlRoomId(nextRoomId);
      if (!nextRoomId) {
        setHasJoinedRoom(false);
        setSession(null);
      }
    };
    window.addEventListener('popstate', onPopState);
    return () => window.removeEventListener('popstate', onPopState);
  }, []);

  const handleJoin = (roomId: string, userName: string) => {
    setModerationNotice(null);
    setHasJoinedRoom(false);
    setUrlRoomId(roomId);
    setSession({ roomId, userName });
  };

  const handleJoined = useCallback(() => {
    setHasJoinedRoom(true);
    setSession((cur) => {
      if (cur) {
        const targetPath = `/room/${encodeURIComponent(cur.roomId)}`;
        if (window.location.pathname !== targetPath) {
          window.history.pushState(null, '', targetPath);
        }
      }
      return cur;
    });
  }, []);

  const handleLeave = useCallback(() => {
    if (window.location.pathname !== '/') {
      window.history.pushState(null, '', '/');
    }
    setHasJoinedRoom(false);
    setUrlRoomId('');
    setSession(null);
  }, []);

  const handleModerated = useCallback((notice: string) => {
    setModerationNotice(notice);
    if (window.location.pathname !== '/') {
      window.history.pushState(null, '', '/');
    }
    setHasJoinedRoom(false);
    setSession(null);
  }, []);

  return (
    <>
      {(!session || !hasJoinedRoom) && (
        <Lobby
          initialRoomId={urlRoomId}
          moderationNotice={moderationNotice}
          isJoining={session !== null && !hasJoinedRoom}
          onJoin={handleJoin}
        />
      )}

      {session && (
        <RoomView
          roomId={session.roomId}
          userName={session.userName}
          onLeaveRoom={handleLeave}
          onModerated={handleModerated}
          onJoined={handleJoined}
        />
      )}
    </>
  );
}

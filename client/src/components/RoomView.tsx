import { useRoomSession } from '../hooks/useRoomSession';
import { MainStage } from './MainStage';
import { RoomSidebar } from './RoomSidebar';

interface RoomViewProps {
  roomId: string;
  userName: string;
  onLeaveRoom: () => void;
}

export function RoomView({ roomId, userName, onLeaveRoom }: RoomViewProps) {
  const session = useRoomSession(roomId, userName);

  const activeBroadcaster =
    session.participants.find((p) => p.id === session.watchingBroadcasterId) ?? null;

  return (
    <div className="room-layout">
      {session.errorMessage && (
        <div className="error-toast" role="alert">
          <span>{session.errorMessage}</span>
          <button
            type="button"
            className="btn btn-ghost btn-xs"
            onClick={session.dismissError}
            aria-label="Dismiss error"
          >
            Dismiss
          </button>
        </div>
      )}

      <MainStage
        broadcaster={activeBroadcaster}
        remoteStream={session.remoteStream}
        hasRemoteAudio={session.hasRemoteAudio}
        streamStats={session.streamStats}
        isSelfSharing={session.isSharing}
        hasLocalAudio={session.hasLocalAudio}
        activeViewerCount={session.activeViewerCount}
        onStopWatching={session.stopWatching}
      />

      <RoomSidebar
        roomId={session.roomId}
        selfId={session.selfId}
        connectionState={session.connectionState}
        participants={session.participants}
        isSharing={session.isSharing}
        hasLocalAudio={session.hasLocalAudio}
        localAudioLabel={session.localAudioLabel}
        captureSurface={session.captureSurface}
        activeViewerCount={session.activeViewerCount}
        watchingBroadcasterId={session.watchingBroadcasterId}
        onStartSharing={session.startSharing}
        onChangeSource={session.changeSource}
        onSwitchDesktopAudioSource={session.switchDesktopAudioSource}
        onStopSharing={session.stopSharing}
        onWatchBroadcaster={session.watchBroadcaster}
        onStopWatching={session.stopWatching}
        onLeaveRoom={onLeaveRoom}
      />
    </div>
  );
}

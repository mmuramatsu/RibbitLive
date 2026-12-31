import { useRoomSession } from '../hooks/useRoomSession';
import { useI18n } from '../i18n/LanguageContext';
import { MainStage } from './MainStage';
import { RoomSidebar } from './RoomSidebar';

interface RoomViewProps {
  roomId: string;
  userName: string;
  onLeaveRoom: () => void;
  onModerated?: (notice: string) => void;
  onJoined?: () => void;
}

export function RoomView({
  roomId,
  userName,
  onLeaveRoom,
  onModerated,
  onJoined,
}: RoomViewProps) {
  const { t } = useI18n();
  const session = useRoomSession(roomId, userName, onModerated, onJoined);

  if (!session.hasJoined) {
    return null;
  }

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
            aria-label={t.roomView.dismissError}
          >
            {t.common.dismiss}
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
        onViewerConstraintsChange={session.updateViewerConstraints}
      />

      <RoomSidebar
        roomId={session.roomId}
        selfId={session.selfId}
        isOwner={session.isOwner}
        connectionState={session.connectionState}
        participants={session.participants}
        bannedUsers={session.bannedUsers}
        nativeBroadcasterAvailable={session.nativeBroadcasterAvailable}
        isSharing={session.isSharing}
        isNativeBroadcasting={session.isNativeBroadcasting}
        activeSourceId={session.activeSourceId}
        activeSourceTitle={session.activeSourceTitle}
        hasLocalAudio={session.hasLocalAudio}
        localAudioLabel={session.localAudioLabel}
        captureSurface={session.captureSurface}
        activeViewerCount={session.activeViewerCount}
        broadcastStats={session.broadcastStats}
        watchingBroadcasterId={session.watchingBroadcasterId}
        onStartSharing={session.startSharing}
        onStartNativeSharing={session.startNativeSharing}
        onChangeSource={session.changeSource}
        onChangeNativeSource={session.changeNativeSource}
        onUpdateNativeQuality={session.updateNativeQuality}
        onSwitchDesktopAudioSource={session.switchDesktopAudioSource}
        onStopSharing={session.stopSharing}
        onWatchBroadcaster={session.watchBroadcaster}
        onStopWatching={session.stopWatching}
        onKickUser={session.kickUser}
        onBanUser={session.banUser}
        onUnbanUser={session.unbanUser}
        onLeaveRoom={onLeaveRoom}
      />
    </div>
  );
}

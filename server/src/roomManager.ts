import type { RoomParticipant } from '@ssp/shared';

export interface ParticipantRecord {
  id: string;
  name: string;
  roomId: string;
  isSharing: boolean;
  /** The broadcaster this participant is currently watching, if any. */
  watchingBroadcasterId: string | null;
  /** Set of viewer IDs currently watching this participant's broadcast. */
  viewers: Set<string>;
}

export interface LeaveRoomResult {
  roomId: string;
  wasSharing: boolean;
  /** Broadcaster that must be notified via stop-watching because this viewer left. */
  stoppedWatchingBroadcasterId: string | null;
  /** Viewers who were watching this departing broadcaster. */
  affectedViewerIds: string[];
  remainingUsers: RoomParticipant[];
  roomPurged: boolean;
}

export interface WatchRegistrationResult {
  ok: true;
  /** If viewer switched streams, the previous broadcaster to notify via stop-watching. */
  previousBroadcasterId: string | null;
}

export interface WatchRegistrationError {
  ok: false;
  reason: 'not-in-room' | 'target-not-found' | 'cannot-watch-self' | 'target-not-sharing';
}

/**
 * Ephemeral in-memory room & presence manager (SRS NFR-2.2).
 * No data is persisted; rooms are created on first join and purged once empty.
 */
export class RoomManager {
  private readonly rooms = new Map<string, Map<string, ParticipantRecord>>();
  private readonly participantsById = new Map<string, ParticipantRecord>();

  joinRoom(roomId: string, userId: string, userName: string): RoomParticipant[] {
    let room = this.rooms.get(roomId);
    if (!room) {
      room = new Map();
      this.rooms.set(roomId, room);
    }

    const record: ParticipantRecord = {
      id: userId,
      name: userName,
      roomId,
      isSharing: false,
      watchingBroadcasterId: null,
      viewers: new Set(),
    };

    room.set(userId, record);
    this.participantsById.set(userId, record);

    return this.getRoomSnapshot(roomId);
  }

  leaveRoom(userId: string): LeaveRoomResult | null {
    const participant = this.participantsById.get(userId);
    if (!participant) {
      return null;
    }

    const { roomId, isSharing: wasSharing } = participant;
    const room = this.rooms.get(roomId);

    // If this user was watching a broadcaster, detach them from that broadcaster's viewer list.
    let stoppedWatchingBroadcasterId: string | null = null;
    if (participant.watchingBroadcasterId) {
      const broadcaster = room?.get(participant.watchingBroadcasterId);
      if (broadcaster) {
        broadcaster.viewers.delete(userId);
        stoppedWatchingBroadcasterId = broadcaster.id;
      }
      participant.watchingBroadcasterId = null;
    }

    // If this user was broadcasting, detach all active viewers.
    const affectedViewerIds = Array.from(participant.viewers);
    for (const viewerId of affectedViewerIds) {
      const viewer = room?.get(viewerId);
      if (viewer && viewer.watchingBroadcasterId === userId) {
        viewer.watchingBroadcasterId = null;
      }
    }
    participant.viewers.clear();

    room?.delete(userId);
    this.participantsById.delete(userId);

    let roomPurged = false;
    if (room && room.size === 0) {
      this.rooms.delete(roomId);
      roomPurged = true;
    }

    return {
      roomId,
      wasSharing,
      stoppedWatchingBroadcasterId,
      affectedViewerIds,
      remainingUsers: roomPurged ? [] : this.getRoomSnapshot(roomId),
      roomPurged,
    };
  }

  setShareStatus(
    userId: string,
    isSharing: boolean,
  ): { roomId: string; users: RoomParticipant[]; clearedViewerIds: string[] } | null {
    const participant = this.participantsById.get(userId);
    if (!participant) {
      return null;
    }

    participant.isSharing = isSharing;
    const clearedViewerIds: string[] = [];

    if (!isSharing) {
      const room = this.rooms.get(participant.roomId);
      for (const viewerId of participant.viewers) {
        clearedViewerIds.push(viewerId);
        const viewer = room?.get(viewerId);
        if (viewer && viewer.watchingBroadcasterId === userId) {
          viewer.watchingBroadcasterId = null;
        }
      }
      participant.viewers.clear();
    }

    return {
      roomId: participant.roomId,
      users: this.getRoomSnapshot(participant.roomId),
      clearedViewerIds,
    };
  }

  registerWatch(
    viewerId: string,
    targetBroadcasterId: string,
  ): WatchRegistrationResult | WatchRegistrationError {
    const viewer = this.participantsById.get(viewerId);
    if (!viewer) {
      return { ok: false, reason: 'not-in-room' };
    }

    if (viewerId === targetBroadcasterId) {
      return { ok: false, reason: 'cannot-watch-self' };
    }

    const room = this.rooms.get(viewer.roomId);
    const broadcaster = room?.get(targetBroadcasterId);
    if (!broadcaster) {
      return { ok: false, reason: 'target-not-found' };
    }

    if (!broadcaster.isSharing) {
      return { ok: false, reason: 'target-not-sharing' };
    }

    let previousBroadcasterId: string | null = null;
    if (
      viewer.watchingBroadcasterId &&
      viewer.watchingBroadcasterId !== targetBroadcasterId
    ) {
      const prev = room?.get(viewer.watchingBroadcasterId);
      if (prev) {
        prev.viewers.delete(viewerId);
        previousBroadcasterId = prev.id;
      }
    }

    viewer.watchingBroadcasterId = targetBroadcasterId;
    broadcaster.viewers.add(viewerId);

    return { ok: true, previousBroadcasterId };
  }

  unregisterWatch(viewerId: string, targetBroadcasterId: string): boolean {
    const viewer = this.participantsById.get(viewerId);
    if (!viewer) {
      return false;
    }

    const room = this.rooms.get(viewer.roomId);
    const broadcaster = room?.get(targetBroadcasterId);
    let removed = false;

    if (viewer.watchingBroadcasterId === targetBroadcasterId) {
      viewer.watchingBroadcasterId = null;
      removed = true;
    }

    if (broadcaster?.viewers.delete(viewerId)) {
      removed = true;
    }

    return removed;
  }

  getParticipant(userId: string): ParticipantRecord | undefined {
    return this.participantsById.get(userId);
  }

  areInSameRoom(userIdA: string, userIdB: string): boolean {
    const a = this.participantsById.get(userIdA);
    const b = this.participantsById.get(userIdB);
    return Boolean(a && b && a.roomId === b.roomId);
  }

  getRoomSnapshot(roomId: string): RoomParticipant[] {
    const room = this.rooms.get(roomId);
    if (!room) {
      return [];
    }
    return Array.from(room.values()).map((p) => ({
      id: p.id,
      name: p.name,
      isSharing: p.isSharing,
    }));
  }

  getRoomMemberIds(roomId: string): string[] {
    const room = this.rooms.get(roomId);
    return room ? Array.from(room.keys()) : [];
  }

  getStats(): { rooms: number; participants: number } {
    return {
      rooms: this.rooms.size,
      participants: this.participantsById.size,
    };
  }
}

import { randomUUID } from 'node:crypto';
import type { BannedParticipant, RoomParticipant } from '@ribbitlive/shared';

export interface ParticipantRecord {
  id: string;
  name: string;
  roomId: string;
  clientToken: string;
  ip: string | null;
  isSharing: boolean;
  /** The broadcaster this participant is currently watching, if any. */
  watchingBroadcasterId: string | null;
  /** Set of viewer IDs currently watching this participant's broadcast. */
  viewers: Set<string>;
}

export interface BanRecord {
  banId: string;
  name: string;
  clientToken: string | null;
  ip: string | null;
}

interface RoomRecord {
  roomId: string;
  /** Persistent token of the user who originally created this room instance. */
  creatorToken: string;
  /** Current socket clientId of the room owner (null while the creator is away). */
  ownerUserId: string | null;
  participants: Map<string, ParticipantRecord>;
  bans: Map<string, BanRecord>;
}

export interface RoomSnapshot {
  roomId: string;
  ownerId: string | null;
  users: RoomParticipant[];
  bannedUsers: BannedParticipant[];
}

export interface JoinRoomOptions {
  clientToken?: string;
  ip?: string | null;
}

export type JoinRoomResult =
  | {
      ok: true;
      snapshot: RoomSnapshot;
    }
  | {
      ok: false;
      reason: 'banned';
    };

export interface LeaveRoomResult {
  roomId: string;
  wasSharing: boolean;
  /** Broadcaster that must be notified via stop-watching because this viewer left. */
  stoppedWatchingBroadcasterId: string | null;
  /** Viewers who were watching this departing broadcaster. */
  affectedViewerIds: string[];
  remainingUsers: RoomParticipant[];
  ownerId: string | null;
  bannedUsers: BannedParticipant[];
  roomPurged: boolean;
}

export type ModerationResult =
  | {
      ok: true;
      leaveResult: LeaveRoomResult;
      targetName: string;
    }
  | {
      ok: false;
      reason: 'not-in-room' | 'not-owner' | 'target-not-found' | 'cannot-moderate-self';
    };

export type UnbanResult =
  | {
      ok: true;
      snapshot: RoomSnapshot;
    }
  | {
      ok: false;
      reason: 'not-in-room' | 'not-owner' | 'ban-not-found';
    };

export interface WatchRegistrationResult {
  ok: true;
  /** If viewer switched streams, the previous broadcaster to notify via stop-watching. */
  previousBroadcasterId: string | null;
}

export interface WatchRegistrationError {
  ok: false;
  reason: 'not-in-room' | 'target-not-found' | 'cannot-watch-self' | 'target-not-sharing';
}

export function normalizeIpAddress(rawIp?: string | null): string | null {
  if (!rawIp) return null;
  const trimmed = rawIp.trim();
  if (!trimmed) return null;
  if (trimmed.toLowerCase().startsWith('::ffff:')) {
    return trimmed.slice(7);
  }
  return trimmed;
}

export function isLoopbackIp(ip?: string | null): boolean {
  if (!ip) return true;
  const normalized = normalizeIpAddress(ip);
  if (!normalized) return true;
  return (
    normalized === '127.0.0.1' ||
    normalized === '::1' ||
    normalized.toLowerCase() === 'localhost'
  );
}

/**
 * Ephemeral in-memory room & presence manager (SRS NFR-2.2).
 * No data is persisted; rooms (and their ban lists / owner token) are created on
 * first join and purged once the last participant leaves.
 */
export class RoomManager {
  private readonly rooms = new Map<string, RoomRecord>();
  private readonly participantsById = new Map<string, ParticipantRecord>();

  joinRoom(
    roomId: string,
    userId: string,
    userName: string,
    options: JoinRoomOptions = {},
  ): RoomParticipant[] {
    const res = this.tryJoinRoom(roomId, userId, userName, options);
    return res.ok ? res.snapshot.users : [];
  }

  tryJoinRoom(
    roomId: string,
    userId: string,
    userName: string,
    options: JoinRoomOptions = {},
  ): JoinRoomResult {
    const cleanToken = options.clientToken?.trim() || userId;
    const normalizedIp = normalizeIpAddress(options.ip);
    const trackableIp = isLoopbackIp(normalizedIp) ? null : normalizedIp;

    let room = this.rooms.get(roomId);
    if (!room) {
      room = {
        roomId,
        creatorToken: cleanToken,
        ownerUserId: userId,
        participants: new Map(),
        bans: new Map(),
      };
      this.rooms.set(roomId, room);
    } else {
      // Check if this user is banned by device token or non-loopback IP.
      // Never block the original room creator's token.
      if (cleanToken !== room.creatorToken && this.isBannedInRoom(room, cleanToken, trackableIp)) {
        return { ok: false, reason: 'banned' };
      }

      // Restore ownership if the original creator reconnects while the room is still alive.
      if (cleanToken === room.creatorToken) {
        room.ownerUserId = userId;
      }
    }

    const record: ParticipantRecord = {
      id: userId,
      name: userName,
      roomId,
      clientToken: cleanToken,
      ip: trackableIp,
      isSharing: false,
      watchingBroadcasterId: null,
      viewers: new Set(),
    };

    room.participants.set(userId, record);
    this.participantsById.set(userId, record);

    return {
      ok: true,
      snapshot: this.buildRoomSnapshot(room),
    };
  }

  private isBannedInRoom(
    room: RoomRecord,
    clientToken: string,
    trackableIp: string | null,
  ): boolean {
    for (const ban of room.bans.values()) {
      if (ban.clientToken && ban.clientToken === clientToken) {
        return true;
      }
      if (trackableIp && ban.ip && ban.ip === trackableIp) {
        return true;
      }
    }
    return false;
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
      const broadcaster = room?.participants.get(participant.watchingBroadcasterId);
      if (broadcaster) {
        broadcaster.viewers.delete(userId);
        stoppedWatchingBroadcasterId = broadcaster.id;
      }
      participant.watchingBroadcasterId = null;
    }

    // If this user was broadcasting, detach all active viewers.
    const affectedViewerIds = Array.from(participant.viewers);
    for (const viewerId of affectedViewerIds) {
      const viewer = room?.participants.get(viewerId);
      if (viewer && viewer.watchingBroadcasterId === userId) {
        viewer.watchingBroadcasterId = null;
      }
    }
    participant.viewers.clear();

    room?.participants.delete(userId);
    this.participantsById.delete(userId);

    if (room && room.ownerUserId === userId) {
      // Keep ownership tied strictly to the creator's token (no owner while they are away).
      room.ownerUserId = null;
    }

    let roomPurged = false;
    if (room && room.participants.size === 0) {
      this.rooms.delete(roomId);
      roomPurged = true;
    }

    const snap = !room || roomPurged ? null : this.buildRoomSnapshot(room);

    return {
      roomId,
      wasSharing,
      stoppedWatchingBroadcasterId,
      affectedViewerIds,
      remainingUsers: snap ? snap.users : [],
      ownerId: snap ? snap.ownerId : null,
      bannedUsers: snap ? snap.bannedUsers : [],
      roomPurged,
    };
  }

  kickParticipant(actorId: string, targetUserId: string): ModerationResult {
    const actor = this.participantsById.get(actorId);
    if (!actor) {
      return { ok: false, reason: 'not-in-room' };
    }
    const room = this.rooms.get(actor.roomId);
    if (!room || room.ownerUserId !== actorId) {
      return { ok: false, reason: 'not-owner' };
    }
    if (actorId === targetUserId) {
      return { ok: false, reason: 'cannot-moderate-self' };
    }
    const target = room.participants.get(targetUserId);
    if (!target) {
      return { ok: false, reason: 'target-not-found' };
    }

    const targetName = target.name;
    const leaveResult = this.leaveRoom(targetUserId)!;
    return {
      ok: true,
      leaveResult,
      targetName,
    };
  }

  banParticipant(actorId: string, targetUserId: string): ModerationResult {
    const actor = this.participantsById.get(actorId);
    if (!actor) {
      return { ok: false, reason: 'not-in-room' };
    }
    const room = this.rooms.get(actor.roomId);
    if (!room || room.ownerUserId !== actorId) {
      return { ok: false, reason: 'not-owner' };
    }
    if (actorId === targetUserId) {
      return { ok: false, reason: 'cannot-moderate-self' };
    }
    const target = room.participants.get(targetUserId);
    if (!target) {
      return { ok: false, reason: 'target-not-found' };
    }

    // Do not ban the IP if the target shares the exact same public IP as the owner
    // (e.g., two devices on the same home Wi-Fi); in that case, ban by device token only.
    const ipToBan =
      target.ip && target.ip !== actor.ip ? target.ip : null;

    // Avoid duplicate ban entries for the same token/IP.
    let existingBan: BanRecord | undefined;
    for (const b of room.bans.values()) {
      if (
        (target.clientToken && b.clientToken === target.clientToken) ||
        (ipToBan && b.ip === ipToBan)
      ) {
        existingBan = b;
        break;
      }
    }

    if (existingBan) {
      existingBan.name = target.name;
      existingBan.clientToken = target.clientToken || existingBan.clientToken;
      existingBan.ip = ipToBan || existingBan.ip;
    } else {
      const banId = randomUUID();
      room.bans.set(banId, {
        banId,
        name: target.name,
        clientToken: target.clientToken,
        ip: ipToBan,
      });
    }

    const targetName = target.name;
    const leaveResult = this.leaveRoom(targetUserId)!;
    return {
      ok: true,
      leaveResult,
      targetName,
    };
  }

  unbanParticipant(actorId: string, banId: string): UnbanResult {
    const actor = this.participantsById.get(actorId);
    if (!actor) {
      return { ok: false, reason: 'not-in-room' };
    }
    const room = this.rooms.get(actor.roomId);
    if (!room || room.ownerUserId !== actorId) {
      return { ok: false, reason: 'not-owner' };
    }
    if (!room.bans.delete(banId)) {
      return { ok: false, reason: 'ban-not-found' };
    }

    return {
      ok: true,
      snapshot: this.buildRoomSnapshot(room),
    };
  }

  setShareStatus(
    userId: string,
    isSharing: boolean,
  ): {
    roomId: string;
    ownerId: string | null;
    users: RoomParticipant[];
    bannedUsers: BannedParticipant[];
    clearedViewerIds: string[];
  } | null {
    const participant = this.participantsById.get(userId);
    if (!participant) {
      return null;
    }

    const room = this.rooms.get(participant.roomId);
    if (!room) {
      return null;
    }

    participant.isSharing = isSharing;
    const clearedViewerIds: string[] = [];

    if (!isSharing) {
      for (const viewerId of participant.viewers) {
        clearedViewerIds.push(viewerId);
        const viewer = room.participants.get(viewerId);
        if (viewer && viewer.watchingBroadcasterId === userId) {
          viewer.watchingBroadcasterId = null;
        }
      }
      participant.viewers.clear();
    }

    const snap = this.buildRoomSnapshot(room);
    return {
      roomId: participant.roomId,
      ownerId: snap.ownerId,
      users: snap.users,
      bannedUsers: snap.bannedUsers,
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
    const broadcaster = room?.participants.get(targetBroadcasterId);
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
      const prev = room?.participants.get(viewer.watchingBroadcasterId);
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
    const broadcaster = room?.participants.get(targetBroadcasterId);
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

  private buildRoomSnapshot(room: RoomRecord): RoomSnapshot {
    const users: RoomParticipant[] = Array.from(room.participants.values()).map((p) => ({
      id: p.id,
      name: p.name,
      isSharing: p.isSharing,
      isOwner: room.ownerUserId === p.id,
    }));
    const bannedUsers: BannedParticipant[] = Array.from(room.bans.values()).map((b) => ({
      banId: b.banId,
      name: b.name,
    }));
    return {
      roomId: room.roomId,
      ownerId: room.ownerUserId,
      users,
      bannedUsers,
    };
  }

  getRoomSnapshot(roomId: string): RoomParticipant[] {
    const room = this.rooms.get(roomId);
    if (!room) {
      return [];
    }
    return this.buildRoomSnapshot(room).users;
  }

  getFullRoomSnapshot(roomId: string): RoomSnapshot | null {
    const room = this.rooms.get(roomId);
    return room ? this.buildRoomSnapshot(room) : null;
  }

  getRoomMemberIds(roomId: string): string[] {
    const room = this.rooms.get(roomId);
    return room ? Array.from(room.participants.keys()) : [];
  }

  getStats(): { rooms: number; participants: number } {
    return {
      rooms: this.rooms.size,
      participants: this.participantsById.size,
    };
  }
}

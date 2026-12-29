import { randomUUID } from 'node:crypto';
import type { IncomingMessage, Server as HttpServer } from 'node:http';
import type { Server as HttpsServer } from 'node:https';
import { WebSocket, WebSocketServer } from 'ws';
import {
  parseClientMessage,
  sanitizeRoomId,
  sanitizeUserName,
  serializeMessage,
  type ClientToServerMessage,
  type IceServerConfig,
  type ServerToClientMessage,
} from '@ribbitlive/shared';
import {
  normalizeIpAddress,
  RoomManager,
  type LeaveRoomResult,
  type RoomSnapshot,
} from './roomManager.js';

interface TrackedSocket {
  id: string;
  ws: WebSocket;
  ip: string | null;
  isAlive: boolean;
}

export interface SignalingServerOptions {
  server: HttpServer | HttpsServer;
  path?: string;
  heartbeatIntervalMs?: number;
  getIceServers?: (clientId: string) => IceServerConfig[];
}

export interface SignalingServerInstance {
  wss: WebSocketServer;
  roomManager: RoomManager;
  close: () => Promise<void>;
}

function extractClientIp(req?: IncomingMessage): string | null {
  if (!req) return null;
  const cfIp = req.headers['cf-connecting-ip'];
  if (typeof cfIp === 'string' && cfIp.trim()) {
    return normalizeIpAddress(cfIp);
  }
  const xff = req.headers['x-forwarded-for'];
  if (typeof xff === 'string' && xff.trim()) {
    const first = xff.split(',')[0];
    if (first) {
      return normalizeIpAddress(first);
    }
  }
  return normalizeIpAddress(req.socket?.remoteAddress ?? null);
}

export function createSignalingServer(
  options: SignalingServerOptions,
): SignalingServerInstance {
  const { server, path = '/ws', heartbeatIntervalMs = 15_000, getIceServers } = options;
  const roomManager = new RoomManager();
  const sockets = new Map<string, TrackedSocket>();

  const wss = new WebSocketServer({ server, path });

  function sendTo(clientId: string, message: ServerToClientMessage): void {
    const client = sockets.get(clientId);
    if (!client || client.ws.readyState !== WebSocket.OPEN) {
      return;
    }
    client.ws.send(serializeMessage(message));
  }

  function broadcastToRoom(
    roomId: string,
    message: ServerToClientMessage,
    excludeClientId?: string,
  ): void {
    const encoded = serializeMessage(message);
    for (const memberId of roomManager.getRoomMemberIds(roomId)) {
      if (memberId === excludeClientId) {
        continue;
      }
      const client = sockets.get(memberId);
      if (client && client.ws.readyState === WebSocket.OPEN) {
        client.ws.send(encoded);
      }
    }
  }

  /**
   * Broadcasts `room-state` to all members in the room, including `bannedUsers`
   * ONLY for the room owner so non-owners never see moderation lists, and
   * fresh `iceServers` (STUN + dynamic TURN credentials) for the joining client.
   */
  function broadcastRoomState(
    snapshot: RoomSnapshot,
    includeSelfIdFor?: string,
  ): void {
    for (const memberId of roomManager.getRoomMemberIds(snapshot.roomId)) {
      const isOwner = snapshot.ownerId === memberId;
      const isJoiningClient = memberId === includeSelfIdFor;
      const iceServers =
        isJoiningClient && getIceServers ? getIceServers(memberId) : undefined;
      sendTo(memberId, {
        type: 'room-state',
        payload: {
          roomId: snapshot.roomId,
          ...(isJoiningClient ? { selfId: memberId } : {}),
          ownerId: snapshot.ownerId,
          users: snapshot.users,
          ...(isOwner ? { bannedUsers: snapshot.bannedUsers } : {}),
          ...(iceServers && iceServers.length > 0 ? { iceServers } : {}),
        },
      });
    }
  }

  function notifyDepartureEffects(departedUserId: string, leaveResult: LeaveRoomResult): void {
    // Immediately instruct broadcaster to close RTCPeerConnection for the departed viewer (AC-6).
    if (leaveResult.stoppedWatchingBroadcasterId) {
      sendTo(leaveResult.stoppedWatchingBroadcasterId, {
        type: 'stop-watching',
        payload: {
          targetBroadcasterId: leaveResult.stoppedWatchingBroadcasterId,
          viewerId: departedUserId,
        },
      });
    }

    if (!leaveResult.roomPurged) {
      if (leaveResult.wasSharing) {
        broadcastToRoom(leaveResult.roomId, {
          type: 'share-status',
          payload: {
            userId: departedUserId,
            isSharing: false,
          },
        });
      }

      broadcastRoomState({
        roomId: leaveResult.roomId,
        ownerId: leaveResult.ownerId,
        users: leaveResult.remainingUsers,
        bannedUsers: leaveResult.bannedUsers,
      });
    }
  }

  function sendError(clientId: string, code: string, message: string): void {
    sendTo(clientId, {
      type: 'error',
      payload: { code, message },
    });
  }

  function handleDisconnect(clientId: string): void {
    sockets.delete(clientId);
    const leaveResult = roomManager.leaveRoom(clientId);
    if (!leaveResult) {
      return;
    }
    notifyDepartureEffects(clientId, leaveResult);
  }

  function handleMessage(clientId: string, message: ClientToServerMessage): void {
    switch (message.type) {
      case 'join-room': {
        const roomId = sanitizeRoomId(message.payload.roomId);
        const userName = sanitizeUserName(message.payload.userName);

        if (!roomId || !userName) {
          sendError(clientId, 'INVALID_JOIN', 'Valid roomId and userName are required.');
          return;
        }

        // If already in another room, cleanly depart first.
        const existing = roomManager.getParticipant(clientId);
        if (existing) {
          const prevLeave = roomManager.leaveRoom(clientId);
          if (prevLeave) {
            notifyDepartureEffects(clientId, prevLeave);
          }
        }

        const tracked = sockets.get(clientId);
        const joinResult = roomManager.tryJoinRoom(roomId, clientId, userName, {
          clientToken: message.payload.clientToken,
          ip: tracked?.ip ?? null,
        });

        if (!joinResult.ok) {
          sendTo(clientId, {
            type: 'room-moderated',
            payload: {
              roomId,
              action: 'banned',
              message: `You are banned from joining room "${roomId}".`,
            },
          });
          return;
        }

        // Broadcast updated room-state (with selfId for the joining user, and bannedUsers for the owner).
        broadcastRoomState(joinResult.snapshot, clientId);
        return;
      }

      case 'share-status': {
        const result = roomManager.setShareStatus(clientId, message.payload.isSharing);
        if (!result) {
          sendError(clientId, 'NOT_IN_ROOM', 'Join a room before updating share status.');
          return;
        }

        broadcastToRoom(result.roomId, {
          type: 'share-status',
          payload: {
            userId: clientId,
            isSharing: message.payload.isSharing,
          },
        });

        broadcastRoomState({
          roomId: result.roomId,
          ownerId: result.ownerId,
          users: result.users,
          bannedUsers: result.bannedUsers,
        });
        return;
      }

      case 'watch-request': {
        const { targetBroadcasterId } = message.payload;
        const result = roomManager.registerWatch(clientId, targetBroadcasterId);

        if (!result.ok) {
          sendError(
            clientId,
            'WATCH_REJECTED',
            `Cannot watch target broadcaster (${result.reason}).`,
          );
          return;
        }

        if (result.previousBroadcasterId) {
          sendTo(result.previousBroadcasterId, {
            type: 'stop-watching',
            payload: {
              targetBroadcasterId: result.previousBroadcasterId,
              viewerId: clientId,
            },
          });
        }

        sendTo(targetBroadcasterId, {
          type: 'watch-request',
          payload: {
            targetBroadcasterId,
            viewerId: clientId,
          },
        });
        return;
      }

      case 'stop-watching': {
        const { targetBroadcasterId } = message.payload;
        if (!roomManager.areInSameRoom(clientId, targetBroadcasterId)) {
          return;
        }
        roomManager.unregisterWatch(clientId, targetBroadcasterId);
        sendTo(targetBroadcasterId, {
          type: 'stop-watching',
          payload: {
            targetBroadcasterId,
            viewerId: clientId,
          },
        });
        return;
      }

      case 'viewer-constraints': {
        const { targetBroadcasterId, visible, maxWidth, maxHeight } = message.payload;
        if (!roomManager.areInSameRoom(clientId, targetBroadcasterId)) {
          return;
        }
        const viewer = roomManager.getParticipant(clientId);
        if (!viewer || viewer.watchingBroadcasterId !== targetBroadcasterId) {
          return;
        }
        sendTo(targetBroadcasterId, {
          type: 'viewer-constraints',
          payload: {
            targetBroadcasterId,
            viewerId: clientId,
            visible,
            ...(maxWidth !== undefined ? { maxWidth } : {}),
            ...(maxHeight !== undefined ? { maxHeight } : {}),
          },
        });
        return;
      }

      case 'webrtc-offer': {
        const { targetId, sdp } = message.payload;
        if (!roomManager.areInSameRoom(clientId, targetId)) {
          sendError(clientId, 'PEER_NOT_IN_ROOM', 'Target peer is not in your room.');
          return;
        }
        sendTo(targetId, {
          type: 'webrtc-offer',
          payload: {
            targetId,
            senderId: clientId,
            sdp,
          },
        });
        return;
      }

      case 'webrtc-answer': {
        const { targetId, sdp } = message.payload;
        if (!roomManager.areInSameRoom(clientId, targetId)) {
          sendError(clientId, 'PEER_NOT_IN_ROOM', 'Target peer is not in your room.');
          return;
        }
        sendTo(targetId, {
          type: 'webrtc-answer',
          payload: {
            targetId,
            senderId: clientId,
            sdp,
          },
        });
        return;
      }

      case 'ice-candidate': {
        const { targetId, candidate, senderRole } = message.payload;
        if (!roomManager.areInSameRoom(clientId, targetId)) {
          return;
        }
        sendTo(targetId, {
          type: 'ice-candidate',
          payload: {
            targetId,
            senderId: clientId,
            candidate,
            ...(senderRole ? { senderRole } : {}),
          },
        });
        return;
      }

      case 'kick-user': {
        const { targetUserId } = message.payload;
        const result = roomManager.kickParticipant(clientId, targetUserId);
        if (!result.ok) {
          sendError(clientId, 'KICK_REJECTED', `Could not kick user (${result.reason}).`);
          return;
        }

        sendTo(targetUserId, {
          type: 'room-moderated',
          payload: {
            roomId: result.leaveResult.roomId,
            action: 'kicked',
            message: `You were kicked from room "${result.leaveResult.roomId}" by the room owner.`,
          },
        });

        notifyDepartureEffects(targetUserId, result.leaveResult);
        return;
      }

      case 'ban-user': {
        const { targetUserId } = message.payload;
        const result = roomManager.banParticipant(clientId, targetUserId);
        if (!result.ok) {
          sendError(clientId, 'BAN_REJECTED', `Could not ban user (${result.reason}).`);
          return;
        }

        sendTo(targetUserId, {
          type: 'room-moderated',
          payload: {
            roomId: result.leaveResult.roomId,
            action: 'banned',
            message: `You have been banned from room "${result.leaveResult.roomId}" by the room owner.`,
          },
        });

        notifyDepartureEffects(targetUserId, result.leaveResult);
        return;
      }

      case 'unban-user': {
        const { banId } = message.payload;
        const result = roomManager.unbanParticipant(clientId, banId);
        if (!result.ok) {
          sendError(clientId, 'UNBAN_REJECTED', `Could not unban user (${result.reason}).`);
          return;
        }

        broadcastRoomState(result.snapshot);
        return;
      }
    }
  }

  wss.on('connection', (ws: WebSocket, req: IncomingMessage) => {
    const clientId = randomUUID();
    const tracked: TrackedSocket = {
      id: clientId,
      ws,
      ip: extractClientIp(req),
      isAlive: true,
    };
    sockets.set(clientId, tracked);

    ws.on('pong', () => {
      tracked.isAlive = true;
    });

    ws.on('message', (data) => {
      const raw = typeof data === 'string' ? data : data.toString('utf-8');
      const parsed = parseClientMessage(raw);
      if (!parsed) {
        sendError(clientId, 'INVALID_MESSAGE', 'Malformed signaling message.');
        return;
      }
      handleMessage(clientId, parsed);
    });

    ws.on('close', () => {
      handleDisconnect(clientId);
    });

    ws.on('error', () => {
      handleDisconnect(clientId);
    });
  });

  // Periodic WebSocket heartbeat to evict silently dropped peers.
  const heartbeat = setInterval(() => {
    for (const tracked of sockets.values()) {
      if (!tracked.isAlive) {
        tracked.ws.terminate();
        continue;
      }
      tracked.isAlive = false;
      tracked.ws.ping();
    }
  }, heartbeatIntervalMs);
  heartbeat.unref();

  return {
    wss,
    roomManager,
    close: () =>
      new Promise<void>((resolve) => {
        clearInterval(heartbeat);
        for (const tracked of sockets.values()) {
          tracked.ws.terminate();
        }
        sockets.clear();
        wss.close(() => resolve());
      }),
  };
}

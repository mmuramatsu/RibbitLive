import { randomUUID } from 'node:crypto';
import type { Server as HttpServer } from 'node:http';
import type { Server as HttpsServer } from 'node:https';
import { WebSocket, WebSocketServer } from 'ws';
import {
  parseClientMessage,
  sanitizeRoomId,
  sanitizeUserName,
  serializeMessage,
  type ClientToServerMessage,
  type ServerToClientMessage,
} from '@ssp/shared';
import { RoomManager } from './roomManager.js';

interface TrackedSocket {
  id: string;
  ws: WebSocket;
  isAlive: boolean;
}

export interface SignalingServerOptions {
  server: HttpServer | HttpsServer;
  path?: string;
  heartbeatIntervalMs?: number;
}

export interface SignalingServerInstance {
  wss: WebSocketServer;
  roomManager: RoomManager;
  close: () => Promise<void>;
}

export function createSignalingServer(
  options: SignalingServerOptions,
): SignalingServerInstance {
  const { server, path = '/ws', heartbeatIntervalMs = 15_000 } = options;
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

    // Immediately instruct broadcaster to close RTCPeerConnection for the departed viewer (AC-6).
    if (leaveResult.stoppedWatchingBroadcasterId) {
      sendTo(leaveResult.stoppedWatchingBroadcasterId, {
        type: 'stop-watching',
        payload: {
          targetBroadcasterId: leaveResult.stoppedWatchingBroadcasterId,
          viewerId: clientId,
        },
      });
    }

    if (!leaveResult.roomPurged) {
      if (leaveResult.wasSharing) {
        broadcastToRoom(leaveResult.roomId, {
          type: 'share-status',
          payload: {
            userId: clientId,
            isSharing: false,
          },
        });
      }

      broadcastToRoom(leaveResult.roomId, {
        type: 'room-state',
        payload: {
          roomId: leaveResult.roomId,
          users: leaveResult.remainingUsers,
        },
      });
    }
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
            if (prevLeave.stoppedWatchingBroadcasterId) {
              sendTo(prevLeave.stoppedWatchingBroadcasterId, {
                type: 'stop-watching',
                payload: {
                  targetBroadcasterId: prevLeave.stoppedWatchingBroadcasterId,
                  viewerId: clientId,
                },
              });
            }
            if (!prevLeave.roomPurged) {
              if (prevLeave.wasSharing) {
                broadcastToRoom(prevLeave.roomId, {
                  type: 'share-status',
                  payload: { userId: clientId, isSharing: false },
                });
              }
              broadcastToRoom(prevLeave.roomId, {
                type: 'room-state',
                payload: { roomId: prevLeave.roomId, users: prevLeave.remainingUsers },
              });
            }
          }
        }

        const users = roomManager.joinRoom(roomId, clientId, userName);

        // Send room-state with selfId to the joining client.
        sendTo(clientId, {
          type: 'room-state',
          payload: {
            roomId,
            selfId: clientId,
            users,
          },
        });

        // Notify remaining room participants within <1s (FR-1.3).
        broadcastToRoom(
          roomId,
          {
            type: 'room-state',
            payload: {
              roomId,
              users,
            },
          },
          clientId,
        );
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

        broadcastToRoom(result.roomId, {
          type: 'room-state',
          payload: {
            roomId: result.roomId,
            users: result.users,
          },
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
    }
  }

  wss.on('connection', (ws: WebSocket) => {
    const clientId = randomUUID();
    const tracked: TrackedSocket = {
      id: clientId,
      ws,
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

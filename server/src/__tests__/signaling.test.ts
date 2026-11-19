import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { describe, it, beforeEach, afterEach } from 'node:test';
import { WebSocket } from 'ws';
import {
  parseServerMessage,
  serializeMessage,
  type ClientToServerMessage,
  type ServerToClientMessage,
} from '@ssp/shared';
import { RoomManager } from '../roomManager.js';
import { createSignalingServer, type SignalingServerInstance } from '../signalingServer.js';

class TestPeer {
  readonly ws: WebSocket;
  readonly queue: ServerToClientMessage[] = [];
  private waiters: Array<{
    predicate: (msg: ServerToClientMessage) => boolean;
    resolve: (msg: ServerToClientMessage) => void;
    reject: (err: Error) => void;
    timer: NodeJS.Timeout;
  }> = [];

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.on('message', (data) => {
      const raw = typeof data === 'string' ? data : data.toString('utf-8');
      const msg = parseServerMessage(raw);
      if (!msg) return;

      const idx = this.waiters.findIndex((w) => w.predicate(msg));
      if (idx !== -1) {
        const [waiter] = this.waiters.splice(idx, 1);
        clearTimeout(waiter!.timer);
        waiter!.resolve(msg);
      } else {
        this.queue.push(msg);
      }
    });
  }

  static connect(url: string): Promise<TestPeer> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(url);
      ws.once('open', () => resolve(new TestPeer(ws)));
      ws.once('error', reject);
    });
  }

  send(msg: ClientToServerMessage): void {
    this.ws.send(serializeMessage(msg));
  }

  nextMessage<T extends ServerToClientMessage['type']>(
    type: T,
    timeoutMs = 2000,
  ): Promise<Extract<ServerToClientMessage, { type: T }>> {
    const queuedIdx = this.queue.findIndex((m) => m.type === type);
    if (queuedIdx !== -1) {
      const [msg] = this.queue.splice(queuedIdx, 1);
      return Promise.resolve(msg as Extract<ServerToClientMessage, { type: T }>);
    }

    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.waiters.findIndex((w) => w.timer === timer);
        if (idx !== -1) this.waiters.splice(idx, 1);
        reject(new Error(`Timed out waiting for message type "${type}"`));
      }, timeoutMs);

      this.waiters.push({
        predicate: (m) => m.type === type,
        resolve: (m) => resolve(m as Extract<ServerToClientMessage, { type: T }>),
        reject,
        timer,
      });
    });
  }

  close(): Promise<void> {
    return new Promise((resolve) => {
      if (this.ws.readyState === WebSocket.CLOSED) {
        resolve();
        return;
      }
      this.ws.once('close', () => resolve());
      this.ws.close();
    });
  }
}

describe('RoomManager', () => {
  it('creates rooms dynamically and purges them when the last participant leaves', () => {
    const rm = new RoomManager();
    assert.deepEqual(rm.getStats(), { rooms: 0, participants: 0 });

    const snap1 = rm.joinRoom('demo-room', 'u1', 'Alice');
    assert.equal(snap1.length, 1);
    assert.deepEqual(rm.getStats(), { rooms: 1, participants: 1 });

    const snap2 = rm.joinRoom('demo-room', 'u2', 'Bob');
    assert.equal(snap2.length, 2);

    const leave1 = rm.leaveRoom('u1');
    assert.equal(leave1?.roomPurged, false);
    assert.equal(leave1?.remainingUsers.length, 1);

    const leave2 = rm.leaveRoom('u2');
    assert.equal(leave2?.roomPurged, true);
    assert.deepEqual(rm.getStats(), { rooms: 0, participants: 0 });
  });

  it('tracks watch relationships and reports previous broadcaster when switching streams', () => {
    const rm = new RoomManager();
    rm.joinRoom('r1', 'a', 'Alice');
    rm.joinRoom('r1', 'b', 'Bob');
    rm.joinRoom('r1', 'c', 'Charlie');

    // Cannot watch a non-sharing user
    assert.deepEqual(rm.registerWatch('c', 'a'), { ok: false, reason: 'target-not-sharing' });

    rm.setShareStatus('a', true);
    rm.setShareStatus('b', true);

    assert.deepEqual(rm.registerWatch('c', 'a'), { ok: true, previousBroadcasterId: null });
    assert.deepEqual(rm.registerWatch('c', 'b'), { ok: true, previousBroadcasterId: 'a' });

    // When Charlie leaves, Bob should be notified to stop watching
    const leave = rm.leaveRoom('c');
    assert.equal(leave?.stoppedWatchingBroadcasterId, 'b');
  });
});

describe('SignalingServer end-to-end flows', () => {
  let httpServer: ReturnType<typeof createServer>;
  let signaling: SignalingServerInstance;
  let wsUrl: string;

  beforeEach(async () => {
    httpServer = createServer();
    signaling = createSignalingServer({ server: httpServer, path: '/ws' });
    await new Promise<void>((resolve) => httpServer.listen(0, '127.0.0.1', resolve));
    const addr = httpServer.address() as AddressInfo;
    wsUrl = `ws://127.0.0.1:${addr.port}/ws`;
  });

  afterEach(async () => {
    await signaling.close();
    await new Promise<void>((resolve) => httpServer.close(() => resolve()));
  });

  it('synchronizes room roster, share status, selective watch handshake, concurrent viewers, and abrupt disconnect teardown', async () => {
    const peerA = await TestPeer.connect(wsUrl);
    const peerB = await TestPeer.connect(wsUrl);
    const peerC = await TestPeer.connect(wsUrl);

    try {
      // 1. Alice joins room
      peerA.send({ type: 'join-room', payload: { roomId: 'room-42', userName: 'Alice' } });
      const stateA1 = await peerA.nextMessage('room-state');
      const aliceId = stateA1.payload.selfId!;
      assert.ok(aliceId);
      assert.equal(stateA1.payload.users.length, 1);

      // 2. Bob joins same room; both Alice and Bob receive updated roster
      peerB.send({ type: 'join-room', payload: { roomId: 'room-42', userName: 'Bob' } });
      const [stateB1, stateA2] = await Promise.all([
        peerB.nextMessage('room-state'),
        peerA.nextMessage('room-state'),
      ]);
      const bobId = stateB1.payload.selfId!;
      assert.equal(stateA2.payload.users.length, 2);

      // 3. Alice starts sharing; Bob receives share-status (LIVE), no WebRTC offer is initiated while Bob is idle
      peerA.send({ type: 'share-status', payload: { userId: aliceId, isSharing: true } });
      const shareStatusB = await peerB.nextMessage('share-status');
      assert.deepEqual(shareStatusB.payload, { userId: aliceId, isSharing: true });
      await peerB.nextMessage('room-state');
      assert.equal(
        peerB.queue.some((m) => m.type === 'webrtc-offer'),
        false,
        'Idle viewer must not receive any WebRTC offer before clicking Watch',
      );

      // 4. Bob sends watch-request -> Alice receives watch-request -> SDP Offer/Answer + ICE relay
      peerB.send({
        type: 'watch-request',
        payload: { targetBroadcasterId: aliceId, viewerId: bobId },
      });
      const watchReqA = await peerA.nextMessage('watch-request');
      assert.deepEqual(watchReqA.payload, { targetBroadcasterId: aliceId, viewerId: bobId });

      peerA.send({
        type: 'webrtc-offer',
        payload: { targetId: bobId, senderId: aliceId, sdp: { type: 'offer', sdp: 'v=0-mock-offer' } },
      });
      const offerB = await peerB.nextMessage('webrtc-offer');
      assert.equal(offerB.payload.senderId, aliceId);
      assert.equal(offerB.payload.sdp.sdp, 'v=0-mock-offer');

      peerB.send({
        type: 'webrtc-answer',
        payload: { targetId: aliceId, senderId: bobId, sdp: { type: 'answer', sdp: 'v=0-mock-answer' } },
      });
      const answerA = await peerA.nextMessage('webrtc-answer');
      assert.equal(answerA.payload.senderId, bobId);

      peerA.send({
        type: 'ice-candidate',
        payload: {
          targetId: bobId,
          senderId: aliceId,
          candidate: { candidate: 'candidate:1 1 UDP 2122252543 127.0.0.1 50000 typ host' },
          senderRole: 'broadcaster',
        },
      });
      const iceB = await peerB.nextMessage('ice-candidate');
      assert.equal(iceB.payload.senderRole, 'broadcaster');

      // 5. Charlie joins and concurrently watches Alice
      peerC.send({ type: 'join-room', payload: { roomId: 'room-42', userName: 'Charlie' } });
      const stateC1 = await peerC.nextMessage('room-state');
      const charlieId = stateC1.payload.selfId!;
      peerC.send({
        type: 'watch-request',
        payload: { targetBroadcasterId: aliceId, viewerId: charlieId },
      });
      const watchReqC = await peerA.nextMessage('watch-request');
      assert.equal(watchReqC.payload.viewerId, charlieId);

      // 6. Bob abruptly closes his tab/socket -> Alice immediately receives stop-watching for Bob
      await peerB.close();
      const stopWatchA = await peerA.nextMessage('stop-watching');
      assert.deepEqual(stopWatchA.payload, {
        targetBroadcasterId: aliceId,
        viewerId: bobId,
      });

      // Charlie explicitly clicks Stop Watching -> Alice receives stop-watching for Charlie
      peerC.send({
        type: 'stop-watching',
        payload: { targetBroadcasterId: aliceId, viewerId: charlieId },
      });
      const stopWatchC = await peerA.nextMessage('stop-watching');
      assert.deepEqual(stopWatchC.payload, {
        targetBroadcasterId: aliceId,
        viewerId: charlieId,
      });

      // 7. Remaining peers disconnect -> room is purged from memory (NFR-2.2)
      await peerA.close();
      await peerC.close();
      await new Promise((r) => setTimeout(r, 30));
      assert.deepEqual(signaling.roomManager.getStats(), { rooms: 0, participants: 0 });
    } finally {
      await Promise.all([peerA.close(), peerB.close(), peerC.close()]);
    }
  });
});

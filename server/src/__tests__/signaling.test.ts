import assert from 'node:assert/strict';
import { createHmac } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { describe, it, beforeEach, afterEach } from 'node:test';
import { WebSocket } from 'ws';
import {
  parseClientMessage,
  parseServerMessage,
  serializeMessage,
  type ClientToServerMessage,
  type ServerToClientMessage,
} from '@ribbitlive/shared';
import { createIceServerProvider } from '../iceConfig.js';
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

  static connect(url: string, headers?: Record<string, string>): Promise<TestPeer> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(url, headers ? { headers } : undefined);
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

  it('keeps room ownership tied to the original creator token and supports kick, ban, and unban', () => {
    const rm = new RoomManager();
    const join1 = rm.tryJoinRoom('mod-room', 'u1', 'Alice', {
      clientToken: 'tok-alice',
      ip: '203.0.113.10',
    });
    assert.equal(join1.ok, true);
    if (!join1.ok) return;
    assert.equal(join1.snapshot.ownerId, 'u1');
    assert.equal(join1.snapshot.users[0]?.isOwner, true);

    const join2 = rm.tryJoinRoom('mod-room', 'u2', 'Bob', {
      clientToken: 'tok-bob',
      ip: '198.51.100.22',
    });
    assert.equal(join2.ok, true);

    // Non-owner cannot kick or ban
    assert.deepEqual(rm.kickParticipant('u2', 'u1'), { ok: false, reason: 'not-owner' });
    assert.deepEqual(rm.banParticipant('u2', 'u1'), { ok: false, reason: 'not-owner' });

    // Owner leaves while Bob stays -> no owner while creator is away
    const aliceLeave = rm.leaveRoom('u1');
    assert.equal(aliceLeave?.ownerId, null);
    assert.equal(aliceLeave?.remainingUsers[0]?.isOwner, false);

    // Creator reconnects with same clientToken -> ownership is restored
    const aliceRejoin = rm.tryJoinRoom('mod-room', 'u1-new', 'Alice', {
      clientToken: 'tok-alice',
      ip: '203.0.113.10',
    });
    assert.equal(aliceRejoin.ok, true);
    if (!aliceRejoin.ok) return;
    assert.equal(aliceRejoin.snapshot.ownerId, 'u1-new');

    // Ban Bob -> blocks both Bob's clientToken and Bob's IP
    const banRes = rm.banParticipant('u1-new', 'u2');
    assert.equal(banRes.ok, true);
    if (!banRes.ok) return;
    assert.equal(banRes.leaveResult.bannedUsers.length, 1);
    const banId = banRes.leaveResult.bannedUsers[0]!.banId;

    // Bob cannot rejoin with same token (even from a new IP)
    assert.deepEqual(
      rm.tryJoinRoom('mod-room', 'u2-retry1', 'Bob', {
        clientToken: 'tok-bob',
        ip: '198.51.100.99',
      }),
      { ok: false, reason: 'banned' },
    );

    // Bob cannot rejoin from same IP (even with a new token)
    assert.deepEqual(
      rm.tryJoinRoom('mod-room', 'u2-retry2', 'BobIncognito', {
        clientToken: 'tok-bob-incognito',
        ip: '198.51.100.22',
      }),
      { ok: false, reason: 'banned' },
    );

    // Owner unbans Bob -> Bob can rejoin
    const unbanRes = rm.unbanParticipant('u1-new', banId);
    assert.equal(unbanRes.ok, true);
    const bobRejoin = rm.tryJoinRoom('mod-room', 'u2-retry3', 'Bob', {
      clientToken: 'tok-bob',
      ip: '198.51.100.22',
    });
    assert.equal(bobRejoin.ok, true);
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

  it('enforces room owner kick, ban (by token and CF-Connecting-IP), and unban over WebSocket', async () => {
    const owner = await TestPeer.connect(wsUrl, { 'cf-connecting-ip': '203.0.113.1' });
    const guest = await TestPeer.connect(wsUrl, { 'cf-connecting-ip': '198.51.100.50' });
    const bannedRetryToken = await TestPeer.connect(wsUrl, { 'cf-connecting-ip': '198.51.100.99' });
    const bannedRetryIp = await TestPeer.connect(wsUrl, { 'cf-connecting-ip': '198.51.100.50' });

    try {
      owner.send({
        type: 'join-room',
        payload: { roomId: 'vip', userName: 'Host', clientToken: 'tok-host' },
      });
      const hostState1 = await owner.nextMessage('room-state');
      const hostId = hostState1.payload.selfId!;
      assert.equal(hostState1.payload.ownerId, hostId);

      guest.send({
        type: 'join-room',
        payload: { roomId: 'vip', userName: 'Guest', clientToken: 'tok-guest' },
      });
      const [guestState1] = await Promise.all([
        guest.nextMessage('room-state'),
        owner.nextMessage('room-state'),
      ]);
      const guestId = guestState1.payload.selfId!;

      // Kick guest -> guest receives room-moderated (kicked), but can rejoin
      owner.send({ type: 'kick-user', payload: { targetUserId: guestId } });
      const [kickNotice] = await Promise.all([
        guest.nextMessage('room-moderated'),
        owner.nextMessage('room-state'),
      ]);
      assert.equal(kickNotice.payload.action, 'kicked');

      // Guest rejoins after kick -> allowed
      guest.send({
        type: 'join-room',
        payload: { roomId: 'vip', userName: 'Guest', clientToken: 'tok-guest' },
      });
      const [guestState2] = await Promise.all([
        guest.nextMessage('room-state'),
        owner.nextMessage('room-state'),
      ]);
      const guestId2 = guestState2.payload.selfId!;

      // Owner bans guest -> guest receives room-moderated (banned), owner receives bannedUsers list
      owner.send({ type: 'ban-user', payload: { targetUserId: guestId2 } });
      const [banNotice, hostStateAfterBan] = await Promise.all([
        guest.nextMessage('room-moderated'),
        owner.nextMessage('room-state'),
      ]);
      assert.equal(banNotice.payload.action, 'banned');
      assert.equal(hostStateAfterBan.payload.bannedUsers?.length, 1);
      const banId = hostStateAfterBan.payload.bannedUsers![0]!.banId;

      // Retry with same clientToken on different IP -> rejected with room-moderated (banned)
      bannedRetryToken.send({
        type: 'join-room',
        payload: { roomId: 'vip', userName: 'GuestAltIp', clientToken: 'tok-guest' },
      });
      const rejectByToken = await bannedRetryToken.nextMessage('room-moderated');
      assert.equal(rejectByToken.payload.action, 'banned');

      // Retry with new clientToken on same IP -> rejected with room-moderated (banned)
      bannedRetryIp.send({
        type: 'join-room',
        payload: { roomId: 'vip', userName: 'GuestIncognito', clientToken: 'tok-new' },
      });
      const rejectByIp = await bannedRetryIp.nextMessage('room-moderated');
      assert.equal(rejectByIp.payload.action, 'banned');

      // Owner unbans guest -> guest can join again
      owner.send({ type: 'unban-user', payload: { banId } });
      const hostStateAfterUnban = await owner.nextMessage('room-state');
      assert.equal(hostStateAfterUnban.payload.bannedUsers?.length, 0);

      bannedRetryIp.send({
        type: 'join-room',
        payload: { roomId: 'vip', userName: 'GuestUnbanned', clientToken: 'tok-guest' },
      });
      const rejoinedState = await bannedRetryIp.nextMessage('room-state');
      assert.equal(rejoinedState.payload.users.length, 2);
    } finally {
      await Promise.all([
        owner.close(),
        guest.close(),
        bannedRetryToken.close(),
        bannedRetryIp.close(),
      ]);
    }
  });

  it('validates and forwards viewer-constraints only to the actively watched broadcaster', async () => {
    // Parser validation and clamping checks
    assert.equal(
      parseClientMessage(JSON.stringify({ type: 'viewer-constraints', payload: { targetBroadcasterId: 'b1' } })),
      null,
    );
    const clamped = parseClientMessage(
      JSON.stringify({
        type: 'viewer-constraints',
        payload: { targetBroadcasterId: 'b1', visible: true, maxWidth: 16, maxHeight: 99999 },
      }),
    );
    assert.deepEqual(clamped, {
      type: 'viewer-constraints',
      payload: {
        targetBroadcasterId: 'b1',
        viewerId: '',
        visible: true,
        maxWidth: 64,
        maxHeight: 4320,
      },
    });

    const broadcaster = await TestPeer.connect(wsUrl);
    const viewer = await TestPeer.connect(wsUrl);
    const bystander = await TestPeer.connect(wsUrl);

    try {
      broadcaster.send({ type: 'join-room', payload: { roomId: 'vc-room', userName: 'Alice' } });
      const bState = await broadcaster.nextMessage('room-state');
      const broadcasterId = bState.payload.selfId!;

      viewer.send({ type: 'join-room', payload: { roomId: 'vc-room', userName: 'Bob' } });
      const [vState] = await Promise.all([
        viewer.nextMessage('room-state'),
        broadcaster.nextMessage('room-state'),
      ]);
      const viewerId = vState.payload.selfId!;

      bystander.send({ type: 'join-room', payload: { roomId: 'vc-room', userName: 'Carol' } });
      await Promise.all([
        bystander.nextMessage('room-state'),
        broadcaster.nextMessage('room-state'),
        viewer.nextMessage('room-state'),
      ]);

      broadcaster.send({ type: 'share-status', payload: { userId: broadcasterId, isSharing: true } });
      await Promise.all([
        viewer.nextMessage('share-status'),
        viewer.nextMessage('room-state'),
      ]);

      // Bystander who is NOT watching sends viewer-constraints -> must be ignored
      bystander.send({
        type: 'viewer-constraints',
        payload: {
          targetBroadcasterId: broadcasterId,
          viewerId: 'spoofed-id',
          visible: false,
        },
      });

      // Viewer starts watching and sends constraints with spoofed viewerId -> server overwrites viewerId
      viewer.send({
        type: 'watch-request',
        payload: { targetBroadcasterId: broadcasterId, viewerId },
      });
      await broadcaster.nextMessage('watch-request');

      viewer.send({
        type: 'viewer-constraints',
        payload: {
          targetBroadcasterId: broadcasterId,
          viewerId: 'spoofed-id',
          visible: true,
          maxWidth: 960,
          maxHeight: 540,
        },
      });

      const forwarded = await broadcaster.nextMessage('viewer-constraints');
      assert.deepEqual(forwarded.payload, {
        targetBroadcasterId: broadcasterId,
        viewerId,
        visible: true,
        maxWidth: 960,
        maxHeight: 540,
      });

      // Viewer hides tab -> visible: false forwarded cleanly
      viewer.send({
        type: 'viewer-constraints',
        payload: {
          targetBroadcasterId: broadcasterId,
          viewerId,
          visible: false,
        },
      });
      const hiddenMsg = await broadcaster.nextMessage('viewer-constraints');
      assert.deepEqual(hiddenMsg.payload, {
        targetBroadcasterId: broadcasterId,
        viewerId,
        visible: false,
      });
    } finally {
      await Promise.all([broadcaster.close(), viewer.close(), bystander.close()]);
    }
  });
});

describe('IceServerProvider & dynamic TURN delivery', () => {
  it('generates valid coturn HMAC-SHA1 credentials when TURN_HOST and TURN_SECRET are configured', () => {
    const provider = createIceServerProvider({
      TURN_HOST: 'turn.example.com',
      TURN_PORT: '3478',
      TURN_SECRET: 'super-secret-key',
      TURN_TTL_SECONDS: '3600',
    });

    assert.equal(provider.turnEnabled, true);
    assert.equal(provider.turnMode, 'hmac');
    assert.deepEqual(provider.turnUrls, [
      'turn:turn.example.com:3478?transport=udp',
      'turn:turn.example.com:3478?transport=tcp',
    ]);

    const servers = provider.getIceServers('client-123', 1_700_000_000);
    const turnEntry = servers.find((s) => Array.isArray(s.urls) && s.urls[0]?.startsWith('turn:'));
    assert.ok(turnEntry, 'Expected TURN server entry');
    assert.equal(turnEntry.username, '1700003600:client-123');
    const expectedCred = createHmac('sha1', 'super-secret-key')
      .update('1700003600:client-123')
      .digest('base64');
    assert.equal(turnEntry.credential, expectedCred);
    assert.equal(servers[0]?.urls, 'stun:turn.example.com:3478');
  });

  it('delivers dynamic iceServers in room-state only to the joining peer', async () => {
    const httpServer = createServer();
    const provider = createIceServerProvider({
      TURN_HOST: 'turn.example.com',
      TURN_SECRET: 'test-secret',
    });
    const signaling = createSignalingServer({
      server: httpServer,
      path: '/ws',
      getIceServers: (id) => provider.getIceServers(id),
    });
    await new Promise<void>((resolve) => httpServer.listen(0, '127.0.0.1', resolve));
    const addr = httpServer.address() as AddressInfo;
    const url = `ws://127.0.0.1:${addr.port}/ws`;

    const peerA = await TestPeer.connect(url);
    const peerB = await TestPeer.connect(url);

    try {
      peerA.send({ type: 'join-room', payload: { roomId: 'turn-room', userName: 'Alice' } });
      const stateA1 = await peerA.nextMessage('room-state');
      assert.ok(stateA1.payload.iceServers && stateA1.payload.iceServers.length >= 2);
      const turnA = stateA1.payload.iceServers.find((s) => typeof s.credential === 'string');
      assert.ok(turnA?.username?.includes(':'));

      peerB.send({ type: 'join-room', payload: { roomId: 'turn-room', userName: 'Bob' } });
      const [stateB1, stateA2] = await Promise.all([
        peerB.nextMessage('room-state'),
        peerA.nextMessage('room-state'),
      ]);

      assert.ok(stateB1.payload.iceServers && stateB1.payload.iceServers.length >= 2);
      assert.equal(stateA2.payload.iceServers, undefined);
    } finally {
      await Promise.all([peerA.close(), peerB.close()]);
      await signaling.close();
      await new Promise<void>((resolve) => httpServer.close(() => resolve()));
    }
  });
});

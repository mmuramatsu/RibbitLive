#!/usr/bin/env node
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { chromium } from 'playwright';

const ROOT = process.cwd();
const OUT_DIR = resolve(ROOT, 'docs/media');
const SERVER_ENTRY = resolve(ROOT, 'server/dist/index.js');
const PORT = 3456;
const HOST = '127.0.0.1';
const BASE_URL = `http://${HOST}:${PORT}`;
const ROOM_ID = 'demo-room';
const VIEWPORT = { width: 1280, height: 720 };

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function formatBytes(bytes) {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
}

function runCommand(cmd, args) {
  return new Promise((resolvePromise, reject) => {
    const child = spawn(cmd, args, { stdio: 'inherit' });
    child.on('error', reject);
    child.on('close', (code) => {
      if (code === 0) resolvePromise();
      else reject(new Error(`${cmd} exited with code ${code}`));
    });
  });
}

async function waitForServer(url, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${url}/health`);
      if (res.ok) return;
    } catch {
      // Server not ready yet
    }
    await sleep(200);
  }
  throw new Error(`Timed out waiting for signaling server at ${url}`);
}

/**
 * Injected into every page to keep UI consistently in English.
 */
function initEnglishLocale() {
  try {
    window.localStorage.setItem('ribbitlive.language', 'en');
  } catch {
    // Ignore storage errors
  }
}

/**
 * Injected into the recorded viewer context to draw a visible mouse pointer
 * and subtle emerald click ripple so viewers can follow every action.
 */
function initDemoCursor() {
  const style = document.createElement('style');
  style.textContent = `
    #__demo-cursor {
      position: fixed;
      top: 0;
      left: 0;
      width: 24px;
      height: 24px;
      pointer-events: none;
      z-index: 2147483647;
      transform: translate(-100px, -100px);
      transform-origin: 4px 3px;
      filter: drop-shadow(0 2px 4px rgba(0, 0, 0, 0.55));
      transition: opacity 0.12s ease;
    }
    #__demo-cursor.pressed svg {
      transform: scale(0.86);
      transform-origin: 4px 3px;
    }
    .__demo-ripple {
      position: fixed;
      width: 14px;
      height: 14px;
      margin-left: -7px;
      margin-top: -7px;
      border-radius: 999px;
      border: 2.5px solid #14ce69;
      background: rgba(20, 206, 105, 0.22);
      pointer-events: none;
      z-index: 2147483646;
      animation: __demo-ripple-anim 380ms ease-out forwards;
    }
    @keyframes __demo-ripple-anim {
      0% { transform: scale(0.6); opacity: 0.95; }
      100% { transform: scale(3.0); opacity: 0; }
    }
  `;

  let cursorEl = null;
  let visible = true;
  let lastX = -100;
  let lastY = -100;

  const updatePos = () => {
    if (!cursorEl) return;
    cursorEl.style.transform = `translate(${lastX - 3}px, ${lastY - 2}px)`;
  };

  const mount = () => {
    if (document.getElementById('__demo-cursor')) return;
    document.head?.appendChild(style);
    cursorEl = document.createElement('div');
    cursorEl.id = '__demo-cursor';
    cursorEl.style.opacity = visible ? '0' : '0';
    cursorEl.innerHTML = `
      <svg width="24" height="24" viewBox="0 0 24 24" fill="none" xmlns="http://www.w3.org/2000/svg">
        <path d="M4.5 2.5L19.5 11.2L12.1 12.9L9.4 20.1L4.5 2.5Z" fill="#f8fafc" stroke="#0d0f12" stroke-width="1.8" stroke-linejoin="round"/>
      </svg>
    `;
    (document.body || document.documentElement).appendChild(cursorEl);
    updatePos();
  };

  window.__setDemoCursorVisible = (nextVisible) => {
    visible = Boolean(nextVisible);
    if (cursorEl) {
      cursorEl.style.display = visible ? 'block' : 'none';
      cursorEl.style.opacity = visible && lastX >= 0 ? '1' : '0';
    }
  };

  window.addEventListener(
    'mousemove',
    (e) => {
      lastX = e.clientX;
      lastY = e.clientY;
      if (!cursorEl) mount();
      if (cursorEl) {
        cursorEl.style.opacity = visible ? '1' : '0';
        updatePos();
      }
    },
    { passive: true },
  );

  window.addEventListener(
    'mousedown',
    (e) => {
      lastX = e.clientX;
      lastY = e.clientY;
      if (!cursorEl) mount();
      updatePos();
      cursorEl?.classList.add('pressed');
      if (!visible) return;
      const ripple = document.createElement('div');
      ripple.className = '__demo-ripple';
      ripple.style.left = `${e.clientX}px`;
      ripple.style.top = `${e.clientY}px`;
      (document.body || document.documentElement).appendChild(ripple);
      window.setTimeout(() => ripple.remove(), 420);
    },
    { passive: true },
  );

  window.addEventListener(
    'mouseup',
    () => {
      cursorEl?.classList.remove('pressed');
    },
    { passive: true },
  );

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', mount, { once: true });
  } else {
    mount();
  }
}

async function smoothMoveTo(page, x, y, steps = 22) {
  await page.mouse.move(x, y, { steps });
}

async function moveAndClick(page, selector, { pauseBefore = 180, pauseAfter = 220, steps = 22 } = {}) {
  const loc = page.locator(selector).first();
  await loc.waitFor({ state: 'visible', timeout: 10000 });
  const box = await loc.boundingBox();
  if (!box) {
    throw new Error(`Could not get boundingBox for selector: ${selector}`);
  }
  const targetX = box.x + box.width / 2;
  const targetY = box.y + box.height / 2;
  await smoothMoveTo(page, targetX, targetY, steps);
  if (pauseBefore > 0) await sleep(pauseBefore);
  await page.mouse.click(targetX, targetY);
  if (pauseAfter > 0) await sleep(pauseAfter);
}

/**
 * Injected into the broadcaster context so getDisplayMedia() produces a crisp,
 * animated 1280x720@30fps canvas stream (code editor + live telemetry dashboard)
 * plus a near-silent stereo Web Audio track so real WebRTC video+audio negotiation
 * and getStats() bitrate/FPS/RTT readouts work end-to-end.
 */
function initMockDisplayMedia() {
  const codeLines = [
    ['import', ' { createPeerConnection } ', 'from', " './webrtc';"],
    [''],
    ['export function', ' shareToViewer(viewerId: ', 'string', ') {'],
    ['  const', ' pc = createPeerConnection({ iceServers });'],
    ['  for', ' (', 'const', ' track ', 'of', ' localStream.getTracks()) {'],
    ['    pc.addTrack(track, localStream);'],
    ['  }'],
    [''],
    ['  pc.onicecandidate = ({ candidate }) => {'],
    ['    if', ' (candidate) signal.send({ type: ', "'ice'", ', viewerId, candidate });'],
    ['  };'],
    [''],
    ['  return', ' pc.createOffer().then((sdp) => {'],
    ['    pc.setLocalDescription(sdp);'],
    ['    signal.send({ type: ', "'offer'", ', viewerId, sdp });'],
    ['  });'],
    ['}'],
  ];

  const colorForToken = (tok) => {
    if (['import', 'from', 'export function', 'const', 'for', 'of', 'if', 'return'].includes(tok)) {
      return '#12dead';
    }
    if (['string'].includes(tok)) return '#86fba0';
    if (tok.trim().startsWith("'") && tok.trim().endsWith("'")) return '#f59e0b';
    return '#e5ece8';
  };

  navigator.mediaDevices.getDisplayMedia = async () => {
    const canvas = document.createElement('canvas');
    canvas.width = 1280;
    canvas.height = 720;
    const ctx = canvas.getContext('2d');

    const startTime = performance.now();

    const draw = () => {
      const t = (performance.now() - startTime) / 1000;

      // Background
      ctx.fillStyle = '#0d0f12';
      ctx.fillRect(0, 0, 1280, 720);

      // Subtle grid accent
      ctx.strokeStyle = 'rgba(20, 206, 105, 0.045)';
      ctx.lineWidth = 1;
      for (let x = 0; x < 1280; x += 64) {
        ctx.beginPath();
        ctx.moveTo(x, 0);
        ctx.lineTo(x, 720);
        ctx.stroke();
      }
      for (let y = 0; y < 720; y += 64) {
        ctx.beginPath();
        ctx.moveTo(0, y);
        ctx.lineTo(1280, y);
        ctx.stroke();
      }

      // Top window chrome bar
      ctx.fillStyle = '#15171c';
      ctx.fillRect(0, 0, 1280, 48);
      ctx.fillStyle = '#272a33';
      ctx.fillRect(0, 47, 1280, 1);

      // Window dots
      ['#ef4444', '#f59e0b', '#14ce69'].forEach((c, i) => {
        ctx.fillStyle = c;
        ctx.beginPath();
        ctx.arc(28 + i * 20, 24, 6, 0, Math.PI * 2);
        ctx.fill();
      });

      ctx.fillStyle = '#a1b0a8';
      ctx.font = '600 14px "Segoe UI", system-ui, sans-serif';
      ctx.fillText('ribbit-live — mesh-engine.ts  •  Live Session', 100, 29);

      // Clock on right
      const secs = Math.floor(t);
      const mm = String(Math.floor(secs / 60)).padStart(2, '0');
      const ss = String(secs % 60).padStart(2, '0');
      ctx.fillStyle = '#46e96a';
      ctx.font = '600 13px "Cascadia Code", Consolas, monospace';
      ctx.fillText(`● LIVE  ${mm}:${ss}`, 1140, 29);

      // Left panel: Code Editor
      const edX = 36;
      const edY = 78;
      const edW = 736;
      const edH = 524;
      ctx.fillStyle = '#15171c';
      ctx.beginPath();
      ctx.roundRect(edX, edY, edW, edH, 12);
      ctx.fill();
      ctx.strokeStyle = '#353a46';
      ctx.lineWidth = 1;
      ctx.stroke();

      // Editor tab bar
      ctx.fillStyle = '#1e2027';
      ctx.beginPath();
      ctx.roundRect(edX, edY, edW, 40, [12, 12, 0, 0]);
      ctx.fill();
      ctx.fillStyle = '#14ce69';
      ctx.fillRect(edX + 18, edY + 37, 134, 3);
      ctx.fillStyle = '#f2f7f4';
      ctx.font = '600 13px "Segoe UI", system-ui, sans-serif';
      ctx.fillText('mesh-engine.ts', edX + 34, edY + 25);
      ctx.fillStyle = '#6f7e77';
      ctx.fillText('signaling.ts', edX + 190, edY + 25);
      ctx.fillText('stats.ts', edX + 302, edY + 25);

      // Highlighted active line moving slowly
      const activeLine = Math.floor(t * 0.8) % codeLines.length;
      const lineStartY = edY + 76;
      const lineH = 26;
      ctx.fillStyle = 'rgba(20, 206, 105, 0.08)';
      ctx.fillRect(edX + 2, lineStartY + activeLine * lineH - 18, edW - 4, lineH);

      // Code lines
      ctx.font = '14px "Cascadia Code", "Fira Code", Consolas, monospace';
      codeLines.forEach((tokens, idx) => {
        const y = lineStartY + idx * lineH;
        ctx.fillStyle = idx === activeLine ? '#46e96a' : '#4f5c56';
        ctx.fillText(String(idx + 1).padStart(2, ' '), edX + 18, y);

        let x = edX + 56;
        for (const tok of tokens) {
          ctx.fillStyle = colorForToken(tok);
          ctx.fillText(tok, x, y);
          x += ctx.measureText(tok).width;
        }
        // Blinking caret at end of active line
        if (idx === activeLine && Math.sin(t * 8) > 0) {
          ctx.fillStyle = '#46e96a';
          ctx.fillRect(x + 2, y - 14, 2, 18);
        }
      });

      // Right panel: Live Telemetry
      const sideX = 798;
      const sideY = 78;
      const sideW = 446;
      const sideH = 524;
      ctx.fillStyle = '#15171c';
      ctx.beginPath();
      ctx.roundRect(sideX, sideY, sideW, sideH, 12);
      ctx.fill();
      ctx.strokeStyle = '#353a46';
      ctx.stroke();

      ctx.fillStyle = '#f2f7f4';
      ctx.font = '600 15px "Segoe UI", system-ui, sans-serif';
      ctx.fillText('P2P Selective Mesh Telemetry', sideX + 22, sideY + 34);
      ctx.fillStyle = '#a1b0a8';
      ctx.font = '12px "Segoe UI", system-ui, sans-serif';
      ctx.fillText('Direct WebRTC connection • Zero relay overhead', sideX + 22, sideY + 54);

      // Animated waveform graph
      const gX = sideX + 22;
      const gY = sideY + 80;
      const gW = sideW - 44;
      const gH = 160;
      ctx.fillStyle = '#0d0f12';
      ctx.beginPath();
      ctx.roundRect(gX, gY, gW, gH, 8);
      ctx.fill();
      ctx.strokeStyle = '#272a33';
      ctx.stroke();

      // Grid lines
      ctx.strokeStyle = 'rgba(255,255,255,0.05)';
      for (let i = 1; i < 4; i++) {
        const gy = gY + (gH / 4) * i;
        ctx.beginPath();
        ctx.moveTo(gX, gy);
        ctx.lineTo(gX + gW, gy);
        ctx.stroke();
      }

      // Signal curve (emerald)
      ctx.beginPath();
      ctx.strokeStyle = '#14ce69';
      ctx.lineWidth = 2.5;
      for (let i = 0; i <= gW; i += 4) {
        const phase = t * 2.4 + i * 0.032;
        const val =
          Math.sin(phase) * 24 +
          Math.sin(phase * 2.1 + 1.3) * 10 +
          Math.cos(phase * 0.5) * 12;
        const py = gY + gH * 0.52 - val;
        if (i === 0) ctx.moveTo(gX + i, py);
        else ctx.lineTo(gX + i, py);
      }
      ctx.stroke();

      // Fill under curve
      ctx.lineTo(gX + gW, gY + gH);
      ctx.lineTo(gX, gY + gH);
      ctx.closePath();
      const grad = ctx.createLinearGradient(0, gY, 0, gY + gH);
      grad.addColorStop(0, 'rgba(20, 206, 105, 0.25)');
      grad.addColorStop(1, 'rgba(20, 206, 105, 0.0)');
      ctx.fillStyle = grad;
      ctx.fill();

      // Secondary curve (teal)
      ctx.beginPath();
      ctx.strokeStyle = '#12dead';
      ctx.lineWidth = 1.8;
      for (let i = 0; i <= gW; i += 4) {
        const phase = t * 1.9 + i * 0.025 + 1.7;
        const py = gY + gH * 0.65 - (Math.sin(phase) * 14 + Math.cos(phase * 1.7) * 7);
        if (i === 0) ctx.moveTo(gX + i, py);
        else ctx.lineTo(gX + i, py);
      }
      ctx.stroke();

      // Metric cards
      const metrics = [
        { label: 'TARGET BITRATE', value: `${(4.2 + Math.sin(t * 0.9) * 0.3).toFixed(1)} Mbps`, color: '#46e96a' },
        { label: 'AUDIO STREAM', value: '48 kHz Stereo', color: '#12dead' },
        { label: 'FRAME RATE', value: '30 fps', color: '#f2f7f4' },
        { label: 'MESH TOPOLOGY', value: '1:1 Direct P2P', color: '#14ce69' },
      ];
      metrics.forEach((m, i) => {
        const col = i % 2;
        const row = Math.floor(i / 2);
        const mx = gX + col * (gW / 2 + 8);
        const my = gY + gH + 22 + row * 82;
        const mw = gW / 2 - 8;
        const mh = 68;
        ctx.fillStyle = '#1e2027';
        ctx.beginPath();
        ctx.roundRect(mx, my, mw, mh, 8);
        ctx.fill();
        ctx.strokeStyle = '#353a46';
        ctx.lineWidth = 1;
        ctx.stroke();

        ctx.fillStyle = '#6f7e77';
        ctx.font = '600 10px "Segoe UI", system-ui, sans-serif';
        ctx.fillText(m.label, mx + 14, my + 24);
        ctx.fillStyle = m.color;
        ctx.font = '700 17px "Segoe UI", system-ui, sans-serif';
        ctx.fillText(m.value, mx + 14, my + 49);
      });

      // Active viewer bar at bottom of right panel
      const barY = sideY + sideH - 72;
      ctx.fillStyle = '#1e2027';
      ctx.beginPath();
      ctx.roundRect(gX, barY, gW, 50, 8);
      ctx.fill();
      ctx.fillStyle = '#a1b0a8';
      ctx.font = '12px "Segoe UI", system-ui, sans-serif';
      ctx.fillText('Frame sync progress', gX + 14, barY + 20);
      ctx.fillStyle = '#272a33';
      ctx.beginPath();
      ctx.roundRect(gX + 14, barY + 30, gW - 28, 8, 4);
      ctx.fill();
      const prog = ((t * 0.22) % 1);
      ctx.fillStyle = '#14ce69';
      ctx.beginPath();
      ctx.roundRect(gX + 14, barY + 30, (gW - 28) * Math.max(0.08, prog), 8, 4);
      ctx.fill();

      // Bottom status bar (keep clean above viewer stage-controls overlay)
      ctx.fillStyle = '#15171c';
      ctx.beginPath();
      ctx.roundRect(36, 618, 1208, 34, 8);
      ctx.fill();
      ctx.strokeStyle = '#272a33';
      ctx.stroke();
      ctx.fillStyle = '#6f7e77';
      ctx.font = '12px "Segoe UI", system-ui, sans-serif';
      ctx.fillText('Source: ribbit-live-demo (1280×720)  •  Shared by Alice', 54, 639);
      ctx.fillStyle = '#14ce69';
      ctx.fillText('VP8 / Opus  •  Selective Mesh Active', 1020, 639);
    };

    draw();
    const timer = window.setInterval(draw, 1000 / 30);

    const stream = canvas.captureStream(30);
    const videoTrack = stream.getVideoTracks()[0];
    if (videoTrack) {
      const origStop = videoTrack.stop.bind(videoTrack);
      videoTrack.stop = () => {
        window.clearInterval(timer);
        origStop();
      };
    }

    // Add a near-silent stereo audio track so audio bitrate / controls show up live
    try {
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      if (AudioCtx) {
        const audioCtx = new AudioCtx();
        audioCtx.resume().catch(() => {});
        const osc = audioCtx.createOscillator();
        osc.type = 'sine';
        osc.frequency.value = 220;
        const gain = audioCtx.createGain();
        gain.gain.value = 0.0005;
        const dest = audioCtx.createMediaStreamDestination();
        osc.connect(gain);
        gain.connect(dest);
        osc.start();
        const audioTrack = dest.stream.getAudioTracks()[0];
        if (audioTrack) {
          stream.addTrack(audioTrack);
        }
      }
    } catch {
      // Fallback to video-only if AudioContext is unavailable
    }

    return stream;
  };
}

async function joinRoom(page, userName, roomId) {
  await page.goto(BASE_URL, { waitUntil: 'networkidle' });
  await page.fill('#display-name', userName);
  await page.fill('#room-id', roomId);
  await page.click('button[type="submit"]');
  await page.waitForSelector('.room-layout', { timeout: 10000 });
}

async function main() {
  if (!existsSync(SERVER_ENTRY)) {
    throw new Error(`Built server not found at ${SERVER_ENTRY}. Run "npm run build" first.`);
  }

  mkdirSync(OUT_DIR, { recursive: true });
  const tmpVideoDir = join(tmpdir(), `ribbitlive-capture-${Date.now()}`);
  mkdirSync(tmpVideoDir, { recursive: true });

  console.log('Starting signaling & static server...');
  const server = spawn(process.execPath, [SERVER_ENTRY], {
    env: {
      ...process.env,
      PORT: String(PORT),
      HOST,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  server.stderr.on('data', (chunk) => process.stderr.write(chunk));

  let browser;
  try {
    await waitForServer(BASE_URL);
    console.log(`Server ready at ${BASE_URL}`);

    browser = await chromium.launch({
      headless: true,
      args: [
        '--autoplay-policy=no-user-gesture-required',
        '--use-fake-ui-for-media-stream',
        '--disable-dev-shm-usage',
      ],
    });

    // 1. Capture Lobby screenshot
    const lobbyCtx = await browser.newContext({ viewport: VIEWPORT, locale: 'en-US' });
    await lobbyCtx.addInitScript(initEnglishLocale);
    const lobbyPage = await lobbyCtx.newPage();
    await lobbyPage.goto(BASE_URL, { waitUntil: 'networkidle' });
    await lobbyPage.fill('#display-name', 'Bob');
    await lobbyPage.fill('#room-id', ROOM_ID);
    await sleep(400);
    const lobbyPng = join(OUT_DIR, 'lobby.png');
    await lobbyPage.screenshot({ path: lobbyPng });
    await lobbyCtx.close();
    console.log(`Captured ${lobbyPng}`);

    // 2. Broadcaster (Alice) joins and starts sharing
    const aliceCtx = await browser.newContext({ viewport: VIEWPORT, locale: 'en-US' });
    await aliceCtx.addInitScript(initEnglishLocale);
    await aliceCtx.addInitScript(initMockDisplayMedia);
    const alicePage = await aliceCtx.newPage();
    await joinRoom(alicePage, 'Alice', ROOM_ID);
    await alicePage.click('.sidebar-actions button.btn-primary');
    await alicePage.waitForSelector('.sharing-active-box', { timeout: 10000 });
    console.log('Alice is broadcasting mock screen + audio');

    // 3. Third participant (Charlie) joins so roster looks realistic
    const charlieCtx = await browser.newContext({ viewport: VIEWPORT, locale: 'en-US' });
    await charlieCtx.addInitScript(initEnglishLocale);
    const charliePage = await charlieCtx.newPage();
    await joinRoom(charliePage, 'Charlie', ROOM_ID);
    console.log('Charlie joined the room');

    // 4. Viewer (Bob) recorded context
    const bobCtx = await browser.newContext({
      viewport: VIEWPORT,
      locale: 'en-US',
      recordVideo: { dir: tmpVideoDir, size: VIEWPORT },
    });
    await bobCtx.addInitScript(initEnglishLocale);
    await bobCtx.addInitScript(initDemoCursor);
    const bobPage = await bobCtx.newPage();
    const bobVideo = bobPage.video();

    // Scene 1: Lobby (~1s idle, then visibly move cursor and type slowly)
    await bobPage.goto(BASE_URL, { waitUntil: 'networkidle' });
    await bobPage.mouse.move(640, 360);
    await sleep(900);
    await moveAndClick(bobPage, '#display-name');
    await bobPage.locator('#display-name').pressSequentially('Bob', { delay: 140 });
    await sleep(450);
    await moveAndClick(bobPage, '#room-id');
    await bobPage.locator('#room-id').pressSequentially(ROOM_ID, { delay: 110 });
    await sleep(600);
    await moveAndClick(bobPage, 'button[type="submit"]', { pauseAfter: 100 });

    // Scene 2: Empty room showing Alice's LIVE badge (~1.4s)
    await bobPage.waitForSelector('.room-layout', { timeout: 10000 });
    await bobPage.waitForSelector('button.btn-watch', { timeout: 10000 });
    await sleep(1400);

    // Scene 3: Move cursor to Watch and click, then wait for live P2P video + real stats
    await moveAndClick(bobPage, 'button.btn-watch', { pauseAfter: 100 });
    try {
      await bobPage.waitForFunction(
        () => {
          const video = document.querySelector('.stage-video');
          const stats = document.querySelector('.stats-badge');
          if (!video || !stats) return false;
          const text = stats.textContent || '';
          return video.videoWidth > 0 && video.readyState >= 2 && text.includes('×') && text.includes('fps');
        },
        undefined,
        { timeout: 20000 },
      );
    } catch (waitErr) {
      const diag = await bobPage.evaluate(() => {
        const video = document.querySelector('.stage-video');
        const stats = document.querySelector('.stats-badge');
        const errToast = document.querySelector('.error-toast');
        return {
          hasVideo: Boolean(video),
          videoWidth: video?.videoWidth ?? null,
          videoHeight: video?.videoHeight ?? null,
          readyState: video?.readyState ?? null,
          statsText: stats?.textContent ?? null,
          errorToast: errToast?.textContent ?? null,
        };
      });
      console.error('Diagnostics when waiting for live P2P video failed:', diag);
      throw waitErr;
    }

    // Wait for bitrate/audio-bitrate stats ticks to populate
    await sleep(3000);

    // Temporarily hide cursor for clean static screenshot
    await bobPage.evaluate(() => window.__setDemoCursorVisible?.(false));
    const watchingPng = join(OUT_DIR, 'room-watching.png');
    await bobPage.screenshot({ path: watchingPng });
    await bobPage.evaluate(() => window.__setDemoCursorVisible?.(true));
    console.log(`Captured ${watchingPng}`);

    const broadcastingPng = join(OUT_DIR, 'room-broadcasting.png');
    await alicePage.screenshot({ path: broadcastingPng });
    console.log(`Captured ${broadcastingPng}`);

    // Let smooth playback continue ~2.5s
    await sleep(2500);

    // Scene 4: Move cursor slowly to Stop Watching and click (~1.5s)
    await moveAndClick(bobPage, '.stage-controls button.btn-danger', { steps: 55, pauseBefore: 350, pauseAfter: 100 });
    await bobPage.waitForSelector('.stage-empty', { timeout: 10000 });
    await sleep(1500);

    // Close Bob context to flush video file
    await bobCtx.close();
    const rawVideoPath = await bobVideo?.path();
    if (!rawVideoPath || !existsSync(rawVideoPath)) {
      throw new Error('Playwright failed to produce a recorded .webm video.');
    }

    await charlieCtx.close();
    await aliceCtx.close();
    await browser.close();
    browser = undefined;

    // 5. Convert recorded .webm to optimized MP4 and GIF with ffmpeg
    const mp4Path = join(OUT_DIR, 'demo.mp4');
    const gifPath = join(OUT_DIR, 'demo.gif');

    console.log('Encoding demo.mp4...');
    await runCommand('ffmpeg', [
      '-y',
      '-i', rawVideoPath,
      '-c:v', 'libx264',
      '-crf', '22',
      '-preset', 'medium',
      '-pix_fmt', 'yuv420p',
      '-movflags', '+faststart',
      '-an',
      mp4Path,
    ]);

    console.log('Encoding demo.gif...');
    await runCommand('ffmpeg', [
      '-y',
      '-i', rawVideoPath,
      '-vf', 'fps=15,scale=960:-1:flags=lanczos,split[s0][s1];[s0]palettegen=max_colors=128[p];[s1][p]paletteuse=dither=bayer',
      gifPath,
    ]);

    // Summary
    const outputs = [lobbyPng, watchingPng, broadcastingPng, mp4Path, gifPath];
    console.log('\nGenerated media files:');
    for (const file of outputs) {
      const size = statSync(file).size;
      console.log(`  ${file} (${formatBytes(size)})`);
    }
  } finally {
    if (browser) {
      await browser.close().catch(() => {});
    }
    server.kill();
    try {
      rmSync(tmpVideoDir, { recursive: true, force: true });
    } catch {
      // Ignore transient cleanup lock errors on Windows
    }
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});

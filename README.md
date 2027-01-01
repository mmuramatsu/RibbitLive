# Ribbit Live — Real-Time P2P Screen Sharing Web Application

A browser-based, peer-to-peer (P2P) screen sharing application built around **WebRTC selective mesh networking**. Users join ephemeral virtual rooms, broadcast their screen, application window, or browser tab with optional system/tab audio, and selectively watch active broadcasts on demand.

See [software_requirements_specification.md](./software_requirements_specification.md) for the complete specification.

<p align="center">
  <img src="./docs/media/demo.gif" alt="Ribbit Live Demo — joining a room, watching a live P2P WebRTC stream, and stopping playback" width="840" />
  <br />
  <em>Joining a room, selectively watching a live P2P WebRTC stream with real-time stats, and stopping playback.</em>
</p>

## Architecture

This repository is organized as an npm workspaces monorepo:

- **`packages/shared`** (`@ribbitlive/shared`) — Shared TypeScript signaling protocol types, wire message parsers/validators (SRS Section 5.2), ICE configuration, and capture presets (`1080p @ 30fps` / `60fps`).
- **`server`** (`@ribbitlive/server`) — Lightweight Node.js + `ws` signaling server with strictly ephemeral in-memory room state (purged when the last participant leaves), presence synchronization, watch tracking, and automatic teardown notifications on abrupt disconnect.
- **`client`** (`@ribbitlive/client`) — React + TypeScript + Vite single-page application implementing the Selective P2P Mesh WebRTC engine, live stream stats (`getStats()`), and the 75%/25% stage/sidebar layout.

## Key Features

- **Ephemeral Virtual Rooms:** Join or create rooms dynamically via Room ID or direct URL (`/room/:roomId`) with one-click invite link copying.
- **Selective P2P Mesh:** Broadcasters create an outbound `RTCPeerConnection` **only** when a viewer clicks **Watch** — idle participants consume near-zero media bandwidth.
- **Screen & System/Tab Audio Sharing:** Uses `navigator.mediaDevices.getDisplayMedia()` with `1920x1080` at `30 fps` (default) or `60 fps` (high motion), and handles both in-app **Stop Sharing** and the browser's native stop control.
- **Concurrent Broadcasters & Multi-Viewer Support:** Multiple participants can share simultaneously, and multiple viewers can watch the same broadcaster independently.
- **Playback Controls & Live Stats:** Local volume slider, mute toggle, fullscreen mode, **Stop Watching**, and real-time resolution/FPS/bitrate/RTT stats.

## Screenshots

### Watching a Live Stream

![Ribbit Live — watching a live P2P screen share with real-time stats](./docs/media/room-watching.png)

| Lobby | Broadcasting (Room Owner) |
| :---: | :---: |
| ![Ribbit Live Lobby](./docs/media/lobby.png) | ![Ribbit Live Broadcasting View](./docs/media/room-broadcasting.png) |

## Getting Started

### Prerequisites

- Node.js 20+ (LTS)

### Install Dependencies

```bash
npm install
```

### Run in Development

Starts both the signaling server (`http://localhost:3001`, WebSocket `/ws`) and the Vite frontend (`http://localhost:5173`, proxying `/ws` to the server):

```bash
npm run dev
```

Open `http://localhost:5173` in two browser windows to test joining the same room, sharing a screen/tab with audio, and watching selectively.

### Build, Typecheck & Test

```bash
npm run typecheck
npm run test
npm run build
```

To regenerate the README demo GIF, MP4, and screenshots in `docs/media/` via Playwright and `ffmpeg`:

```bash
npm run docs:capture
```

### Desktop App (Tauri — Native Windows Broadcaster & Per-App Audio)

On Windows, the Tauri v2 desktop app (`client/src-tauri`) replaces WebView2's `getDisplayMedia()` broadcaster with a **native Rust capture and WebRTC broadcast engine** while keeping WebView2 for the React UI and viewer playback:

- **Borderless `Windows.Graphics.Capture` (`windows-capture`):** Eliminates WebView2's *"is sharing your screen"* floating popup (and removes the yellow capture border on Windows 11) with a custom Discord-style **Source Picker** showing live thumbnails of screens and open windows.
- **Google `libwebrtc` Broadcaster (via LiveKit Rust bindings):** Uses Chrome's battle-tested encoders (VP8/VP9/H.264), libyuv SIMD color conversion, GCC congestion control, NACK/FEC, and live bitrate/FPS/resolution controls.
- **Direct WASAPI → Opus Audio Pipeline (`audio/windows.rs`):** Feeds 48 kHz stereo PCM straight from Windows WASAPI Process Loopback into `NativeAudioSource` (128 kbps stereo Opus, AEC/NS/AGC off) — bypassing Chromium's 5.1/7.1 surround loopback bug and skipping IPC/AudioWorklet latency:
  - **Auto / Per-app audio (`INCLUDE_TARGET_PROCESS_TREE`):** Selecting a window in the picker automatically isolates that exact window's app (e.g. VLC or a game), completely excluding Discord voice calls and other apps.
  - **All system audio (`EXCLUDE_TARGET_PROCESS_TREE`):** Captures all PC sound except Ribbit Live itself (zero echo), with automatic fallback to endpoint loopback + `AUTOCONVERTPCM` on older Windows 10 builds.
- **Live Switching & Legacy Fallback:** Switch screens/windows, quality presets, bitrate, or audio apps mid-share without disconnecting viewers. A **"Use browser capture (legacy)"** toggle (and automatic fallback on native init errors) keeps the `getDisplayMedia()` path available on all platforms.

#### Desktop Prerequisites (Windows)

- Rust toolchain (`stable-x86_64-pc-windows-msvc`)
- Visual Studio 2022 Build Tools (**Desktop development with C++**)
- Microsoft Edge WebView2 Runtime (preinstalled on Windows 10/11)
- `client/src-tauri/.cargo/config.toml` automatically configures static CRT (`/MT`) and caches the prebuilt `libwebrtc` SDK in `.lk-webrtc/` (gitignored) at repo root to stay under Windows' 260-char `MAX_PATH` limit.

#### Run Desktop App in Development

Starts the signaling server, Vite frontend, and the native Tauri window:

```bash
npm run desktop:dev
```

#### Build Desktop Installers (NSIS / MSI)

Set `VITE_WS_URL` before building if you want a default remote/LAN signaling URL (it can also be changed at runtime in the packaged app's Lobby):

```bash
npm run desktop:build
```

Installers are generated in `client/src-tauri/target/release/bundle/`.

#### Auto-Updates & GitHub Releases (`mmuramatsu/RibbitLive`)

The packaged desktop app checks `https://github.com/mmuramatsu/RibbitLive/releases/latest/download/latest.json` on startup in the Lobby using `tauri-plugin-updater` and prompts the user to download, verify (Ed25519), and passively install newer versions.

To publish a new release via [`.github/workflows/release.yml`](./.github/workflows/release.yml):

1. In your GitHub repository **Settings → Secrets and variables → Actions**, add:
   - Secret `TAURI_SIGNING_PRIVATE_KEY`: contents of your local private key (`~/.tauri/ribbitlive.key`).
   - *(Optional)* Variable `VITE_WS_URL`: default `wss://` signaling URL baked into packaged builds.
2. Bump the version, commit, and push a `v*` tag:
   ```bash
   npm run version:bump -- 0.2.0
   git commit -am "chore(release): v0.2.0"
   git tag v0.2.0
   git push origin main --tags
   ```
3. Review the generated **Draft** release on GitHub Releases and click **Publish release** to make it live to auto-updaters.

### Docker Deployment (Signaling Server + Web Client + Optional TURN)

A multi-stage [`Dockerfile`](./Dockerfile) and [`docker-compose.yml`](./docker-compose.yml) are included to run the signaling server and built web client in an isolated container bound to `127.0.0.1:3001` (ready for a reverse proxy like Caddy or Nginx):

```bash
docker compose up -d --build
```

To also run the bundled **`coturn` TURN relay** (recommended for internet deployments where peers may be behind Double NAT or ISP CGNAT), create a `.env` file with `TURN_HOST`, `TURN_EXTERNAL_IP`, and `TURN_SECRET` (see [`.env.example`](./.env.example)), ensure ports `3478/udp`, `3478/tcp`, and `49152-49352/udp` are open, and start with the `turn` profile:

```bash
docker compose --profile turn up -d --build
```

The signaling server generates short-lived HMAC-SHA1 TURN credentials automatically for each peer when joining a room, so the shared secret never leaves the server.

### LAN Testing Over HTTPS (SRS NFR-2.1)

Modern browsers restrict `getDisplayMedia()` to secure contexts (`http://localhost` or `https://`). To test across devices on your LAN:

1. Generate locally trusted certificates with [`mkcert`](https://github.com/FiloSottile/mkcert) for your LAN IP.
2. Set `TLS_KEY_PATH` and `TLS_CERT_PATH` (see [`.env.example`](./.env.example)), then run `npm run build` and start the server (`npm start --workspace=@ribbitlive/server`) to serve both the SPA and `wss://` signaling over HTTPS.

## License

This project is licensed under the MIT License — see [LICENSE](./LICENSE) for details.

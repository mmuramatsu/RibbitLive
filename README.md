# SSP — Real-Time P2P Screen Sharing Web Application

A browser-based, peer-to-peer (P2P) screen sharing application built around **WebRTC selective mesh networking**. Users join ephemeral virtual rooms, broadcast their screen, application window, or browser tab with optional system/tab audio, and selectively watch active broadcasts on demand.

See [software_requirements_specification.md](./software_requirements_specification.md) for the complete specification.

## Architecture

This repository is organized as an npm workspaces monorepo:

- **`packages/shared`** (`@ssp/shared`) — Shared TypeScript signaling protocol types, wire message parsers/validators (SRS Section 5.2), ICE configuration, and capture presets (`1080p @ 30fps` / `60fps`).
- **`server`** (`@ssp/server`) — Lightweight Node.js + `ws` signaling server with strictly ephemeral in-memory room state (purged when the last participant leaves), presence synchronization, watch tracking, and automatic teardown notifications on abrupt disconnect.
- **`client`** (`@ssp/client`) — React + TypeScript + Vite single-page application implementing the Selective P2P Mesh WebRTC engine, live stream stats (`getStats()`), and the 75%/25% stage/sidebar layout.

## Key Features

- **Ephemeral Virtual Rooms:** Join or create rooms dynamically via Room ID or direct URL (`/room/:roomId`) with one-click invite link copying.
- **Selective P2P Mesh:** Broadcasters create an outbound `RTCPeerConnection` **only** when a viewer clicks **Watch** — idle participants consume near-zero media bandwidth.
- **Screen & System/Tab Audio Sharing:** Uses `navigator.mediaDevices.getDisplayMedia()` with `1920x1080` at `30 fps` (default) or `60 fps` (high motion), and handles both in-app **Stop Sharing** and the browser's native stop control.
- **Concurrent Broadcasters & Multi-Viewer Support:** Multiple participants can share simultaneously, and multiple viewers can watch the same broadcaster independently.
- **Playback Controls & Live Stats:** Local volume slider, mute toggle, fullscreen mode, **Stop Watching**, and real-time resolution/FPS/bitrate/RTT stats.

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

### Desktop App (Tauri — Native System Audio)

Chromium's browser `getDisplayMedia()` fails with `NotReadableError: Could not start audio source` on Windows when the default playback device is configured for multi-channel surround (5.1/7.1, such as 8-channel gaming headsets).

The Tauri v2 desktop app (`client/src-tauri`) solves this by capturing audio natively via **Windows WASAPI Process Loopback**:

- **Per-app audio (`INCLUDE_TARGET_PROCESS_TREE`):** Automatically detects the shared window's app (or lets you pick any running app like VLC, Chrome, or a game in the sidebar, including switching apps live mid-share) so Discord voice calls and other background apps are completely excluded.
- **All system audio (`EXCLUDE_TARGET_PROCESS_TREE`):** Captures all PC sound except SSP and its WebView2 child processes (no self-echo), with an automatic fallback to endpoint loopback + `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` downmixing to 48 kHz stereo float on older Windows 10 builds.

#### Desktop Prerequisites (Windows)

- Rust toolchain (`stable-x86_64-pc-windows-msvc`)
- Visual Studio 2022 Build Tools (**Desktop development with C++**)
- Microsoft Edge WebView2 Runtime (preinstalled on Windows 10/11)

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

### LAN Testing Over HTTPS (SRS NFR-2.1)

Modern browsers restrict `getDisplayMedia()` to secure contexts (`http://localhost` or `https://`). To test across devices on your LAN:

1. Generate locally trusted certificates with [`mkcert`](https://github.com/FiloSottile/mkcert) for your LAN IP.
2. Set `TLS_KEY_PATH` and `TLS_CERT_PATH` (see [`.env.example`](./.env.example)), then run `npm run build` and start the server (`npm start --workspace=@ssp/server`) to serve both the SPA and `wss://` signaling over HTTPS.

## License

This project is licensed under the MIT License — see [LICENSE](./LICENSE) for details.

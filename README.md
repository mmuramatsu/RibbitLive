# SSP — Real-Time P2P Screen Sharing Web Application

A browser-based, peer-to-peer (P2P) screen sharing application built around WebRTC selective mesh networking. Users can join virtual rooms, broadcast their screen or application windows with optional system/tab audio, and selectively watch active broadcasts from other participants.

> **Status:** Planning / Proof of Concept (PoC) — see [software_requirements_specification.md](./software_requirements_specification.md) for the full specification.

## Features (Planned)

- **Ephemeral Virtual Rooms:** Join or create rooms dynamically via Room ID or direct URL (`/room/:roomId`).
- **Selective P2P Mesh:** On-demand `RTCPeerConnection` per viewer—bandwidth is only consumed when watching an active broadcast.
- **Screen & Audio Sharing:** Capture entire screens, application windows, or browser tabs with system/tab audio via `getDisplayMedia()`.
- **Concurrent Broadcasters:** Multiple participants in the same room can share simultaneously.
- **Live Playback Controls:** Volume/mute toggle, fullscreen mode, and real-time connection stats.

## Tech Stack (Planned)

- **Frontend:** HTML5, CSS3, TypeScript, React / Vite
- **Signaling Server:** Node.js + WebSockets (`ws` or `Socket.io`)
- **Media Transport:** Native Browser WebRTC API (`RTCPeerConnection`, `MediaStream`)

## Getting Started

> Implementation is not yet added to this repository. Once the application source is initialized:

```bash
# Install dependencies
npm install

# Start development server
npm run dev
```

## Documentation

- [Software Requirements Specification](./software_requirements_specification.md)

## License

This project is licensed under the MIT License — see the [LICENSE](./LICENSE) file for details.

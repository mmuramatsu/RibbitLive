# Software Requirements Specification (SRS)
**Project:** Real-Time P2P Screen Sharing Web Application (Proof of Concept)  
**Version:** 1.0 (PoC)  
**Date:** November 19, 2026  

---

## 1. Introduction

### 1.1 Purpose
This document defines the functional, non-functional, and technical requirements for a browser-based, peer-to-peer (P2P) screen sharing application. The system allows users to join virtual rooms, broadcast their screen or specific application windows with system/tab audio, and selectively watch active broadcasts from other room participants.

### 1.2 Scope
This Proof of Concept (PoC) focuses exclusively on **video and system/tab audio screen broadcasting** using WebRTC mesh networking. Microphone voice chat, text chat, persistent user accounts, and SFU (Selective Forwarding Unit) media routing are explicitly out of scope for v1.0.

### 1.3 Target Architecture & Limitations
* **Topology:** Selective P2P Mesh. A broadcaster establishes an individual `RTCPeerConnection` **only** with users who actively click to watch their stream (on-demand subscription), rather than broadcasting to every idle member in the room.
* **Known PoC Constraint:** Because each active viewer requires a separate outbound WebRTC encoding/upload stream from the broadcaster, optimal performance is bounded to **1 broadcaster and up to 3–4 concurrent viewers** on standard residential bandwidth.

---

## 2. User Roles & Personas

* **Room Participant (Idle):** A user connected to a room who is neither broadcasting nor viewing a stream. Consumes near-zero media bandwidth.
* **Broadcaster (Sharer):** A participant sharing their entire screen, an application window, or a browser tab (with optional audio). A user can broadcast while simultaneously watching another user's stream.
* **Viewer:** A participant who has selected an active broadcaster from the room roster to watch their live video and audio feed.

---

## 3. Functional Requirements

### 3.1 Room & Session Management
* **FR-1.1 (Room Creation & Joining):** Users shall be able to join a room by entering a Room ID (or navigating to a direct URL `/room/:roomId`) and providing a temporary display name. If the Room ID does not exist on the signaling server, it shall be initialized dynamically.
* **FR-1.2 (Participant Roster):** Upon joining, the client shall display a real-time list of all connected participants in the room, including their display names and current status (`Idle` or `Sharing Screen`).
* **FR-1.3 (Presence Synchronization):** When a user joins, leaves, disconnects unexpectedly, starts sharing, or stops sharing, all remaining participants in the room shall receive an updated roster state within 1 second.

### 3.2 Screen & Audio Broadcasting
* **FR-2.1 (Initiate Share):** The UI shall provide a prominent **"Share Screen"** button. Clicking it shall invoke the browser's native `navigator.mediaDevices.getDisplayMedia()` prompt, allowing selection of a screen, application window, or browser tab, along with an audio sharing toggle.
* **FR-2.2 (Broadcast State Notification):** Once the local media stream is acquired, the client shall notify the signaling server (`start-share`), updating the user's status to `Sharing Screen` across all clients in the room.
* **FR-2.3 (Terminate Share):** Users shall be able to stop sharing via an in-app **"Stop Sharing"** button or via the browser's native floating "Stop sharing" control. Both actions must cleanly close all outbound `RTCPeerConnection` instances for that stream, release media tracks, and emit a `stop-share` event to the room.
* **FR-2.4 (Multiple Concurrent Broadcasters):** The system shall allow multiple participants in the same room to broadcast their screens simultaneously.

### 3.3 Selective Viewing (On-Demand Subscription)
* **FR-3.1 (Stream Selection):** Any participant in the room shall be able to click on a user marked as `Sharing Screen` to request their live feed.
* **FR-3.2 (On-Demand WebRTC Handshake):** Media transmission shall **not** begin until a viewer explicitly selects a broadcaster. Upon selection:
  1. The Viewer sends a `watch-request` to the Broadcaster via the signaling server.
  2. The Broadcaster creates a dedicated `RTCPeerConnection`, attaches the local display `MediaStream` tracks, generates an SDP Offer, and sends it to the Viewer.
  3. The Viewer responds with an SDP Answer, and both peers exchange ICE candidates until the direct P2P media stream is established.
* **FR-3.3 (Leave Stream / Switch Stream):** A Viewer shall be able to close the active video player ("Stop Watching") or select a different broadcaster at any time. Doing so must close the active `RTCPeerConnection` so the broadcaster stops uploading frames to that viewer.
* **FR-3.4 (Playback Controls):** The video player interface shall include local volume control/mute toggle, full-screen mode toggle, and a live connection indicator (e.g., resolution and FPS stats via WebRTC `getStats()`).

---

## 4. Non-Functional Requirements

### 4.1 Performance & Latency
* **NFR-1.1 (Latency):** End-to-end glass-to-glass latency on a local network or low-ping broadband connection shall be **less than 500ms**.
* **NFR-1.2 (Frame Rate & Resolution):** Default capture constraints shall target `1920x1080` resolution at `30 fps` (configurable up to `60 fps` for high-motion content), relying on WebRTC's built-in congestion control to scale bitrate dynamically if network throughput drops.

### 4.2 Security & Browser Constraints
* **NFR-2.1 (HTTPS / Secure Context):** Because `getDisplayMedia()` is restricted to secure contexts by modern browsers, the application must be served over `https://` (using self-signed certificates like `mkcert` for LAN testing) or accessed via `http://localhost`.
* **NFR-2.2 (Ephemeral Rooms):** No video, audio, or user personal data shall be recorded or persisted to a database. Room state resides strictly in server memory and is purged when the last participant leaves.

### 4.3 Compatibility
* **NFR-3.1 (Browsers):** Must support latest stable versions of Google Chrome, Microsoft Edge, Mozilla Firefox, and Safari (desktop).
* **NFR-3.2 (Audio Capture Notes):** System/tab audio capture shall work out-of-the-box on Windows/ChromeOS (screen, window, and tab) and macOS (browser tab audio).

---

## 5. System Architecture & Signaling Protocol

### 5.1 Technical Stack
* **Frontend:** HTML5, CSS3, TypeScript, React (or Vanilla JS/Vite)
* **Signaling Server:** Node.js + `ws` (WebSocket library) or `Socket.io`
* **Media Transport:** Native Browser WebRTC API (`RTCPeerConnection`, `MediaStream`)
* **NAT Traversal:** Public STUN server (`stun:stun.l.google.com:19302`) + optional self-hosted `coturn` for strict symmetric NATs.

### 5.2 WebSocket Signaling Event Specification

| Event Name | Direction | Payload | Description |
| :--- | :--- | :--- | :--- |
| `join-room` | Client → Server | `{ roomId, userName }` | Registers socket in room; server replies with `room-state`. |
| `room-state` | Server → Client | `{ users: [{ id, name, isSharing }] }` | Full list of current room members and their share status. |
| `share-status` | Bidirectional | `{ userId, isSharing: boolean }` | Broadcasts when a user starts or stops screen sharing. |
| `watch-request` | Viewer → Broadcaster | `{ targetBroadcasterId, viewerId }` | Triggers Broadcaster to initiate a new `RTCPeerConnection`. |
| `stop-watching` | Viewer → Broadcaster | `{ targetBroadcasterId, viewerId }` | Instructs Broadcaster to tear down the peer connection for that viewer. |
| `webrtc-offer` | Broadcaster → Viewer | `{ targetId, senderId, sdp }` | Relays WebRTC SDP offer. |
| `webrtc-answer` | Viewer → Broadcaster | `{ targetId, senderId, sdp }` | Relays WebRTC SDP answer. |
| `ice-candidate` | Bidirectional | `{ targetId, senderId, candidate }` | Relays network ICE candidates for NAT traversal. |

---

## 6. UI / UX Wireframe Structure

The single-page room interface shall be divided into two primary zones:

1. **Main Stage (75% width):**
   * **Empty State:** Displays instructions ("Select a sharing user from the sidebar to watch, or click Share Screen to broadcast").
   * **Active Viewing State:** Renders the `<video autoplay playsinline>` element receiving the remote `MediaStream`, overlaid with a bottom control bar (Volume slider, Fullscreen button, "Stop Watching" button, and Stream Stats badge).
2. **Room Sidebar (25% width):**
   * **Header:** Displays Room ID with a "Copy Invite Link" button.
   * **Action Controls:** Primary **"Share Screen"** / **"Stop Sharing"** toggle button.
   * **Participant List:** Vertical list of connected users. Users with `isSharing === true` display a green **"LIVE"** badge and a **"Watch"** button.

---

## 7. Acceptance Criteria (Definition of Done for PoC)

* [ ] Two users in different browser windows (or two devices on the same LAN) can join the same Room ID.
* [ ] User A clicks "Share Screen", selects a browser tab playing audio, and User B immediately sees User A's status change to `LIVE`.
* [ ] No video bandwidth is transmitted between User A and User B while User B remains idle.
* [ ] User B clicks "Watch" next to User A's name and sees User A's screen with synchronized audio in under 2 seconds.
* [ ] User C joins the room and clicks "Watch" on User A; both User B and User C view the stream simultaneously without interrupting each other.
* [ ] When User B clicks "Stop Watching" or closes their tab, User A's browser immediately closes User B's `RTCPeerConnection` and stops encoding frames for User B.
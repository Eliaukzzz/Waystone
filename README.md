<p align="center">
  <img src="docs/brand/icon.svg" width="112" alt="Waystone icon">
</p>

<h1 align="center">Waystone (界石)</h1>

<p align="center">
  <b>Self-hosted, low-latency remote game streaming for light PC games.</b><br>
  Built with Rust, <code>str0m</code> WebRTC, native Windows/macOS hosts, and SwiftUI / Jetpack Compose controllers.
</p>

<p align="center">
  <a href="https://github.com/abcdlsj/Waystone/releases/latest">
    <img src="https://img.shields.io/github/v/release/abcdlsj/Waystone?style=flat-square&color=141416&labelColor=27272a" alt="Latest Release">
  </a>
  <a href="https://github.com/abcdlsj/Waystone/releases">
    <img src="https://img.shields.io/github/downloads/abcdlsj/Waystone/total?style=flat-square&color=141416&labelColor=27272a" alt="Downloads">
  </a>
  <img src="https://img.shields.io/badge/Host-Windows%20%C2%B7%20macOS-141416?style=flat-square&labelColor=27272a" alt="Host: Windows & macOS">
  <img src="https://img.shields.io/badge/Client-iOS%20%C2%B7%20Android-141416?style=flat-square&labelColor=27272a" alt="Client: iOS & Android">
  <img src="https://img.shields.io/badge/Rust-str0m%20WebRTC-141416?style=flat-square&logo=rust&logoColor=white&labelColor=27272a" alt="Rust + str0m WebRTC">
  <img src="https://img.shields.io/badge/License-MIT-141416?style=flat-square&color=141416&labelColor=27272a" alt="MIT License">
</p>

<p align="center">
  <a href="https://github.com/abcdlsj/Waystone/releases/latest">Releases</a>
  &nbsp;·&nbsp;
  <a href="#screenshots">Screenshots</a>
  &nbsp;·&nbsp;
  <a href="#quick-start">Quick Start</a>
  &nbsp;·&nbsp;
  <a href="#architecture">Architecture</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/abcdlsj/Waystone/issues">Issues</a>
</p>

<p align="center">
  <img src="docs/acceptance/02-stream-cards.png" width="840" alt="Waystone Streaming">
</p>

---

## Screenshots

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/acceptance/07-home-after.png" alt="Device Pool Home"><br>
      <sub><b>Device Pool</b> — Zero-config host discovery with live online state &amp; RTT</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/acceptance/03-panel.png" alt="Floating Control Panel"><br>
      <sub><b>Control Panel</b> — Live resolution, frame-rate, touch/trackpad &amp; lock-on-exit toggles</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/acceptance/04-novel.png" alt="Direct Touch Mode"><br>
      <sub><b>Direct Touch &amp; Hotkeys</b> — Built for card battlers, tactics &amp; visual novels</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/acceptance/06-trackpad.png" alt="Trackpad Mode"><br>
      <sub><b>Precision Trackpad</b> — Relative cursor control with live P2P / TURN path telemetry</sub>
    </td>
  </tr>
</table>

---

## Highlights

- **Direct P2P First, TURN Fallback (`waystone-rtc`)**: Single-owner `str0m` WebRTC engine with dual-stack IPv4/IPv6 ICE, UPnP/PCP/NAT-PMP, **NAT3↔NAT4 birthday-attack UDP hole punching**, and an embedded TURN relay with configurable bitrate ceiling.
- **Multi-Tenant, CLI-Only Server (`waystoned`)**: Single static binary serving `/ws` signaling + embedded TURN (no public web admin UI), per-IP pre-auth rate limiting, isolated user pools, and one-link sharing via `waystoned invite <user> --qr`.
- **Native Hosts (`waystone-host`)**: Windows DXGI + GPU HDR→SDR tone mapping + NVENC/AMF/QSV + Session 0 service (UAC/lock-screen) + tray autostart; macOS ScreenCaptureKit + VideoToolbox + `CGEvent`.
- **Native Controllers (`client-ios`, `client-android`)**: SwiftUI (VideoToolbox/Metal) and Jetpack Compose (MediaCodec + JNI) with live `P2P` / `TURN` telemetry and mid-stream resolution/FPS switching.

---

## Quick Start

1. **Run the relay (`waystoned`)**:
   ```sh
   docker build -f crates/waystoned/Dockerfile -t waystoned .
   docker run -d --name waystoned --network host -v waystone-data:/data \
     -e WAYSTONE_ENDPOINT=home.example.com:8443 \
     -e WAYSTONE_TURN_ENDPOINT=home.example.com:3478 \
     -e WAYSTONE_TURN_PUBLIC_IP=203.0.113.7 \
     waystoned
   ```
2. **Mint one shareable invite link** (works for both your PC and phone):
   ```sh
   docker exec waystoned waystoned invite alice --qr
   ```
3. **Pair your devices**: paste the `waystone://pair?...` link into `waystone-host` (or Windows Setup) and scan/paste the same link in the iOS or Android app.

See [`crates/waystoned/README.md`](crates/waystoned/README.md) for full CLI management (`status`, `users`, `devices`, `tokens`).

---

## Architecture

```text
crates/waystone-proto   Wire protocol shared by every component
crates/waystone-rtc     str0m engine, STUN/TURN, port mapping, NAT3-NAT4 punch, C ABI
crates/waystoned        Multi-tenant daemon: WSS signaling (/ws), CLI admin, embedded TURN
host/waystone-host      Host agent for Windows (tray + Session 0 service) and macOS
host/waystone-setup     Windows installer & autostart setup wizard
client-ios              Native iOS controller (SwiftUI + VideoToolbox + Metal)
client-android          Native Android controller (Jetpack Compose + MediaCodec + JNI)
```

Product specification: [`docs/design.md`](docs/design.md) (Chinese). Project status: [`docs/STATUS.md`](docs/STATUS.md).

---

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

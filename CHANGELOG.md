# Changelog

All notable changes to **NNRemote** are documented in this file.

This project follows [Semantic Versioning](https://semver.org/).

## [v0.1.0] - 2026-12-25

Initial public release of **NNRemote** across **macOS, Windows, iOS, Android, and Web**.

### Highlights

- **Ultra-Low-Latency Native P2P Core (`nn-core`)**:
  - Unified `iroh 1.7.0` QUIC + BBR3 transport with strict stream priorities (`Input 120 > Control 100 > Audio 80 > Video 10 > Bulk 1`).
  - Pipelined 1-RTT first-connect handshake (`~4.5 ms` loopback measured) with RFC 9266 `tls-exporter` channel binding.
  - Express input fast-path: `1000Hz` mouse over RFC 9221 QUIC Datagrams (`0.35 µs/call`, `200×+` speedup) and priority-120 binary reliable stream for keys/clicks/IME (`0.01 µs/call`).
  - Lock-free `Arc` video broadcast (`~35M frames/s`), reusable 128 KiB scratch framing (zero per-frame heap allocation), and strict closed-GOP decode fence (`0` orphan P-frames).
- **Zero-Config Auto P2P Hole-Punching (`PublicP2P` Default) & Parsec-Style NAT Traversal**:
  - Default **`Auto P2P Hole-Punch (Recommended)`** mode establishes direct P2P QUIC connections over LAN / IPv6 / Tailscale / UDP NAT hole-punching, with automatic UPnP / NAT-PMP / PCP router port mapping (`portmapper`), optional fixed Host UDP listen port, and real-time 4-language NAT & Path Diagnostics.
  - Preserves all Fail-Closed privacy modes: `LAN + Tailscale`, `Tailscale Only`, and `Self-Hosted Relay` (`deploy/relay/` 1-command Docker Compose + Caddy kit).
- **Weak-Network Resilience (SIMD RS-FEC + Idle-Aware Trendline ABR)**:
  - ARM NEON (`vqtbl1q_u8`) & x86 SSSE3 (`pshufb`) 16-byte SIMD GF(256) Cauchy Reed-Solomon FEC supporting up to `~216 KiB` 4K-class frames (`5.1 GB/s` encode, `2.6 GB/s` burst-loss 0-RTT recovery, `0 B` static table bloat).
  - 250ms idle-aware Trendline ABR + BBR3 feedback loop dynamically adjusts hardware encoder bitrate live without encoder teardown.
- **Full GPU Zero-Copy Media Pipeline & Lossless Compact Binaries**:
  - **macOS (`10 MB` `.app` / `4.8 MB` `.zip`)**: Native Apple frosted-glass dual-pane SwiftUI UI, Menu Bar resident + LaunchAgent, off-main-thread `.userInteractive` decode queue, single-pass `CMBlockBuffer` VideoToolbox decoder, idle-frame skipping in `ScreenCaptureKit`, and coalesced `MetalVideoView` (`CVMetalTextureCache` zero-copy).
  - **Windows (`NNRemote.exe` + NSIS Setup Installer)**: Full GPU VRAM zero-copy capture-to-encode (`WGC/DXGI -> D3D11VideoProcessor -> 3-slot VRAM NV12 ring -> MFCreateDXGISurfaceBuffer -> GPU MFT`, with seamless software fallback), DXGI idle-frame skip, System Tray + HKCU auto-start + elevated UAC/Lock-Screen SYSTEM service.
  - **iOS, Android & Web**: Single-pass `IOSVideoDecoder`, Android R8-minified JNI + `MediaCodec` + offline QR scanner + `MediaProjection` Host, and pure-Rust `str0m` WebRTC H.264 browser gateway.
- **Parsec / UU-Grade Display & View Controls**:
  - Live remote **Windows DPI Scaling** (`100%`–`300%` via native CCD API), live **Display Resolution Switching** + **Match Client Resolution**, automatic original resolution & DPI restore on disconnect, **Fit / Fill / 1:1** GPU view scaling with exact affine mouse inverse mapping, and live **FPS (30/60/120) / Bitrate Cap / Remote Cursor** preferences.
- **System Audio, File Transfer, Privacy & 4-Language UI**:
  - 48 kHz stereo system audio (`ScreenCaptureKit` / `WASAPI Loopback`, 4:1 IMA-ADPCM + DTX silence suppression) and drag-and-drop BLAKE3-verified encrypted file transfer (`StreamKind::Bulk`).
  - Accountless one-time QR pairing (`nnr1:...` + `#ticket=`) with directional zero-trust ACLs, clipboard privacy guard, drop-proof auto-reconnect, and native **English / 中文 / Русский / Français** UI.

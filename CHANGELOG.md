# Changelog

All notable changes to **NNRemote** are documented in this file.

This project follows [Semantic Versioning](https://semver.org/).

## [v0.2.0] - 2026-12-31

**High-spec 4K 144Hz / 500 Mbps / 4:4:4 True Color / HDR10** streaming, deterministic frame pacing, **Auto multi-channel routing with active bandwidth probing**, and **elevated Windows host controls**.

### High-Spec Video & Frame Pacing

- **4K 144Hz & up to 500 Mbps**: End-to-end protocol (`PROTOCOL_MINOR = 2`) and hardware pipeline support for up to 144 fps and 500 Mbps on direct connections, with automatic fallback for older peers.
- **4:4:4 True Color & HDR10 (10-bit PQ)**:
  - **Windows Host**: Added native **Intel oneVPL** and **NVIDIA NVENC** hardware encoders alongside Media Foundation, plus a D3D11 HLSL compute shader for zero-copy HDR10 PQ (`P010`) and `4:4:4` (`AYUV` / `Y410`) conversion and per-display HDR metadata queries.
  - **macOS Client & Host**: Added hardware `HEVC Main10` / `HEVC 4:4:4` VideoToolbox encode/decode probes, `MetalVideoView` EDR / BT.2020 PQ rendering, and per-window color-space synchronization.
- **Deterministic Frame Pacing & Zero-Stall Recovery**: Replaced heuristic frame dropping with a rational frame-pacing clock, two-phase IDR startup draining, atomic multi-window hot-switch rollback, closed-GOP receive timeline isolation, and compact HUD `presented/decoded fps` indicators when local display refresh caps presentation.

### Smart Multi-Channel Networking & Active Speed Probe

- **Auto Mode & 6 Orthogonal Network Policies**: Default `Auto` mode automatically picks the fastest healthy path across LAN (with offline local discovery), Tailscale, IPv6, and public UDP P2P hole-punching (with relay fallback), alongside strict Fail-Closed `LAN Only`, `Tailscale Only`, `LAN + Tailscale`, `Public P2P`, and `Self-Hosted Relay` modes.
- **Low-Latency / Narrow-Bandwidth Trap Detection (`PROTOCOL_MINOR = 3`)**:
  - Hosts periodically push real sender-side QUIC BBRv3 bandwidth and queue-delay telemetry (`HostPathFeedback`) with idle `app_limited` gating so static desktops never trigger false alerts.
  - Added sequential isolated **Multi-Channel Active Bandwidth Probe** (`StreamKind::BandwidthProbe`) with RTT warmup and steady-state throughput measurement across LAN, Tailscale, and Public P2P.
  - Added policy-enforced `PolicyPathSelector` so `PublicP2P` strictly isolates public hole-punched paths from LAN/Tailscale and removes artificial IPv6 RTT bias.
- **Unified Native macOS Channel Panel**: Added one-click **Probe Channels**, real-time speed/latency/measured-vs-cap bandwidth breakdown, loaded bufferbloat (`+ms`) indicators, amber low-bandwidth trap badges, and Make-Before-Break hot-switching across the toolbar, main window, and Settings.

### Desktop Polish & Windows Service

- **macOS Toolbar & UI**: Refined native macOS control styling and high-contrast toggle indicators for HDR, 4:4:4, resolution, scaling, and connection channel popovers.
- **Windows Flicker-Free UI & Elevated Service**: Eliminated Win32 UI flicker with double buffering, added `--install-service` / `--launch-service` elevated host support for controlling UAC/admin windows, and added automatic inbound Windows Firewall rules in the NSIS installer.
- **Unified Brand Wordmark**: Updated all desktop, mobile, and web surfaces to the V1 Conduit Ligature wordmark.

## [v0.1.1] - 2026-12-27

**Windows** now follows the macOS layout. Download the [x64 installer](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64-setup.exe) or [portable EXE](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64.exe). Open **Settings → Updates** to check the version and commit.

> [!IMPORTANT]
> **Android users upgrading from v0.1.0** need to reinstall once. The old APK used a temporary debug certificate. Note your settings and make sure you can pair again before uninstalling it. Uninstalling clears local app data. Install the [v0.1.1 APK](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-android-universal.apk) and pair your devices again.

### Desktop

- The new NNRemote wordmark supports light and dark appearances across desktop, mobile and web. macOS also gains a layered app icon.
- Windows groups sharing and connecting into two panels with light and dark themes, per-monitor scaling and five settings pages.
- Windows and macOS show connected clients and let the host end individual sessions. The statistics overlay shows live connection and video metrics.
- Desktop updates check downloaded files against the published SHA-256 checksums. The Windows builds are unsigned and the macOS app is ad hoc signed.

### Mobile

- Android and iOS put scanning, pasting a pairing code and reconnecting to saved devices on the home screen. Session controls adapt to portrait and landscape.
- Android hosts can issue view-only codes. Creating a new code invalidates the previous one.
- The Android APK now uses an optimized release build and a persistent signing key. The signing certificate SHA-256 is `ebae728254aaf405b1a4c00df5b79b9dce56fbd8c644527aed6bdc9f103a55fb`.
- The iOS download contains the arm64 core SDK. The updated iOS app is available to build from source with Xcode.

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

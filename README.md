<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/nnremote-wordmark-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/logo/nnremote-wordmark-light.svg" />
    <img src="assets/logo/nnremote-wordmark-light.svg" alt="NNRemote" width="420" />
  </picture>
</p>

<p align="center">
  <strong>Use your computers from anywhere — smooth as sitting right in front of them.</strong><br/>
  Free 4K / 120fps · Pop out individual apps as windows · Auto P2P hole-punching · Pair by QR code
</p>

<p align="center">
  <strong>English</strong> ·
  <a href="docs/README.zh-CN.md">简体中文</a> ·
  <a href="docs/README.ru.md">Русский</a> ·
  <a href="docs/README.fr.md">Français</a>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/Release-v0.2.0-38BDF8?style=flat-square" alt="Latest Release" /></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Changelog-Keep%20a%20Changelog-34D399?style=flat-square" alt="Changelog" /></a>
  <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="5 Platforms" />
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-94A3B8?style=flat-square" alt="License" /></a>
</p>

---

## Interface Preview

Clean, native frosted-glass dual-pane design on macOS (and native Mica / Fluent UI on Windows) — ready out of the box, with full pro controls tucked neatly into Preferences.

<table>
  <tr>
    <td align="center" width="50%">
      <img src="site/assets/nnremote-macos-light.png" alt="NNRemote macOS Light Mode" width="100%" /><br/>
      <sub><b>Light Mode</b> — Share this Mac on the left, connect to any device on the right</sub>
    </td>
    <td align="center" width="50%">
      <img src="site/assets/nnremote-macos-dark.png" alt="NNRemote macOS Dark Mode" width="100%" /><br/>
      <sub><b>Dark Mode</b> — One-time QR pairing, saved hosts, live path &amp; NAT diagnostics</sub>
    </td>
  </tr>
</table>

---

## Why NNRemote?

Most remote desktop apps force an annoying trade-off: commercial tools lock 4K / high-FPS behind monthly VIP subscriptions and route traffic through cloud servers, while free alternatives often feel bulky or freeze on spotty Wi-Fi.

**NNRemote** gives everyday users and power users everything out of the box — with zero compromises:

- **Feels instant, even on weak Wi-Fi or 5G** — Full GPU zero-copy streaming keeps visuals razor-sharp while mouse and keyboard travel on a dedicated top-priority lane (`0.35 µs` mouse dispatch). Built-in ARM NEON / x86 SSSE3 SIMD RS-FEC repairs dropped packets on the fly — recovering **99% of frames at 5% packet loss** (up to `216 KiB` 4K frames) with zero retransmit stall.
- **Open just one app, not the whole messy screen** — Pull a single app window from your Mac or PC onto your desktop as its own native window (complete with its own taskbar icon on Windows), and work side-by-side with your local apps.
- **Free 4K / 120fps** — Native H.264 and HEVC hardware acceleration with no account or time limit.
- **Works out of the box — zero server setup required** — Default **Auto P2P Hole-Punch** mode connects directly over LAN, IPv6, Tailscale, or UDP NAT traversal with automatic UPnP/NAT-PMP port mapping, falling back to end-to-end encrypted relay only when strict firewalls require it.
- **Pro display &amp; view controls built in** — Live remote **Windows DPI scaling** (`100%`–`300%`), live **display resolution switching &amp; Match Client Resolution**, automatic restore of original resolution &amp; scaling on disconnect, **Fit / Fill / 1:1** GPU view scaling, plus live FPS (`30/60/120`) and bitrate limits.
- **Daily-driver ready: audio, files &amp; unattended access** — Zero-driver **48 kHz stereo system audio**, drag-and-drop BLAKE3-verified **encrypted file transfer**, Menu Bar / System Tray resident mode, Launch-at-Login, Windows **Lock-Screen &amp; UAC SYSTEM service**, and drop-proof auto-reconnect.
- **Scan a QR code &amp; stay private** — No accounts, no passwords. Show a one-time QR code, scan from phone or browser, and reconnect in one tap later. Switch anytime to strict `LAN + Tailscale`, `Tailscale Only`, or your own self-hosted relay.
- **4 languages built in** — **English, 简体中文, Русский, and Français** across all 5 platforms, auto-matching your system language with an instant switcher.

---

## How NNRemote Compares

<p align="center">
  <img src="assets/charts/competitor-comparison.svg" alt="NNRemote vs Mainstream Remote Desktop Comparison" width="100%" />
</p>

<p align="center">
  <img src="assets/charts/perf-vs-competitors.svg" alt="Performance Showdown: NNRemote vs RustDesk, UURemote, Moonlight" width="100%" />
</p>

| Feature | **NNRemote** | RustDesk | UURemote | Moonlight |
| --- | :---: | :---: | :---: | :---: |
| **4K / 120fps** | **✅ Free** | ✅ Free | 💰 Paid VIP | ✅ Free |
| **Single-App Window** | **✅ Native** | ❌ Full screen | 🟡 Mini view | ❌ Full screen |
| **Auto P2P / Self-Host** | **✅ Both built-in** | ✅ Self-host | ❌ Cloud only | 🟡 LAN / VPN |
| **Tailscale / LAN Lock** | **✅ Fail-closed** | 🟡 Manual | ❌ No | 🟡 LAN only |
| **Spotty Wi-Fi Repair** | **✅ SIMD 0-RTT FEC** | 🟡 Rate drop | ✅ Proprietary | 🟡 Basic LAN |
| **Live DPI &amp; Resolution Match** | **✅ Auto-restore** | 🟡 Basic | ✅ Paid / Partial | 🟡 Manual |
| **No-Account QR Pair** | **✅ One-time QR** | 🟡 ID + Pass | ❌ Account | 🟡 4-digit PIN |
| **Native Download Size** | [Download sizes](https://github.com/etheranl/nnremote/releases/tag/v0.2.0) | 🟡 ~30 MB (Flutter) | 🟡 ~113 MB | 🟡 ~75 MB (Qt) |
| **Browser (No Install)** | **✅ WebRTC** | 🟡 Extra setup | ❌ App only | ❌ App only |

> **Inspired by the best of TailRemote &amp; UURemote**: NNRemote pairs TailRemote's zero-copy hardware speed philosophy with single-app native windows, Parsec-style NAT hole-punching &amp; display controls, SIMD 0-RTT RS-FEC, and all 5 native platforms.

---

## Real Measured Speed

Every number below is measured directly from our release build — no marketing estimates. Reproduce every benchmark locally in seconds using `nn-cli`.

<p align="center">
  <img src="assets/charts/perf-benchmarks.svg" alt="NNRemote Measured Benchmarks" width="100%" />
</p>

<details>
<summary><strong>View full technical benchmark table (reproducible via nn-cli)</strong></summary>

| Benchmark (`target/release/nn-cli`) | Result | Notes |
| --- | --- | --- |
| First encrypted connect (`bench-perf`) | **4.47 ms** | 1-RTT pipelined handshake + RFC 9266 `tls-exporter` |
| Express mouse move (`bench-perf`) | **0.35 µs/call** (`2.82M ops/s`) | **201× faster** than JSON RPC + ACK (`71.3 µs`) |
| Express keys &amp; clicks (`bench-perf`) | **0.01 µs/call** (`95.5M ops/s`) | **6,807× faster**, `10,000/10,000` delivered |
| Lock-free video fanout (`bench-perf`) | **0.03 µs/frame** (`35.0M fps`) | Zero-copy `Arc` broadcast across windows |
| Control lag under multi-window load (`bench-d3`) | **p50 0.31 ms · p95 1.61 ms** | `340.1 Mbps` load, `0` orphan P-frames |
| 0% loss LAN fast path (`bench-fec`) | **0.9 µs/frame** (`25.2 GB/s`) | Systematic RS-FEC — zero GF math on clean LAN |
| 24 KiB frame SIMD encode / 5-pkt repair (`bench-fec`) | **4.6 µs** (`5.12 GB/s`) / **8.9 µs** (`2.64 GB/s`) | ARM NEON `vqtbl1q_u8` / x86 SSSE3 `pshufb` |
| 128 KiB 4K frame 25-pkt burst repair (`bench-fec`) | **210.4 µs** (`594 MB/s`) | **100%** 0-RTT recovery at 5% &amp; 10% loss (up to 216 KiB) |
| 5% / 10% random &amp; 4-pkt burst loss (`bench-fec`) | **99% / 96% / 100% 0-RTT** | Up from `27% / 10% / 0%` without FEC |

</details>

---

## How It Works &amp; Network Modes

<p align="center">
  <img src="assets/charts/architecture-pipeline.svg" alt="NNRemote Architecture Pipeline" width="100%" />
</p>

- **Four Clear Network &amp; Privacy Modes**:
  1. **Auto P2P Hole-Punch (Default · Recommended)** — Connects directly over LAN, IPv6, Tailscale, or automatic UDP NAT traversal (with UPnP / NAT-PMP / PCP port mapping and optional fixed UDP port). Strict symmetric-NAT networks automatically fall back to end-to-end encrypted relay — zero setup required.
  2. **LAN + Tailscale Only (`Fail-Closed`)** — Strictly restricted to local Wi-Fi/Ethernet and Tailscale interfaces; never touches public relays.
  3. **Tailscale Only (`Fail-Closed`)** — Strictly bound to your Tailscale tunnel interface.
  4. **Self-Hosted Internet Relay** — P2P direct first, falling back exclusively to your own private relay ([`deploy/relay/README.md`](deploy/relay/README.md) 1-command Docker Compose + Caddy HTTPS kit).
- **One-Way Trust &amp; Everyday Privacy**:
  - **Directional Zero-Trust**: Connecting to someone else's computer never grants them permission to connect back to yours.
  - **Clipboard Privacy Guard**: Password manager concealed entries (`ConcealedType` / `ExcludeClipboardContentFromMonitorProcessing` / Android `EXTRA_IS_SENSITIVE`) are automatically skipped.
  - **No Stuck Keys**: If a network drop occurs while holding a modifier or key, the host automatically releases all held keys.

---

## All 5 Platforms — Native &amp; Lightweight

| Platform | Highlights |
| --- | --- |
| **macOS** ([`apps/macos`](apps/macos)) | Native SwiftUI frosted-glass UI, Menu Bar resident + LaunchAgent, `ScreenCaptureKit` (with idle-frame skip &amp; 48 kHz audio), off-main-thread single-pass `VideoToolbox` decode, zero-copy `MetalVideoView`. |
| **Windows** ([`apps/windows`](apps/windows)) | Native Win32 + System Tray + elevated Lock-Screen/UAC service, full GPU VRAM zero-copy capture-to-encode (`WGC/DXGI -> D3D11VideoProcessor -> 3-slot VRAM NV12 ring -> MFCreateDXGISurfaceBuffer -> GPU MFT`), live DPI &amp; resolution switching, per-app native `HWND` &amp; taskbar icons. |
| **iOS** ([`apps/ios`](apps/ios)) | Native SwiftUI + single-pass `VideoToolbox` + zero-copy Metal + camera QR scanner + touch/trackpad modes + Bluetooth keyboard HID + `ReplayKit`. |
| **Android** ([`apps/android`](apps/android)) | Native Kotlin + Rust JNI + R8 release shrinking + `MediaCodec` zero-copy `Surface` + offline CameraX/ZXing QR scanner + `MediaProjection` Host + `AccessibilityService` input. |
| **Web** ([`crates/nn-web`](crates/nn-web)) | Zero-install responsive PWA powered by pure-Rust `str0m` standard WebRTC H.264 — scan QR, paste a screenshot, or open a `#ticket=` link, with Fit / Fill / 1:1 scaling and live display controls. |

---

## Download (Prebuilt Installers)

Find the [release notes](CHANGELOG.md) and [all v0.2.0 downloads](https://github.com/etheranl/nnremote/releases/tag/v0.2.0).

| Platform | Download Package | Requirements |
| --- | --- | --- |
| **macOS (Apple Silicon)** | [`NNRemote-v0.2.0-macos-arm64.dmg`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-macos-arm64.dmg) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-macos-arm64.zip) | Apple Silicon, macOS 14+ |
| **Windows (Installer)** | [`NNRemote-v0.2.0-windows-x64-setup.exe`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-windows-x64-setup.exe) | Windows 10 2004+ / 11 (x64), optional UAC service |
| **Windows (Portable)** | [`NNRemote-v0.2.0-windows-x64.exe`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-windows-x64.exe) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-windows-x64.zip) | Zero-install single binary |
| **Android** | [`NNRemote-v0.2.0-android-universal.apk`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-android-universal.apk) | Android 8.0+ (`arm64-v8a` &amp; `x86_64`) |
| **Web / Linux &amp; macOS** | [`nn-web-v0.2.0-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/nn-web-v0.2.0-linux-x64.tar.gz) / [`macos-arm64`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/nn-web-v0.2.0-macos-arm64.tar.gz) | Browser Viewer WebRTC gateway |
| **CLI Tool** | [`nn-cli-v0.2.0-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/nn-cli-v0.2.0-linux-x64.tar.gz) / [`macos-arm64`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/nn-cli-v0.2.0-macos-arm64.tar.gz) | Benchmarks, diagnostics &amp; headless testing |
| **iOS Core SDK** | [`NNRemote-v0.2.0-ios-core-arm64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-ios-core-arm64.tar.gz) | iOS 17+ · SDK only, build the app from source |
| **Checksums** | [`SHA256SUMS.txt`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/SHA256SUMS.txt) | Verify with `sha256sum -c SHA256SUMS.txt` |

**Windows** shows the installed version and commit in **Settings → Updates**.

> [!IMPORTANT]
> **Android v0.1.0** used a temporary signing key. Note your settings and make sure you can pair again. Uninstall the old app, install v0.2.0 and pair again. Uninstalling clears local data.

> Before pushing a release tag, update the app versions and follow the [signing guide](docs/PUBLIC_RELEASE_SIGNING.md). GitHub Actions builds the packages, generates `SHA256SUMS.txt` and publishes the release.

---

## Build from Source

### macOS (Apple Silicon, macOS 14+)
```bash
./apps/macos/package-app.sh release
open apps/macos/dist/NNRemote.app
```

### Windows (Windows 10 2004+ / Windows 11 x64)
```powershell
.\apps\windows\build.ps1
.\apps\windows\dist\NNRemote.exe
```

### Web Browser (Desktop &amp; Mobile — No App Install)
```bash
# Local access (or pass --bind <LAN-or-Tailscale-IP>:8420 for phones/tablets)
cargo run --release -p nn-web -- --bind 127.0.0.1:8420
```

### iOS (iOS 17+) &amp; Android (Android 8.0+)
```bash
# iOS simulator/device verification (use aarch64-apple-ios release + apps/ios/project.yml for Xcode signing)
./apps/ios/build-ios.sh aarch64-apple-ios-sim debug

# Android APK (requires Android NDK & cargo-ndk)
./apps/android/build-android.sh
```

### Optional Self-Hosted Relay (1-Command Docker + Caddy HTTPS)
```bash
cd deploy/relay && cp .env.example .env && docker compose up -d
```

---

## Reproduce Benchmarks &amp; Run Tests

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cargo run --release -p nn-cli -- self-test
cargo run --release -p nn-cli -- bench-perf
cargo run --release -p nn-cli -- bench-d3 --congestion bbr3
cargo run --release -p nn-cli -- bench-fec --frames 300 --frame-kb 24
cargo run --release -p nn-cli -- bench-fec --frames 200 --frame-kb 128

swift test --package-path apps/macos
```

---

## Documentation

- [Architecture &amp; Protocol Specification](docs/ARCHITECTURE.md)
- [1-Command Self-Hosted Relay Deployment](deploy/relay/README.md)
- [Cloudflare R2 Edge Mirror Guide (China-Friendly Direct Downloads)](docs/CLOUDFLARE_R2_CN_MIRROR.md)
- [Code Signing &amp; Apple Notarization Setup](docs/PUBLIC_RELEASE_SIGNING.md)
- [Changelog](CHANGELOG.md)

## License

Dual-licensed under either of:

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

at your option.

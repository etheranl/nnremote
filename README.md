<p align="center">
  <img src="assets/logo/nnremote-wordmark.svg" alt="NNRemote Logo" width="420" />
</p>

<p align="center">
  <strong>Use your computers from anywhere — smooth as sitting right in front of them.</strong><br/>
  Free 4K / 120fps · Pop out individual apps as windows · Pair by scanning a QR code · 100% Private
</p>

<p align="center">
  <strong>English</strong> ·
  <a href="docs/README.zh-CN.md">简体中文</a> ·
  <a href="docs/README.ru.md">Русский</a> ·
  <a href="docs/README.fr.md">Français</a>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/Release-v0.1.0-38BDF8?style=flat-square" alt="Latest Release" /></a>
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/Changelog-Keep%20a%20Changelog-34D399?style=flat-square" alt="Changelog" /></a>
  <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="5 Platforms" />
  <img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-94A3B8?style=flat-square" alt="License" />
</p>

---

## Why NNRemote?

Most remote desktop apps force an annoying trade-off: commercial apps lock crisp 4K / high-FPS behind monthly VIP subscriptions and route your devices through company servers, while free open-source tools often feel bulky or laggy on spotty Wi-Fi.

**NNRemote** is built so everyday users get the best of every world — with zero compromises:

- **Feels instant, even on weak Wi-Fi or 5G** — Hardware GPU streaming keeps visuals razor-sharp while your mouse and keyboard travel on a dedicated express lane (`0.41 µs` mouse dispatch). When Wi-Fi drops packets, built-in instant repair recovers **99% of frames at 5% packet loss** without waiting to re-send.
- **Open just one app, not the whole messy screen** — Pull a single app window from your Mac or PC onto your laptop or desktop as its own native window (complete with its own taskbar icon on Windows), and work side-by-side with your local apps.
- **Free 4K / 120fps forever — no paywalls** — Full H.264 / HEVC hardware quality with no resolution caps, no time limits, and no account required.
- **Scan a QR code and go** — No sign-up, no passwords to remember. Show a one-time QR code on your computer, scan it from your phone or browser, and reconnect in one tap anytime afterward.
- **100% private by design** — Connects directly over your Wi-Fi/LAN, your Tailscale network, or your own optional self-hosted relay. Zero third-party commercial cloud servers ever see your screen or clipboard.
- **Speaks your language automatically** — Built-in **English, 简体中文, Русский, and Français** across all 5 platforms, automatically matching your system language with an in-app switcher anytime.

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
| **No Cloud / Self-Host** | **✅ Full control** | ✅ Self-host | ❌ Cloud only | 🟡 LAN / VPN |
| **Tailscale / LAN Lock** | **✅ Fail-closed** | 🟡 Manual | ❌ No | 🟡 LAN only |
| **Spotty Wi-Fi Repair** | **✅ 0-RTT FEC** | 🟡 Rate drop | ✅ Proprietary | 🟡 Basic LAN |
| **No-Account QR Pair** | **✅ One-time QR** | 🟡 ID + Pass | ❌ Account | 🟡 4-digit PIN |
| **Native App Size** | **✅ 18 MB** | 🟡 Heavy (Flutter) | 🟡 Heavy | ✅ Light |
| **Browser (No Install)** | **✅ WebRTC** | 🟡 Extra setup | ❌ App only | ❌ App only |

> **What about TailRemote?** NNRemote adopts TailRemote's zero-copy hardware speed philosophy while adding single-app native windows, weak-network 0-RTT FEC, full 5-platform native apps, and optional self-hosted WAN relay support.

---

## Real Measured Speed

Every number below is measured from our actual release binary — no marketing estimates. You can reproduce every benchmark on your own machine in seconds using `nn-cli`.

<p align="center">
  <img src="assets/charts/perf-benchmarks.svg" alt="NNRemote Measured Benchmarks" width="100%" />
</p>

<details>
<summary><strong>View full technical benchmark table (reproducible via nn-cli)</strong></summary>

| Benchmark (`target/release/nn-cli`) | Result | Notes |
| --- | --- | --- |
| First encrypted connect (`bench-perf`) | **5.17 ms** | 1-RTT pipelined handshake + RFC 9266 `tls-exporter` |
| Express mouse move (`bench-perf`) | **0.41 µs/call** (`2.44M ops/s`) | **153.6× faster** than JSON RPC + ACK (`62.9 µs`) |
| Express keys & clicks (`bench-perf`) | **0.02 µs/call** (`63.7M ops/s`) | **4,006.6× faster**, `10,000/10,000` delivered |
| Lock-free video fanout (`bench-perf`) | **0.11 µs/frame** (`9.38M fps`) | Zero-copy `Arc` broadcast across windows |
| Control lag under multi-window load (`bench-d3`) | **p50 0.31 ms · p95 1.61 ms** | `340.1 Mbps` load, `0` orphan P-frames |
| 0% loss LAN fast path (`bench-fec`) | **0.3 µs/frame** (`88.7 GB/s`) | Systematic RS-FEC — zero math overhead on clean LAN |
| 5-packet burst repair (`bench-fec`) | **44.8 µs/frame** (`523.4 MB/s`) | 100% bit-exact GF(256) Cauchy recovery |
| 5% / 10% random & 4-pkt burst loss (`bench-fec`) | **99% / 96% / 100% 0-RTT** | Up from `25% / 10% / 0%` without FEC |

</details>

---

## How It Works Under the Hood

<p align="center">
  <img src="assets/charts/architecture-pipeline.svg" alt="NNRemote Architecture Pipeline" width="100%" />
</p>

- **Three Clear Privacy Modes**:
  1. **Wi-Fi + Tailscale (Default)** — Fast local/Tailscale direct connection. Never touches the public internet.
  2. **Tailscale Only** — Strictly locked to your Tailscale tunnel (`Fail-Closed`).
  3. **Self-Hosted Internet Mode** — Direct peer-to-peer NAT traversal with automatic fallback to your own [`deploy/iroh-relay.toml`](deploy/iroh-relay.toml).
- **One-Way Trust & Privacy Protection**:
  - Controlling a remote computer never grants it permission to control yours.
  - Password manager entries (`ConcealedType` / `ExcludeClipboardContentFromMonitorProcessing` / Android `EXTRA_IS_SENSITIVE`) are automatically skipped during clipboard sync.
  - If a connection drops while you're holding a key, the remote computer automatically releases every held key.

---

## All 5 Platforms — Native & Lightweight

| Platform | Highlights |
| --- | --- |
| **macOS** ([`apps/macos`](apps/macos)) | Native SwiftUI + `ScreenCaptureKit` multi-window capture + `VideoToolbox` H.264/HEVC + zero-copy Metal rendering (`18 MB` signed `.app`). |
| **Windows** ([`apps/windows`](apps/windows)) | Native Win32 + `WGC/DXGI` + GPU `D3D11VideoProcessor` NV12 (-62.5% PCIe traffic) + `Media Foundation` + per-app native `HWND` & taskbar icons. |
| **iOS** ([`apps/ios`](apps/ios)) | Native SwiftUI + `VideoToolbox` + zero-copy Metal + camera QR scanner + touch/trackpad modes + Bluetooth keyboard HID + `ReplayKit`. |
| **Android** ([`apps/android`](apps/android)) | Native Kotlin + Rust JNI + `MediaCodec` zero-copy `Surface` + offline QR scanner + `MediaProjection` Host + `AccessibilityService` gestures. |
| **Web** ([`crates/nn-web`](crates/nn-web)) | Zero-install responsive PWA powered by pure-Rust `str0m` standard WebRTC H.264 — scan QR, drag/paste a screenshot, or open a `#ticket=` link. |

---

## Download (Prebuilt Installers)

Grab the latest prebuilt installers & checksums directly from **[GitHub Releases](https://github.com/etheranl/nnremote/releases/latest)** (see full release notes in [`CHANGELOG.md`](CHANGELOG.md)):

| Platform | Download Package | Requirements |
| --- | --- | --- |
| **macOS** | [`NNRemote-v0.1.0-macos-arm64.dmg`](https://github.com/etheranl/nnremote/releases/latest) (or `.zip`) | Apple Silicon, macOS 14+ |
| **Windows** | [`NNRemote-v0.1.0-windows-x64.exe`](https://github.com/etheranl/nnremote/releases/latest) (or `.zip`) | Windows 10 2004+ / 11 (x64) |
| **Android** | [`NNRemote-v0.1.0-android-universal.apk`](https://github.com/etheranl/nnremote/releases/latest) | Android 8.0+ (`arm64-v8a` & `x86_64`) |
| **Web / Linux** | [`nn-web-v0.1.0-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/latest) | Browser Viewer gateway (x64 / macOS) |
| **iOS** | [`NNRemote-v0.1.0-ios-core-arm64.tar.gz`](https://github.com/etheranl/nnremote/releases/latest) | iOS 17+ (sign via Xcode `apps/ios/project.yml`) |
| **Verify** | [`SHA256SUMS.txt`](https://github.com/etheranl/nnremote/releases/latest) | `sha256sum -c SHA256SUMS.txt` |

> **Cutting a new release**: pushing any semantic version tag (`git tag -a v0.2.0 -m "v0.2.0" && git push origin v0.2.0`) automatically builds all platforms, generates `SHA256SUMS.txt`, and publishes a GitHub Release with notes from `CHANGELOG.md`.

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

### Web Browser (Desktop & Mobile — No App Install)
```bash
# Local access (or pass --bind <LAN-or-Tailscale-IP>:8420 for phones/tablets)
cargo run --release -p nn-web -- --bind 127.0.0.1:8420
```

### iOS (iOS 17+) & Android (Android 8.0+)
```bash
# iOS simulator/device verification (use aarch64-apple-ios release + apps/ios/project.yml for Xcode signing)
./apps/ios/build-ios.sh aarch64-apple-ios-sim debug

# Android APK (requires Android NDK & cargo-ndk)
./apps/android/build-android.sh
```

### Optional Self-Hosted Relay (for Strict Public NATs)
```bash
cd deploy && docker compose up -d
```

---

## Reproduce Benchmarks & Run Tests

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cargo run --release -p nn-cli -- self-test
cargo run --release -p nn-cli -- bench-perf
cargo run --release -p nn-cli -- bench-d3 --congestion bbr3
cargo run --release -p nn-cli -- bench-fec

swift test --package-path apps/macos
```

For full protocol and security details, see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

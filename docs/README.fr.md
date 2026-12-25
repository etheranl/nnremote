<p align="center">
  <img src="../assets/logo/nnremote-wordmark.svg" alt="NNRemote Logo" width="420" />
</p>

<p align="center">
  <strong>Pilotez vos ordinateurs à distance — aussi fluide que si vous étiez devant l'écran.</strong><br/>
  4K / 120fps gratuit · Fenêtres d'applications individuelles · Connexion par QR code · 100% privé
</p>

<p align="center">
  <a href="../README.md">English</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.ru.md">Русский</a> ·
  <strong>Français</strong>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/Version-v0.1.0-38BDF8?style=flat-square" alt="Version" /></a>
  <a href="../CHANGELOG.md"><img src="https://img.shields.io/badge/Changelog-v0.1.0-34D399?style=flat-square" alt="Changelog" /></a>
  <img src="https://img.shields.io/badge/Plateformes-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="Plateformes" />
</p>

---

## Pourquoi choisir NNRemote ?

La plupart des logiciels de bureau à distance imposent un compromis frustrant : les solutions commerciales brident la 4K et la fluidité derrière un abonnement et font transiter vos données par leurs serveurs, tandis que les outils gratuits restent souvent lourds ou saccadés dès que le Wi-Fi faiblit.

**NNRemote** réunit le meilleur des deux mondes, sans compromis :

- **Réactivité immédiate, même en Wi-Fi instable ou en 5G** — L'encodage matériel GPU garde une image nette pendant que souris et clavier empruntent une voie prioritaire (`0,41 µs`). En cas de perte de paquets, la correction instantanée récupère **99 % des images à 5 % de perte** sans attendre de retransmission.
- **Ouvrez une seule application, pas tout l'écran** — Affichez n'importe quelle fenêtre de votre Mac ou PC comme une fenêtre native indépendante (avec sa propre icône dans la barre des tâches sous Windows), côte à côte avec vos apps locales.
- **4K / 120fps gratuit et illimité** — Qualité matérielle H.264 / HEVC complète, sans abonnement, sans limite de durée et sans compte à créer.
- **Scannez un QR code et c'est connecté** — Affichez un QR code à usage unique sur l'ordinateur, scannez-le depuis votre téléphone ou navigateur, puis reconnectez-vous en un clic par la suite.
- **100 % privé par conception** — Connexion directe via votre Wi-Fi/LAN, votre réseau Tailscale ou votre propre relais auto-hébergé. Aucun cloud commercial ne voit votre écran ni votre presse-papiers.
- **Multilingue dès le lancement** — **English, 简体中文, Русский et Français** sur les 5 plateformes, détecté automatiquement selon la langue du système et modifiable à tout moment.

---

## Comparatif avec les solutions populaires

<p align="center">
  <img src="../assets/charts/competitor-comparison.svg" alt="Comparatif NNRemote" width="100%" />
</p>

<p align="center">
  <img src="../assets/charts/perf-vs-competitors.svg" alt="Comparatif performances NNRemote" width="100%" />
</p>

| Critère | **NNRemote** | RustDesk | UURemote | Moonlight |
| --- | :---: | :---: | :---: | :---: |
| **4K / 120fps** | **✅ Gratuit** | ✅ Gratuit | 💰 Abonnement | ✅ Gratuit |
| **Fenêtre par application** | **✅ Natif** | ❌ Plein écran | 🟡 Mini-vue | ❌ Plein écran |
| **Sans cloud / Auto-hébergé** | **✅ Contrôle total** | ✅ Auto-hébergé | ❌ Cloud imposé | 🟡 LAN / VPN |
| **Isolation LAN / Tailscale** | **✅ Fail-closed** | 🟡 Manuel | ❌ Non | 🟡 LAN seul |
| **Résilience Wi-Fi (0-RTT)** | **✅ RS-FEC** | 🟡 Baisse FPS | ✅ Propriétaire | 🟡 Basique LAN |
| **QR sans compte** | **✅ QR unique** | 🟡 ID + mot de passe | ❌ Compte requis | 🟡 Code PIN |
| **Poids de l'app** | **✅ 18 Mo** | 🟡 Lourd (Flutter) | 🟡 Lourd | ✅ Léger |
| **Navigateur sans install** | **✅ WebRTC** | 🟡 Config requise | ❌ App requise | ❌ App requise |

---

## Performances mesurées

Tous les chiffres proviennent directement du binaire release (`nn-cli`) et sont reproductibles sur votre propre machine.

<p align="center">
  <img src="../assets/charts/perf-benchmarks.svg" alt="Performances mesurées NNRemote" width="100%" />
</p>

<details>
<summary><strong>Afficher les mesures techniques détaillées (nn-cli)</strong></summary>

| Benchmark (`target/release/nn-cli`) | Résultat | Détails |
| --- | --- | --- |
| Première connexion chiffrée (`bench-perf`) | **5,17 ms** | Handshake 1-RTT + RFC 9266 `tls-exporter` |
| Voie express souris (`bench-perf`) | **0,41 µs/appel** (`2,44M ops/s`) | **153,6× plus rapide** que JSON RPC (`62,9 µs`) |
| Voie express clavier/clics (`bench-perf`) | **0,02 µs/appel** (`63,7M ops/s`) | **4 006,6× plus rapide**, `10 000/10 000` livrés |
| Latence contrôle sous charge (`bench-d3`) | **p50 0,31 ms · p95 1,61 ms** | Flux `340,1 Mbps`, `0` image corrompue |
| Réparation de 5 paquets perdus (`bench-fec`) | **44,8 µs/image** (`523,4 Mo/s`) | 0 % perte : `0,3 µs` (`88,7 Go/s`) |
| Récupération 0-RTT (5 % / 10 % / rafale 4) | **99 % / 96 % / 100 %** | Sans FEC : `25 % / 10 % / 0 %` |

</details>

---

## Comment ça fonctionne

<p align="center">
  <img src="../assets/charts/architecture-pipeline.svg" alt="Architecture NNRemote" width="100%" />
</p>

- **3 modes de confidentialité réseau** : Wi-Fi + Tailscale (par défaut), Tailscale uniquement (`Fail-Closed`) ou Internet via votre propre relais [`deploy/iroh-relay.toml`](../deploy/iroh-relay.toml).
- **Les 5 plateformes natives** : **macOS**, **Windows**, **iOS**, **Android** et **Web Viewer** (WebRTC H.264 standard sans installation via `str0m`).

---

## Télécharger

Téléchargez les binaires prêts à l'emploi depuis **[GitHub Releases](https://github.com/etheranl/nnremote/releases/latest)** (notes de version : [`CHANGELOG.md`](../CHANGELOG.md)) :

| Plateforme | Fichier | Prérequis |
| --- | --- | --- |
| **macOS** | `NNRemote-v0.1.0-macos-arm64.dmg` / `.zip` | Apple Silicon, macOS 14+ |
| **Windows** | `NNRemote-v0.1.0-windows-x64.exe` / `.zip` | Windows 10 2004+ / 11 (x64) |
| **Android** | `NNRemote-v0.1.0-android-universal.apk` | Android 8.0+ |
| **Web / Linux** | `nn-web-v0.1.0-linux-x64.tar.gz` | Passerelle navigateur WebRTC |
| **Empreintes** | `SHA256SUMS.txt` | `sha256sum -c SHA256SUMS.txt` |

---

## Compilation depuis les sources

```bash
# macOS (Apple Silicon, macOS 14+)
./apps/macos/package-app.sh release && open apps/macos/dist/NNRemote.app

# Web Viewer (sans installation)
cargo run --release -p nn-web -- --bind 127.0.0.1:8420

# Reproduire les tests et benchmarks
cargo test --workspace
cargo run --release -p nn-cli -- bench-perf
cargo run --release -p nn-cli -- bench-d3 --congestion bbr3
cargo run --release -p nn-cli -- bench-fec
```

Architecture détaillée : [`docs/ARCHITECTURE.md`](ARCHITECTURE.md).

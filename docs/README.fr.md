<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../assets/logo/nnremote-wordmark-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="../assets/logo/nnremote-wordmark-light.svg" />
    <img src="../assets/logo/nnremote-wordmark-light.svg" alt="NNRemote" width="420" />
  </picture>
</p>

<p align="center">
  <strong>Pilotez vos ordinateurs à distance — aussi fluide que si vous étiez devant l'écran.</strong><br/>
  4K / 120fps gratuit · Fenêtres d'applications individuelles · Traversée NAT P2P auto · QR code
</p>

<p align="center">
  <a href="../README.md">English</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.ru.md">Русский</a> ·
  <strong>Français</strong>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/Version-v0.2.0-38BDF8?style=flat-square" alt="Version" /></a>
  <a href="../CHANGELOG.md"><img src="https://img.shields.io/badge/Changelog-v0.2.0-34D399?style=flat-square" alt="Changelog" /></a>
  <img src="https://img.shields.io/badge/Plateformes-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="Plateformes" />
  <a href="../LICENSE-MIT"><img src="https://img.shields.io/badge/Licence-MIT%20%2F%20Apache--2.0-94A3B8?style=flat-square" alt="Licence" /></a>
</p>

---

## Aperçu de l'interface

Interface native en verre dépoli à double panneau sur macOS (et interface native Win32 sur Windows) — simple dès le premier lancement, avec tous les réglages avancés dans les Préférences.

<table>
  <tr>
    <td align="center" width="50%">
      <img src="../site/assets/nnremote-macos-light.png" alt="NNRemote macOS Mode Clair" width="100%" /><br/>
      <sub><b>Mode clair</b> — Partagez cet ordinateur à gauche, connectez-vous à droite</sub>
    </td>
    <td align="center" width="50%">
      <img src="../site/assets/nnremote-macos-dark.png" alt="NNRemote macOS Mode Sombre" width="100%" /><br/>
      <sub><b>Mode sombre</b> — QR code à usage unique, hôtes enregistrés et diagnostic NAT</sub>
    </td>
  </tr>
</table>

---

## Pourquoi choisir NNRemote ?

La plupart des logiciels de bureau à distance imposent un compromis frustrant : les solutions commerciales brident la 4K et la fluidité derrière un abonnement et font transiter vos données par leurs serveurs, tandis que les outils gratuits restent souvent lourds ou saccadés dès que le Wi-Fi faiblit.

**NNRemote** réunit le meilleur des deux mondes, sans compromis :

- **Réactivité immédiate, même en Wi-Fi instable ou en 5G** — Pipeline GPU zero-copy, voie express dédiée à la souris (`0,35 µs`) et correction SIMD GF(256) RS-FEC (ARM NEON / x86 SSSE3) qui récupère **99 % des images à 5 % de perte** (jusqu'aux images 4K de `216 Ko`) sans attente de retransmission.
- **Ouvrez une seule application, pas tout l'écran** — Affichez n'importe quelle fenêtre de votre Mac ou PC comme une fenêtre native indépendante (avec sa propre icône dans la barre des tâches sous Windows), côte à côte avec vos apps locales.
- **4K / 120fps gratuit** — Accélération matérielle H.264 et HEVC sans compte ni limite de temps.
- **Traversée NAT P2P automatique prête à l'emploi** — Le mode **Auto P2P Hole-Punch** par défaut établit des connexions directes (LAN, IPv6, Tailscale, UDP + UPnP/NAT-PMP) avec bascule chiffrée de bout en bout uniquement si nécessaire. Basculez à tout moment vers `LAN + Tailscale`, `Tailscale uniquement` ou votre propre relais auto-hébergé.
- **Contrôles d'affichage pro** — Mise à l'échelle **Windows DPI en direct** (`100 %`–`300 %`), changement et adaptation automatique de résolution avec restauration à la déconnexion, affichage GPU **Fit / Fill / 1:1**, limites de FPS (`30/60/120`) et de débit.
- **Audio, fichiers et accès sans surveillance** — **Audio système stéréo 48 kHz** sans pilote virtuel, transfert de fichiers chiffré par glisser-déposer vérifié par BLAKE3, barre de menus / zone de notification, démarrage automatique, service Windows écran de verrouillage / UAC et reconnexion automatique.
- **Multilingue dès le lancement** — **English, 简体中文, Русский et Français** sur les 5 plateformes.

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
| **P2P Auto / Auto-hébergé** | **✅ Les deux intégrés** | ✅ Auto-hébergé | ❌ Cloud imposé | 🟡 LAN / VPN |
| **Isolation LAN / Tailscale** | **✅ Fail-closed** | 🟡 Manuel | ❌ Non | 🟡 LAN seul |
| **Résilience Wi-Fi (0-RTT)** | **✅ SIMD RS-FEC** | 🟡 Baisse FPS | ✅ Propriétaire | 🟡 Basique LAN |
| **QR sans compte** | **✅ QR unique** | 🟡 ID + mot de passe | ❌ Compte requis | 🟡 Code PIN |
| **Poids du téléchargement** | [Taille des fichiers](https://github.com/etheranl/nnremote/releases/tag/v0.2.0) | 🟡 ~30 Mo (Flutter) | 🟡 ~113 Mo | 🟡 ~75 Mo (Qt) |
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
| Première connexion chiffrée (`bench-perf`) | **4,47 ms** | Handshake 1-RTT + RFC 9266 `tls-exporter` |
| Voie express souris (`bench-perf`) | **0,35 µs/appel** (`2,82M ops/s`) | **201× plus rapide** que JSON RPC (`71,3 µs`) |
| Voie express clavier/clics (`bench-perf`) | **0,01 µs/appel** (`95,5M ops/s`) | **6 807× plus rapide**, `10 000/10 000` livrés |
| Latence contrôle sous charge (`bench-d3`) | **p50 0,31 ms · p95 1,61 ms** | Flux `340,1 Mbps`, `0` image corrompue |
| Réparation SIMD de 5 paquets perdus (`bench-fec`) | **8,9 µs/image** (`2,64 Go/s`) | Encodage `4,6 µs` (`5,12 Go/s`) ; 0 % perte : `0,9 µs` |
| Image 4K 128 Ko (rafale de 25 paquets perdus) | **210,4 µs** (`594 Mo/s`) | **100 %** récupéré en 0-RTT à 5 % et 10 % de perte |

</details>

---

## Comment ça fonctionne

<p align="center">
  <img src="../assets/charts/architecture-pipeline.svg" alt="Architecture NNRemote" width="100%" />
</p>

- **4 modes réseau** : Auto P2P Hole-Punch (par défaut), Wi-Fi + Tailscale (`Fail-Closed`), Tailscale uniquement (`Fail-Closed`) ou votre propre relais auto-hébergé ([`deploy/relay/README.md`](../deploy/relay/README.md)).
- **Les 5 plateformes natives** : **macOS**, **Windows**, **iOS**, **Android** et **Web Viewer** (WebRTC H.264 standard sans installation via `str0m`).

---

## Télécharger (`v0.2.0`)

[Tous les fichiers v0.2.0](https://github.com/etheranl/nnremote/releases/tag/v0.2.0) et [notes de version](../CHANGELOG.md).

| Plateforme | Fichier | Prérequis |
| --- | --- | --- |
| **macOS** | [`NNRemote-v0.2.0-macos-arm64.dmg`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-macos-arm64.dmg) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-macos-arm64.zip) | Apple Silicon, macOS 14+ |
| **Windows (Installeur)** | [`NNRemote-v0.2.0-windows-x64-setup.exe`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-windows-x64-setup.exe) | Windows 10 2004+ / 11 (x64) + service UAC |
| **Windows (Portable)** | [`NNRemote-v0.2.0-windows-x64.exe`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-windows-x64.exe) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-windows-x64.zip) | Exécutable autonome sans installation |
| **Android** | [`NNRemote-v0.2.0-android-universal.apk`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/NNRemote-v0.2.0-android-universal.apk) | Android 8.0+ (`arm64-v8a` &amp; `x86_64`) |
| **Web / Linux &amp; macOS** | [`nn-web-v0.2.0-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/nn-web-v0.2.0-linux-x64.tar.gz) / [`macos-arm64`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/nn-web-v0.2.0-macos-arm64.tar.gz) | Passerelle navigateur WebRTC |
| **Empreintes** | [`SHA256SUMS.txt`](https://github.com/etheranl/nnremote/releases/download/v0.2.0/SHA256SUMS.txt) | `sha256sum -c SHA256SUMS.txt` |

Sous **Windows**, consultez la version et le commit dans **Paramètres → Mises à jour**.

> [!IMPORTANT]
> **Android v0.1.0** utilise une clé temporaire. La désinstallation efface les données locales. Notez vos réglages et assurez-vous de pouvoir refaire le jumelage. Désinstallez l’ancienne version, installez la v0.2.0 et jumelez à nouveau vos appareils.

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
cargo run --release -p nn-cli -- bench-fec --frames 300 --frame-kb 24
```

Documentation : [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) · [`deploy/relay/README.md`](../deploy/relay/README.md) · Licence : [MIT](../LICENSE-MIT) / [Apache-2.0](../LICENSE-APACHE).

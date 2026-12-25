# Self-Hosted NNRemote Relay (60-Second Setup)

Deploy your own private `iroh-relay` + STUN NAT hole-punching node on any $3/month VPS.
End-to-end TLS 1.3 QUIC encryption stays between your devices — even your own relay server can **never** decrypt your screen, audio, keyboard, or files.

## Quick Start / 1 分钟部署

1. Point a DNS `A` (and optional `AAAA`) record (e.g. `relay.example.com`) to your VPS IP.
2. Open firewall ports: **TCP 80**, **TCP 443**, and **UDP 3478** (STUN).
3. Start with Docker Compose:

```bash
cd deploy/relay
cp .env.example .env
# Edit .env and set RELAY_DOMAIN=relay.example.com
docker compose up -d
```

Caddy automatically provisions and renews a Let's Encrypt HTTPS certificate.

## Use in NNRemote / 客户端配置

1. Select **Self-Hosted Internet Relay (WAN)** / **自建公网打洞/中继** in NNRemote on both macOS and Windows.
2. Enter `https://relay.example.com` in the **Relay URL** box.
3. Click **Start Host** — NNRemote will punch direct UDP P2P through NAT whenever possible and fall back cleanly to your encrypted relay when behind symmetric corporate firewalls.

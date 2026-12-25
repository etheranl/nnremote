# Public Release Signing & Distribution Guide (macOS + Windows)

`.github/workflows/release.yml` ships ready for **zero-warning public distribution** out of the box.
Without signing secrets, releases still succeed (ad-hoc signed on macOS, unsigned on Windows for personal/internal testing). Adding the repository secrets below turns on full Apple Notarization and Windows Authenticode automatically on the next `v*` tag push.

## 1. macOS Developer ID + Apple Notarization (Eliminates Gatekeeper Warning)

Add these 6 secrets under **GitHub Repo → Settings → Secrets and variables → Actions**:

| Secret | Description |
| --- | --- |
| `MACOS_CERT_P12_BASE64` | Base64-encoded `.p12` export of your **Developer ID Application** certificate (`base64 -i cert.p12 \| pbcopy`) |
| `MACOS_CERT_PASSWORD` | Password used when exporting `.p12` |
| `APPLE_SIGNING_IDENTITY` | Exact identity name, e.g. `Developer ID Application: Your Name (TEAMID1234)` |
| `APPLE_ID` | Apple Developer account email |
| `APPLE_TEAM_ID` | 10-character Apple Developer Team ID |
| `APPLE_APP_SPECIFIC_PASSWORD` | App-Specific Password from `appleid.apple.com` |

When present, CI automatically signs `NNRemote.app` with Hardened Runtime + secure timestamp, submits `NNRemote-vX.Y.Z-macos-arm64.dmg` to `xcrun notarytool --wait`, and staples the notarization ticket to both `.dmg` and `.app`.

## 2. Windows Authenticode Signing (Eliminates Defender SmartScreen Warning)

Add these 2 secrets in GitHub Actions Secrets:

| Secret | Description |
| --- | --- |
| `WINDOWS_CERT_PFX_BASE64` | Base64-encoded `.pfx` EV/OV Code Signing certificate (or Azure Trusted Signing export) |
| `WINDOWS_CERT_PASSWORD` | Password for the `.pfx` certificate |

When present, CI signs both the formal NSIS installer (`NNRemote-vX.Y.Z-windows-x64-setup.exe`) and the portable binary (`NNRemote-vX.Y.Z-windows-x64.exe`) with SHA-256 + RFC 3161 DigiCert timestamping.

## 3. Self-Hosted Public Relay (Optional)

See [`deploy/relay/README.md`](../deploy/relay/README.md) to spin up a private `iroh-relay` + automatic Let's Encrypt HTTPS endpoint in 60 seconds.

# Public Release Signing and Distribution

The release workflow requires a stable Android signing key. Without additional desktop signing credentials, it emits an ad hoc signed macOS app and unsigned Windows packages.

## Android APK signing

The first APK signed with the release key is `v0.1.1`. The `v0.1.0` debug APK must be uninstalled before installing it. Uninstallation clears local data, so make sure you can pair again first.

Set these GitHub Actions repository secrets for the existing signing identity.

| Secret | Description |
| --- | --- |
| `ANDROID_KEYSTORE_BASE64` | Base64-encoded encrypted PKCS#12 keystore containing the `nnremote` private key |
| `ANDROID_KEYSTORE_PASSWORD` | Password shared by the keystore and the private key |

Keep a protected offline backup of the keystore and store the password separately. Reuse this key for updates to `dev.nnremote.android`. Never commit the private key or password. Increment `versionCode` for every Android release and match `versionName` to the release tag without the leading `v`.

The build job creates an unsigned, optimized APK. A separate job checks the package, version, build type and both native libraries before signing. Only the signing step receives the secrets. The workflow checks the signed APK against this certificate SHA-256 fingerprint before publication.

```text
ebae728254aaf405b1a4c00df5b79b9dce56fbd8c644527aed6bdc9f103a55fb
```

To verify a downloaded APK, run `apksigner verify --verbose --print-certs NNRemote-v0.1.1-android-universal.apk` and compare the signer certificate SHA-256 digest above. The APK file checksum in `SHA256SUMS.txt` changes with each build.

## macOS Developer ID and Apple notarization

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

## Windows Authenticode signing

Add these 2 secrets in GitHub Actions Secrets:

| Secret | Description |
| --- | --- |
| `WINDOWS_CERT_PFX_BASE64` | Base64-encoded `.pfx` EV/OV Code Signing certificate (or Azure Trusted Signing export) |
| `WINDOWS_CERT_PASSWORD` | Password for the `.pfx` certificate |

When present, CI signs both the formal NSIS installer (`NNRemote-vX.Y.Z-windows-x64-setup.exe`) and the portable binary (`NNRemote-vX.Y.Z-windows-x64.exe`) with SHA-256 + RFC 3161 DigiCert timestamping.

## Self-Hosted Public Relay (Optional)

See [`deploy/relay/README.md`](../deploy/relay/README.md) to spin up a private `iroh-relay` + automatic Let's Encrypt HTTPS endpoint in 60 seconds.

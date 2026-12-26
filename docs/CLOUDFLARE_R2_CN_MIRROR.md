# Cloudflare R2 China-Friendly Download Mirror Setup (5-Minute Guide)

This guide enables **zero-egress-fee, login-free, China-accessible direct downloads**, an **auto-OS-detecting download portal (`site/index.html`)**, and **fast in-app update checks (`latest.json`)** via **Cloudflare R2** — with **no ICP filing required** and **zero manual uploads**.

Once configured, every `v*` tag push (or manual `workflow_dispatch` on `Release NNRemote`) automatically uploads:

- `https://<your-domain>/` → Auto-OS-detect 4-language download page (`site/index.html`)
- `https://<your-domain>/latest.json` → Lightweight update manifest (replaces slow `api.github.com` calls in China)
- `https://<your-domain>/releases/vX.Y.Z/*` → All macOS / Windows / Android / Linux / iOS binaries + `SHA256SUMS.txt`

---

## Step 1 — Create an R2 Bucket & Connect a Custom Domain

1. Log in to the [Cloudflare Dashboard](https://dash.cloudflare.com/) → **R2 Object Storage** → **Create bucket**.
   - Example bucket name: `nnremote-releases` (Location: **Asia-Pacific (APAC)** recommended for mainland China latency).
2. Open the bucket → **Settings** → **Public access** → **Custom Domains** → **Connect Domain**.
   - Enter a subdomain on any domain managed in your Cloudflare DNS (e.g. `dl.yourdomain.com`).
   - *(Tip: Avoid `*.r2.dev` for public distribution — `r2.dev` is rate-limited and frequently throttled in mainland China; a custom domain on Cloudflare is free and significantly faster.)*
3. **Make the root URL `/` serve `/index.html` automatically** (1-minute Cloudflare Rule):
   - In Cloudflare Dashboard, open your domain (`yourdomain.com`) → **Rules** → **Transform Rules** → **Rewrite URL** → **Create rule**:
     - **Rule name**: `NNRemote R2 Root Index`
     - **When incoming requests match**: Custom filter expression:
       ```
       (http.host eq "dl.yourdomain.com" and http.request.uri.path eq "/")
       ```
     - **Path → Rewrite to → Static**: `/index.html`
     - Save & Deploy!
   - *(Optional CORS header if you also host the download page on a separate Cloudflare Pages domain: under Bucket → Settings → CORS Policy, allow `GET` from `*`.)*

---

## Step 2 — Create a Scoped R2 API Token

1. In Cloudflare Dashboard → **R2 Object Storage** → **Manage R2 API Tokens** → **Create API token**.
2. Permissions: **Object Read & Write** scoped strictly to your `nnremote-releases` bucket.
3. Copy the generated credentials:
   - **Account ID** (visible on the R2 overview right sidebar)
   - **Access Key ID**
   - **Secret Access Key**

---

## Step 3 — Add 4 Secrets + 1 Variable in GitHub

In your GitHub repository → **Settings → Secrets and variables → Actions**:

### Repository Secrets (`Secrets` tab)
| Secret Name | Value |
| --- | --- |
| `R2_ACCOUNT_ID` | Your 32-char Cloudflare Account ID |
| `R2_ACCESS_KEY_ID` | R2 API Token Access Key ID |
| `R2_SECRET_ACCESS_KEY` | R2 API Token Secret Access Key |
| `R2_BUCKET` | Bucket name (e.g. `nnremote-releases`) |

### Repository Variables (`Variables` tab)
| Variable Name | Value |
| --- | --- |
| `R2_PUBLIC_BASE_URL` | Your public HTTPS base URL with **no trailing slash**, e.g. `https://dl.yourdomain.com` |

> **Why a Variable instead of a Secret for `R2_PUBLIC_BASE_URL`?**
> Because it is a public download URL that `release.yml` also injects at compile time (`NNREMOTE_R2_BASE_URL`) into macOS and Windows binaries so in-app **Check Updates** hits your fast `https://dl.yourdomain.com/latest.json` first and only falls back to `api.github.com` if unreachable.

---

## Step 4 — Publish `v0.1.1` to R2 Immediately (No New Tag Needed!)

1. Open GitHub → **Actions** → **Release NNRemote (All Platforms)** → **Run workflow**.
2. Enter tag `v0.1.1` → **Run workflow**.
3. Wait for completion (~15 min). All artifacts (including the formal Windows NSIS Setup Installer `NNRemote-v0.1.1-windows-x64-setup.exe`), `latest.json`, and `index.html` will go live at `https://dl.yourdomain.com/`!

---

## Cost & Abuse Safety

- **Storage**: First **10 GB/month free** (a full multi-platform NNRemote release is ~130 MB — enough for 70+ versions free).
- **Bandwidth (Egress)**: **$0 / forever** on Cloudflare R2 — even if a release goes viral or gets scraped, you will never receive a surprise traffic bill.
- **Private Repo Compatible**: Even while the GitHub repository stays `private`, external users can download binaries freely from `https://dl.yourdomain.com/` without a GitHub account.

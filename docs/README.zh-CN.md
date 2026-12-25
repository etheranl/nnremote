<p align="center">
  <img src="../assets/logo/nnremote-wordmark.svg" alt="NNRemote Logo" width="420" />
</p>

<p align="center">
  <strong>随时随地操控你的电脑——像坐在屏幕前一样顺滑跟手。</strong><br/>
  免费 4K / 120fps · 单应用独立窗口 · 扫码免账号配对 · 100% 隐私自控
</p>

<p align="center">
  <a href="../README.md">English</a> ·
  <strong>简体中文</strong> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.fr.md">Français</a>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC-v0.1.0-38BDF8?style=flat-square" alt="最新版本" /></a>
  <a href="../CHANGELOG.md"><img src="https://img.shields.io/badge/%E6%9B%B4%E6%96%B0%E6%97%A5%E5%BF%97-CHANGELOG-34D399?style=flat-square" alt="更新日志" /></a>
  <img src="https://img.shields.io/badge/%E5%85%A8%E4%BA%94%E7%AB%AF-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="全五端支持" />
  <img src="https://img.shields.io/badge/%E5%BC%80%E6%BA%90%E5%8D%8F%E8%AE%AE-MIT%20%2F%20Apache--2.0-94A3B8?style=flat-square" alt="开源协议" />
</p>

---

## 为什么选择 NNRemote？

市面上的远程控制软件往往让人两难：商业远控免费版把画质锁死在 1080p/30fps、强制登录账号且流量经第三方云端；而不少开源工具客户端臃肿，一到 Wi-Fi 抖动或 5G 弱网就掉帧卡顿。

**NNRemote** 让普通用户不用再做取舍：

- **跟手如本地，弱网也不卡** — 全链路显卡硬件加速，键鼠走独立极速通道（鼠标响应仅 `0.41 µs`）；Wi-Fi / 5G 丢包时自动瞬时纠错，**5% 丢包下 99% 画面免重传直出**，彻底告别一卡一顿。
- **只打开你要用的那一个软件，不必铺满整块屏幕** — 把远端 Mac 或 Windows 上的单个应用窗口“拎”出来，直接当成本地独立窗口并排办公（Windows 侧甚至拥有独立任务栏图标）。
- **永久免费 4K / 120fps，零付费墙** — 硬件级 H.264 / HEVC 超清画质，不限画质、不限帧率、不限时长、无需注册账号。
- **扫一下二维码就能连** — 电脑端一键弹出一次性二维码，手机或浏览器扫一扫即可配对，之后每次打开一键秒连，再也不用背设备码和密码。
- **100% 隐私由你掌控** — 支持局域网直连、系统 Tailscale 加密直连，或自己部署轻量中继，不经任何第三方商业云服务器。
- **内置多语言，开箱即懂** — 全五端支持 **English、简体中文、Русский、Français**，默认自动跟随系统语言，随时可在界面内一键切换。

---

## 与主流远控软件对比

<p align="center">
  <img src="../assets/charts/competitor-comparison.zh-CN.svg" alt="NNRemote 与主流远控软件对比图" width="100%" />
</p>

<p align="center">
  <img src="../assets/charts/perf-vs-competitors.zh-CN.svg" alt="NNRemote 与 RustDesk、网易UU远程、Moonlight 性能横评图" width="100%" />
</p>

| 核心体验 | **NNRemote** | RustDesk | 网易 UU 远程 | Moonlight |
| --- | :---: | :---: | :---: | :---: |
| **4K / 120fps 高刷** | **✅ 永久免费** | ✅ 免费 | 💰 付费会员 | ✅ 免费 |
| **单应用独立窗口** | **✅ 原生支持** | ❌ 仅整屏 | 🟡 悬浮小窗 | ❌ 仅整屏 |
| **无商业云 / 可自建** | **✅ 完全自控** | ✅ 支持自建 | ❌ 仅官方云 | 🟡 仅局域网 |
| **局域网 / Tailscale 隔离** | **✅ 硬件级隔离** | 🟡 手动配置 | ❌ 不支持 | 🟡 仅局域网 |
| **弱网抗丢包（0-RTT）** | **✅ RS-FEC 纠错** | 🟡 降帧降码率 | ✅ 商业协议 | 🟡 偏重局域网 |
| **免账号扫码配对** | **✅ 一次性二维码** | 🟡 设备码+密码 | ❌ 需登录账号 | 🟡 4 位 PIN |
| **安装包体量** | **✅ 18 MB 原生** | 🟡 偏重 (Flutter) | 🟡 较重 | ✅ 轻量 |
| **浏览器免安装直连** | **✅ 标准 WebRTC** | 🟡 需额外配置 | ❌ 需装客户端 | ❌ 需装客户端 |

> **与 TailRemote 相比**：NNRemote 继承了 TailRemote 的零拷贝低延迟硬编硬解思路，同时补齐了单应用独立窗口、弱网 0-RTT RS-FEC 纠错、全五端原生客户端以及自建公网中继能力。

---

## 实测速度与弱网表现

以下全部指标均由真实 Release 程序实测得出，你可以在自己电脑上运行 `nn-cli` 一键复现：

<p align="center">
  <img src="../assets/charts/perf-benchmarks.zh-CN.svg" alt="NNRemote 实测性能图表" width="100%" />
</p>

<details>
<summary><strong>展开查看详细技术压测数据（nn-cli 一键可复现）</strong></summary>

| 压测项（`target/release/nn-cli`） | 实测结果 | 说明 |
| --- | --- | --- |
| 首次加密建连耗时（`bench-perf`） | **5.17 ms** | 单 RTT 流水线握手 + RFC 9266 通道绑定 |
| 极速鼠标移动（`bench-perf`） | **0.41 µs/次**（`244 万 ops/s`） | 较传统 JSON RPC 等 ACK（`62.9 µs`）提速 **153.6×** |
| 极速按键/点击流（`bench-perf`） | **0.02 µs/次**（`6369 万 ops/s`） | 提速 **4,006.6×**，`10,000 / 10,000` 零丢失 |
| 无锁视频广播（`bench-perf`） | **0.11 µs/帧**（`938 万 fps`） | `Arc` 零拷贝多窗口共享 |
| 多窗满载下控制回显（`bench-d3`） | **p50 0.31 ms · p95 1.61 ms** | `340.1 Mbps` 满载并发，孤立 P 帧 `0`（零花屏） |
| 局域网 0% 丢包快速路径（`bench-fec`） | **0.3 µs/帧**（`88.7 GB/s`） | 系统码零计算开销 |
| 突发连续丢 5 包修复速度（`bench-fec`） | **44.8 µs/帧**（`523.4 MB/s`） | GF(256) Cauchy 100% 字节精确还原 |
| 5% / 10% 随机与连续丢 4 包恢复率 | **99% / 96% / 100% 0-RTT** | 无 FEC 时仅 `25% / 10% / 0%` |

</details>

---

## 工作原理一览

<p align="center">
  <img src="../assets/charts/architecture-pipeline.zh-CN.svg" alt="NNRemote 系统架构流水线" width="100%" />
</p>

- **三档直观隐私模式**：
  1. **局域网 + Tailscale（默认推荐）** — 仅走局域网与 Tailscale 加密通道，绝不外泄公网。
  2. **仅 Tailscale 模式** — 严格锁死系统 Tailscale 网卡，未开启即自动拒连（Fail-Closed）。
  3. **自建公网打洞 / 中继** — 跨网 P2P 直连优先，受限网络自动切到你自己的 [`deploy/iroh-relay.toml`](../deploy/iroh-relay.toml)。
- **贴心的日常隐私与安全保护**：
  - **单向信任**：你连过别人的电脑，对方也绝对无法反向连回你的电脑。
  - **剪贴板自动防密码泄露**：自动跳过密码管理器标记的敏感条目（支持 macOS / Windows / Android 13+）。
  - **断线不卡键**：意外断网时，被控端自动释放所有按下的快捷键。

---

## 全五端原生支持

| 平台 | 亮点体验 |
| --- | --- |
| **macOS** ([`apps/macos`](../apps/macos)) | SwiftUI 原生界面 + `ScreenCaptureKit` 多窗采集 + `VideoToolbox` 硬编硬解 + Metal 零拷贝渲染（签名整包仅 **18 MB**）。 |
| **Windows** ([`apps/windows`](../apps/windows)) | 原生 Win32 + `WGC/DXGI` + 显卡 GPU 硬件 NV12（省 62.5% PCIe 带宽）+ `Media Foundation` + 独立窗口与独立任务栏图标。 |
| **iOS** ([`apps/ios`](../apps/ios)) | SwiftUI + `VideoToolbox` + Metal 零拷贝 + 相机扫二维码 + 直触/触控板切换 + 蓝牙键盘 + `ReplayKit`。 |
| **Android** ([`apps/android`](../apps/android)) | Kotlin + Rust JNI + `MediaCodec` 零拷贝渲染 + 离线扫码 + `MediaProjection` 共享屏幕 + 无障碍远控手势。 |
| **Web** ([`crates/nn-web`](../crates/nn-web)) | 浏览器免安装直连（纯 Rust `str0m` 标准 WebRTC H.264）— 支持扫码、粘贴二维码截图或打开 `#ticket=` 链接即连。 |

---

## 下载安装包（开箱即用）

前往 **[GitHub Releases 下载最新安装包与校验文件](https://github.com/etheranl/nnremote/releases/latest)**，完整版本变更记录见 [`CHANGELOG.md`](../CHANGELOG.md)：

| 平台 | 安装包文件 | 系统要求 |
| --- | --- | --- |
| **macOS** | [`NNRemote-v0.1.0-macos-arm64.dmg`](https://github.com/etheranl/nnremote/releases/latest)（或 `.zip`） | Apple Silicon，macOS 14+ |
| **Windows** | [`NNRemote-v0.1.0-windows-x64.exe`](https://github.com/etheranl/nnremote/releases/latest)（或 `.zip`） | Windows 10 2004+ / 11 (x64) |
| **Android** | [`NNRemote-v0.1.0-android-universal.apk`](https://github.com/etheranl/nnremote/releases/latest) | Android 8.0+（含 `arm64-v8a` / `x86_64`） |
| **Web / Linux** | [`nn-web-v0.1.0-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/latest) | 浏览器免安装网关（Linux x64 / macOS） |
| **iOS** | [`NNRemote-v0.1.0-ios-core-arm64.tar.gz`](https://github.com/etheranl/nnremote/releases/latest) | iOS 17+（用 Xcode 打开 `apps/ios/project.yml` 签名） |
| **校验文件** | [`SHA256SUMS.txt`](https://github.com/etheranl/nnremote/releases/latest) | `sha256sum -c SHA256SUMS.txt` |

> **自动发版流程**：推送任意语义化版本号 Tag（如 `git tag -a v0.2.0 -m "v0.2.0" && git push origin v0.2.0`），GitHub Actions 会自动编译全平台安装包、生成 `SHA256SUMS.txt` 并读取 `CHANGELOG.md` 发布对应版本。

---

## 从源码构建

### macOS（Apple Silicon，macOS 14+）
```bash
./apps/macos/package-app.sh release
open apps/macos/dist/NNRemote.app
```

### Windows（Windows 10 2004+ / Windows 11 x64）
```powershell
.\apps\windows\build.ps1
.\apps\windows\dist\NNRemote.exe
```

### Web 浏览器（电脑与手机免装客户端）
```bash
cargo run --release -p nn-web -- --bind 127.0.0.1:8420
```

### iOS / Android & 自建中继
```bash
./apps/ios/build-ios.sh aarch64-apple-ios-sim debug
./apps/android/build-android.sh
cd deploy && docker compose up -d
```

### 一键复现性能压测
```bash
cargo test --workspace
cargo run --release -p nn-cli -- bench-perf
cargo run --release -p nn-cli -- bench-d3 --congestion bbr3
cargo run --release -p nn-cli -- bench-fec
```

完整协议与架构细节请参见 [`docs/ARCHITECTURE.md`](ARCHITECTURE.md)。

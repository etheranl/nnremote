<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../assets/logo/nnremote-wordmark-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="../assets/logo/nnremote-wordmark-light.svg" />
    <img src="../assets/logo/nnremote-wordmark-light.svg" alt="NNRemote" width="420" />
  </picture>
</p>

<p align="center">
  <strong>随时随地操控你的电脑——像坐在屏幕前一样顺滑跟手。</strong><br/>
  免费 4K / 120fps · 单应用独立窗口 · 自动公网 P2P 打洞 · 扫码免账号配对
</p>

<p align="center">
  <a href="../README.md">English</a> ·
  <strong>简体中文</strong> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.fr.md">Français</a>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC-v0.1.1-38BDF8?style=flat-square" alt="最新版本" /></a>
  <a href="../CHANGELOG.md"><img src="https://img.shields.io/badge/%E6%9B%B4%E6%96%B0%E6%97%A5%E5%BF%97-CHANGELOG-34D399?style=flat-square" alt="更新日志" /></a>
  <img src="https://img.shields.io/badge/%E5%85%A8%E4%BA%94%E7%AB%AF-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="全五端支持" />
  <a href="../LICENSE-MIT"><img src="https://img.shields.io/badge/%E5%BC%80%E6%BA%90%E5%8D%8F%E8%AE%AE-MIT%20%2F%20Apache--2.0-94A3B8?style=flat-square" alt="开源协议" /></a>
</p>

---

## 界面预览

macOS 原生毛玻璃双栏界面（Windows 同步采用原生轻量控件）——开箱即用、零冗余干扰，同时把画质、缩放、网络打洞等进阶能力收纳在偏好设置中。

<table>
  <tr>
    <td align="center" width="50%">
      <img src="../site/assets/nnremote-macos-light.png" alt="NNRemote macOS 浅色模式" width="100%" /><br/>
      <sub><b>浅色模式</b> — 左侧共享本机，右侧一键直连或粘贴连接码</sub>
    </td>
    <td align="center" width="50%">
      <img src="../site/assets/nnremote-macos-dark.png" alt="NNRemote macOS 深色模式" width="100%" /><br/>
      <sub><b>深色模式</b> — 一次性二维码配对、已配对设备与实时 NAT 路径诊断</sub>
    </td>
  </tr>
</table>

---

## 为什么选择 NNRemote？

市面上的远程控制软件往往让人两难：商业远控免费版把画质锁死在 1080p/30fps、强制登录账号且流量经第三方云端；而不少开源工具安装包臃肿，一到 Wi-Fi 抖动或 5G 弱网就掉帧卡顿。

**NNRemote** 让普通用户和极客都不用再做取舍：

- **跟手如本地，弱网也不卡** — 全链路显卡硬件零拷贝加速，键鼠走独立最高优先级通道（鼠标派发仅 `0.35 µs`）；内置 ARM NEON / x86 SSSE3 SIMD GF(256) RS-FEC，Wi-Fi / 5G 丢包时瞬时数学还原，**5% 丢包下 99% 画面免重传直出**（支持高达 `216 KiB` 的 4K 级大帧）。
- **只打开你要用的那一个软件，不必铺满整块屏幕** — 把远端 Mac 或 Windows 上的单个应用窗口“拎”出来，直接当成本地独立窗口并排办公（Windows 侧甚至拥有独立任务栏图标）。
- **免费 4K / 120fps** — 原生 H.264 与 HEVC 硬件加速，无需注册账号，使用时长不限。
- **开箱即连，免配置公网 P2P 打洞** — 默认「**自动公网打洞**」模式优先走局域网 / IPv6 / Tailscale / UDP NAT 穿透（支持 UPnP / NAT-PMP 自动端口映射与固定 UDP 端口），仅在极端对称型 NAT 下自动加密中继保通；也随时可切回严格隔离的私有网络模式。
- **对标 Parsec / UU 远程的显示与画面控制** — 支持实时切换远端 **Windows DPI 缩放倍率**（`100%`–`300%`）、实时**分辨率切换与自动匹配本机分辨率**（断连自动恢复原分辨率与缩放）、**等比适应 / 铺满裁切 / 1:1 原始像素** GPU 缩放，以及实时帧率（`30/60/120fps`）与码率上限调节。
- **完整日常无人值守体验** — 零虚拟声卡驱动的 **48 kHz 立体声系统音频**、拖拽即传的 BLAKE3 校验**加密文件传输**、macOS 菜单栏常驻与开机自启、Windows 系统托盘与**锁屏/UAC 管理员弹窗 SYSTEM 服务**，以及断网无感自动重连。
- **扫一下二维码就能连，隐私完全自控** — 电脑端一键弹出一次性二维码，手机或浏览器扫一扫即可配对，之后一键秒连。单向零信任隔离、剪贴板自动跳过密码管理器敏感内容。
- **内置四国语言，开箱即懂** — 全五端支持 **English、简体中文、Русский、Français**，默认跟随系统语言，随时一键切换。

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
| **公网打洞 / 自建中继** | **✅ 两者内置** | ✅ 支持自建 | ❌ 仅官方云 | 🟡 仅局域网 |
| **局域网 / Tailscale 隔离** | **✅ 硬件级隔离** | 🟡 手动配置 | ❌ 不支持 | 🟡 仅局域网 |
| **弱网抗丢包（0-RTT）** | **✅ SIMD RS-FEC** | 🟡 降帧降码率 | ✅ 商业协议 | 🟡 偏重局域网 |
| **远程缩放与分辨率匹配** | **✅ 断连自动还原** | 🟡 基础支持 | ✅ 会员/部分 | 🟡 手动配置 |
| **免账号扫码配对** | **✅ 一次性二维码** | 🟡 设备码+密码 | ❌ 需登录账号 | 🟡 4 位 PIN |
| **下载安装包体量** | [查看实际包大小](https://github.com/etheranl/nnremote/releases/tag/v0.1.1) | 🟡 约 30 MB (Flutter) | 🟡 约 113 MB | 🟡 约 75 MB (Qt) |
| **浏览器免安装直连** | **✅ 标准 WebRTC** | 🟡 需额外配置 | ❌ 需装客户端 | ❌ 需装客户端 |

> **博采 TailRemote 与 UU 远程之长**：NNRemote 继承了 TailRemote 的零拷贝低延迟硬编硬解路线，并补齐了单应用独立窗口、Parsec 风格公网打洞与显示控制、SIMD 弱网 0-RTT RS-FEC 纠错以及全五端原生客户端。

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
| 首次加密建连耗时（`bench-perf`） | **4.47 ms** | 单 RTT 流水线握手 + RFC 9266 通道绑定 |
| 极速鼠标移动（`bench-perf`） | **0.35 µs/次**（`282 万 ops/s`） | 较传统 JSON RPC 等 ACK（`71.3 µs`）提速 **201×** |
| 极速按键/点击流（`bench-perf`） | **0.01 µs/次**（`9546 万 ops/s`） | 提速 **6,807×**，`10,000 / 10,000` 零丢失 |
| 无锁视频广播（`bench-perf`） | **0.03 µs/帧**（`3499 万 fps`） | `Arc` 零拷贝多窗口共享 |
| 多窗满载下控制回显（`bench-d3`） | **p50 0.31 ms · p95 1.61 ms** | `340.1 Mbps` 满载并发，孤立 P 帧 `0`（零花屏） |
| 局域网 0% 丢包快速路径（`bench-fec`） | **0.9 µs/帧**（`25.2 GB/s`） | 系统码零 GF 计算开销 |
| 24 KiB 帧 SIMD 编码 / 5 包修复（`bench-fec`） | **4.6 µs**（`5.12 GB/s`）/ **8.9 µs**（`2.64 GB/s`） | ARM NEON `vqtbl1q_u8` / x86 SSSE3 `pshufb` |
| 128 KiB 4K 大帧 25 包突发修复（`bench-fec`） | **210.4 µs**（`594 MB/s`） | 5% / 10% 丢包下 **100%** 0-RTT 恢复（上限 216 KiB） |
| 5% / 10% 随机与连续丢 4 包恢复率 | **99% / 96% / 100% 0-RTT** | 无 FEC 时仅 `27% / 10% / 0%` |

</details>

---

## 工作原理与四档网络模式

<p align="center">
  <img src="../assets/charts/architecture-pipeline.zh-CN.svg" alt="NNRemote 系统架构流水线" width="100%" />
</p>

- **四档清晰可控的网络隐私模式**：
  1. **自动公网 P2P 打洞（默认推荐）** — 局域网 / IPv6 / Tailscale / UDP NAT 打洞全自动直连（内置 UPnP/NAT-PMP 端口映射、可选固定 UDP 端口与实时 NAT 诊断），严苛网络自动加密中继保通，普通人零配置上手。
  2. **仅局域网 + Tailscale（Fail-Closed）** — 严格限制在内网与 Tailscale 通道，绝不触碰任何公网中继。
  3. **仅 Tailscale（Fail-Closed）** — 严格锁死系统 Tailscale 网卡，未开启即自动拒连。
  4. **自建公网中继** — 直连优先，受限网络仅回落到你自己部署的私有中继（见 [`deploy/relay/README.md`](../deploy/relay/README.md) 一键 Docker + Caddy HTTPS 套件）。
- **贴心的日常安全与防泄露设计**：
  - **单向零信任**：你连过别人的电脑，对方绝对无法反向连回你的电脑。
  - **剪贴板自动防密码泄露**：自动跳过密码管理器标记的敏感条目（macOS / Windows / Android 13+）。
  - **断线自动松键**：网络中断时被控端立即释放所有按下的修饰键与快捷键，绝不卡键。

---

## 全五端原生支持

| 平台 | 亮点体验 |
| --- | --- |
| **macOS** ([`apps/macos`](../apps/macos)) | SwiftUI 毛玻璃双栏界面、菜单栏常驻与开机自启、`ScreenCaptureKit`（静止零编码跳帧 + 48 kHz 系统音频）、脱离主线程单遍 `VideoToolbox` 硬解、零拷贝 `MetalVideoView`。 |
| **Windows** ([`apps/windows`](../apps/windows)) | 原生 Win32 + 系统托盘 + 锁屏/UAC 管理员弹窗 SYSTEM 服务；全 GPU 显存零拷贝管线（`WGC/DXGI -> D3D11VideoProcessor -> 3 槽 VRAM NV12 环 -> MFCreateDXGISurfaceBuffer -> 硬件 MFT`）；实时 DPI 缩放与分辨率匹配；单应用独立窗口与独立任务栏图标。 |
| **iOS** ([`apps/ios`](../apps/ios)) | SwiftUI + 单遍 `VideoToolbox` + Metal 零拷贝 + 相机扫二维码 + 直触/触控板切换 + 蓝牙键盘 + `ReplayKit`。 |
| **Android** ([`apps/android`](../apps/android)) | Kotlin + Rust JNI + R8 瘦身 + `MediaCodec` 零拷贝渲染 + 离线扫码 + `MediaProjection` 共享屏幕 + 无障碍远控手势。 |
| **Web** ([`crates/nn-web`](../crates/nn-web)) | 浏览器免安装直连（纯 Rust `str0m` 标准 WebRTC H.264）— 支持扫码、粘贴二维码截图或打开 `#ticket=` 链接即连，支持 Fit/Fill/1:1 与实时显示设置。 |

---

## 下载安装包（开箱即用）

查看 [v0.1.1 全部下载](https://github.com/etheranl/nnremote/releases/tag/v0.1.1) 和 [版本说明](../CHANGELOG.md)。

| 平台 | 安装包文件 | 系统要求 |
| --- | --- | --- |
| **macOS（Apple Silicon）** | [`NNRemote-v0.1.1-macos-arm64.dmg`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-macos-arm64.dmg) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-macos-arm64.zip) | Apple Silicon，macOS 14+ |
| **Windows（正式安装器）** | [`NNRemote-v0.1.1-windows-x64-setup.exe`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64-setup.exe) | Windows 10 2004+ / 11 (x64)，支持安装锁屏/UAC 服务 |
| **Windows（便携单文件）** | [`NNRemote-v0.1.1-windows-x64.exe`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64.exe) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64.zip) | 绿色免安装，双击即用 |
| **Android** | [`NNRemote-v0.1.1-android-universal.apk`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-android-universal.apk) | Android 8.0+（含 `arm64-v8a` / `x86_64`） |
| **Web 网关（Linux / macOS）** | [`nn-web-v0.1.1-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/nn-web-v0.1.1-linux-x64.tar.gz) / [`macos-arm64`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/nn-web-v0.1.1-macos-arm64.tar.gz) | 浏览器免安装 WebRTC 网关 |
| **CLI 命令行工具** | [`nn-cli-v0.1.1-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/nn-cli-v0.1.1-linux-x64.tar.gz) / [`macos-arm64`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/nn-cli-v0.1.1-macos-arm64.tar.gz) | 性能压测、NAT 诊断与无头测试 |
| **iOS 核心 SDK** | [`NNRemote-v0.1.1-ios-core-arm64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-ios-core-arm64.tar.gz) | iOS 17+ · 核心库，App 需从源码构建 |
| **校验文件** | [`SHA256SUMS.txt`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/SHA256SUMS.txt) | `sha256sum -c SHA256SUMS.txt` |

**Windows** 可在「设置 → 更新」确认当前运行的版本号和提交编号。

> [!IMPORTANT]
> **Android v0.1.0** 使用临时签名，无法覆盖安装新版。卸载会清除本地数据，请先记下设置，确认能重新配对，再卸载旧版、安装 v0.1.1 并重新配对。

> 发版前请同步各端版本号，按[签名指南](PUBLIC_RELEASE_SIGNING.md)配置签名。推送对应版本标签后，GitHub Actions 会构建各端发布包、生成 `SHA256SUMS.txt` 并发布。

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

### iOS / Android &amp; 一键自建公网中继
```bash
./apps/ios/build-ios.sh aarch64-apple-ios-sim debug
./apps/android/build-android.sh
cd deploy/relay && cp .env.example .env && docker compose up -d
```

### 一键复现性能压测
```bash
cargo test --workspace
cargo run --release -p nn-cli -- bench-perf
cargo run --release -p nn-cli -- bench-d3 --congestion bbr3
cargo run --release -p nn-cli -- bench-fec --frames 300 --frame-kb 24
cargo run --release -p nn-cli -- bench-fec --frames 200 --frame-kb 128
```

---

## 进阶文档与开源协议

- [完整架构与协议规范](ARCHITECTURE.md)
- [一键部署自建公网中继（Docker + Caddy 自动 HTTPS）](../deploy/relay/README.md)
- [Cloudflare R2 国内免登录边缘加速镜像指南](CLOUDFLARE_R2_CN_MIRROR.md)
- [Apple 公证与 Windows 代码签名发布指南](PUBLIC_RELEASE_SIGNING.md)
- [版本变更日志](../CHANGELOG.md)

本项目采用 **[MIT](../LICENSE-MIT)** 或 **[Apache-2.0](../LICENSE-APACHE)** 双开源协议，可任选其一使用。

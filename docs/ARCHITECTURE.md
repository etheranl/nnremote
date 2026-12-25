# nnremote 架构设计文档（v2 · 原生闭环优先定稿）

> **定位**：吸收 **OpenUU（单应用独立窗口 + 全桌面 + Rust 核心 + 多路穿透）** 与 **TailRemote（极简低延迟硬编管线 + 实测选型 + 零商业云绑定）** 的核心优势，打造跨平台、开源、零信任、支持 **LAN / Tailscale / 自建 P2P 打洞与中继** 的现代远程控制软件。
>
> **总路线（路线 3 · 原生优先闭环）**：首期聚焦 **macOS + Windows 双向原生 QUIC**（精简 2–3 Crate + 单 `iroh::Endpoint` + 自建 `iroh-relay`），优先把双端连通、安全隔离、低延迟画质与单窗口交互打磨到生产级；**免安装 Web 端**（Host 内置薄 `str0m` 标准 WebRTC Video Track）作为后续按需立项的独立阶段，首期保持 0 行 WebRTC 运行时代码，仅维持清晰的内部编码访问单元边界。

---

## 1. 设计目标、核心原则与首期边界

### 1.1 核心目标（v1 强保证）
1. **双模式桌面体验**：
   - **单应用窗口模式（Single-App Mode）**：按明确授权范围投射远端单个窗口/应用（独立原生窗口与尺寸同步），配合越界右键菜单伴随浮层；
   - **全桌面模式（Full Desktop Mode）**：一键切换整屏桌面，满足跨进程弹窗、系统设置等场景。
2. **三网合一与硬策略隔离**：
   - 统一支持 **LAN 直连**、**系统 Tailscale 直连**、**自建 P2P 打洞（Iroh magicsock）与自建 `iroh-relay` 兜底**；
   - 网络策略由强约束状态机在绑定、发现、候选交换与出站套接字层强制执行，绝不静默越界外联。
3. **可量化的低延迟与稳定参考链**：
   - 采集 → 编码前最新帧合并 → 硬件编码（`H.264 8-bit` 必选互通底线，双端试建升档 `HEVC`）→ 闭合 GOP 分段单向流 → 硬件解码 → GPU 渲染；
   - 严格区分四段式延迟口径（见 §5.2），以真机实测与损伤回归为验收准绳，不做模糊口号承诺。
4. **严格方向性零信任安全**：
   - 永久 32 字节 Ed25519 公钥（`EndpointId`）为唯一全局身份根；
   - 物理分离「出站已知主机表」与「入站授权控制表」，杜绝同进程双向反向接管风险。

### 1.2 明确后置项（非 v1 必达，须独立门禁通过后再立项）
- **免安装 Web 端（Host 内置薄 `str0m` 标准 WebRTC Video Track + 可信 HTTPS 入口 + 独立 `coturn`）**：原生双端稳定后按需立项（严禁做公网明文转码网关破坏 E2E）。
- **Phase 4 可选增强模块**：
  - `64×64` 分块无损文字补帧（Text Refinement，首版先实测高码率/4:4:4 效果）；
  - macOS 多进程独立 Dock/`Cmd+Tab` 代理 Helper（首版采用单主进程多原生 `NSWindow`）；
  - 双端无头虚拟屏（macOS 私有 `CGVirtualDisplay` SPI / Windows WHQL 签名 `IddCx` 驱动）；
  - Windows Session 0 锁屏 / `Winlogon` UAC 特权代理服务；
  - 独立 `tsnet` Go 插件与 9 位设备码公开目录（配合 `RFC 9266 tls-exporter` 绑定标准 `SPAKE2`）。

---

## 2. 系统全景架构

单台桌面设备可同时作为被控端（Host）与控制端（Controller）运行，但入站与出站信任表、会话生命周期及输入租约严格隔离。首期只需自建单 HTTPS/443 端口的 `iroh-relay` 即可完成跨 NAT 协助打洞与中继兜底，无需强制部署公网协调目录。

```mermaid
flowchart TB
    subgraph Host["被控端 Host (macOS / Windows)"]
        CAP["原生采集与窗口树<br/>macOS: ScreenCaptureKit + AX<br/>Win: WGC / DXGI + Win32"]
        PRE["编码前最新帧合并<br/>(GPU 表面仅留原生适配器)"]
        ENC["硬件编码 (H.264 8-bit 底线 / 协商 HEVC)<br/>VideoToolbox / MFT·NVENC·AMF·QSV"]
        AUD["音频与剪贴板<br/>CoreAudio Tap / Win11 20348+ Loopback"]
        CORE_H["nn-core (Rust)<br/>Identity / ACL / InputLease / Closed-GOP / Single iroh::Endpoint"]

        CAP --> PRE --> ENC --> CORE_H
        CAP <--> CORE_H
        AUD <--> CORE_H
    end

    subgraph Net["单 iroh::Endpoint 三档策略传输层 (ALPN: nnremote/1)"]
        P1["模式 1 · TailnetOnly<br/>显式绑定 tailnet 接口 + Egress 白名单守卫"]
        P2["模式 2 · LanAndTailnet<br/>许可 LAN mDNS + tailnet，禁用公网组件"]
        P3["模式 3 · AllowSelfHostedWan<br/>LAN + tailnet + 自建 iroh-relay 协助打洞/兜底"]
        RELAY["自建 iroh-relay (单 443 端口)<br/>端到端 TLS 1.3 加密，中继不可见明文"]

        P3 -.打洞协助 / 对称 NAT 兜底.-> RELAY
    end

    subgraph Controller["原生控制端 Controller (macOS / Windows)"]
        CORE_C["nn-core (Rust · C-ABI 窄接口)<br/>QUIC 多流解复用 / 订阅恢复 / 会话代管理"]
        DEC["硬件解码<br/>VideoToolbox / MF·D3D11VA"]
        UI["原生多窗口壳<br/>多 NSWindow / Win32 AppUserModelID<br/>+ 越界菜单伴随窗 + 0ms 本地硬件光标"]

        CORE_C --> DEC --> UI
    end

    CORE_H <== "单一已提交 QUIC 连接 (noq / iroh)" ==> P1
    CORE_H <== "单一已提交 QUIC 连接 (noq / iroh)" ==> P2
    CORE_H <== "单一已提交 QUIC 连接 (noq / iroh)" ==> P3
    P1 <==> CORE_C
    P2 <==> CORE_C
    P3 <==> CORE_C
    RELAY <== "E2E QUIC over WSS" ==> CORE_C
```

---

## 3. 核心子系统详细设计

### 3.1 统一网络层：单 `iroh::Endpoint` 与三档硬隔离策略

放弃首期并行维护 `quinn`、`iroh`、`tsnet` 三套异构传输栈。**每个设备进程当前只激活 1 种网络策略与 1 个单 `iroh::Endpoint`（`iroh 1.7.0` / `noq 1.7.0`，ALPN: `nnremote/1`）**，启动与重建均注入同一持久化 Ed25519 设备密钥。

#### 三档网络策略矩阵（全链路强制执行）

| 策略档位 | 允许的绑定与发现 | 严格禁止的行为 | 异常与收紧处理 |
| :--- | :--- | :--- | :--- |
| **`TailnetOnly`**<br>仅系统 Tailscale | 仅显式绑定系统 Tailscale 网卡/源地址（`100.64.0.0/10`、`fd7a:115c:a1e0::/48`）；寻址仅接受 tailnet IP / MagicDNS | 禁用默认双栈通配绑定、LAN mDNS、端口映射、公网发现、自建 `iroh-relay` 与一切非 tailnet 目标 | 系统 Tailscale 掉线或策略收紧时，**立即停用旧 Endpoint 并中断不合规会话**（注：系统 Tailscale 自身底层仍可能使用其 DERP / Peer Relay，属系统 VPN 行为） |
| **`LanAndTailnet`**<br>局域网 + Tailscale | 仅在获准私网/tailnet 接口显式绑定并启用受限 mDNS（`iroh-mdns`）与已知私网/tailnet 候选 | 禁用公网注册、公网地址查询、自建 `iroh-relay` 与公网 IP 拨号 | 策略切换为更严档位时，先停旧 Endpoint 再按新策略重建 |
| **`AllowSelfHostedWan`**<br>允许自建公网 | 允许 LAN + tailnet + 用户显式配置的自建 `iroh-relay`（`RelayMap`）与按需自建目录 | 禁用第三方公共默认 Relay / 公共 DNS 发现；对端发来的候选或票据**绝不能放宽本地策略** | Relay 走独立带宽预算（`RelayBudget`），切回直连时仅更新遥测与码率预算，不破坏会话代 |

#### 针对 `iroh 1.7.0` / `noq 1.7.0` 底层行为的硬约束
1. **`presets::Minimal` 不等于自动网络隔离**：默认构建器仍保留双栈通配绑定，`addr_filter` 仅管发布不管连接内候选交换，且 `iroh 1.7.0` 会忽略 `max_remote_nat_traversal_addresses(0)`。因此受限模式下必须：① 清除默认 IP 传输并按许可源地址显式绑定；② 在底层自定义 UDP Socket 的 `send_to` 出口实施 **目标地址网段白名单守卫（Egress Guard）**，凡越界目标地址在用户态直接拒绝发送（返回 `PermissionDenied`），确保零越界探测包出机。
2. **拥塞控制与双后端回退门禁**：`noq 1.7.0` 默认 `CUBIC`，支持通过拥塞控制工厂配置 `BBR3` 实测对照。**仅当** Phase 0 双平台真机验证证明单 `iroh::Endpoint` 无法满足强隔离/接口绑定或尾延迟预算，且同条件裸 `quinn` 能解决该项时，才引入「`quinn`（LAN/TS）+ `iroh`（公网）」互斥双后端（每会话仍仅提交 1 条业务连接，跨栈显式重建会话代，不做跨栈连接迁移）。
3. **中继协议边界**：`iroh-relay` 通过 HTTPS/WSS 承载原生 QUIC 包，**绝不能**充当浏览器 WebRTC 的 TURN 中继；未来立项 Web 端若承诺严格对称 NAT 兜底，必须另行部署标准 `coturn`。

---

### 3.2 身份、方向性信任与带外配对协议

1. **全局唯一身份根（Ed25519 `EndpointId`）**：
   - 设备首次启动在系统安全存储（macOS Keychain / Windows DPAPI / 0600 密钥文件）生成持久化 Ed25519 密钥对，**完整 32 字节公钥（`EndpointId`）**为跨所有路径的唯一信任索引（短码仅作 UI 展示，永不作为索引或校验依据）。
2. **物理隔离双向信任表（防同进程反向接管）**：
   - `known_remote_hosts`（出站表）：记录本机主动连接过的远端 Host 的完整 `EndpointId`、备注与允许的直连/Relay 寻址提示。
   - `authorized_controllers`（入站表）：记录获准连入控制本机的 Controller 的完整 `EndpointId`、**细粒度权限掩码**（`view` / `input` / `window_manage` / `audio` / `clipboard_read` / `clipboard_write` / `file_transfer`）、有效期与即时撤销标志。
   - **硬不变量**：禁止从 `known_remote_hosts` 推断入站授权；即便复用双向连接，任何反向控制请求都必须独立核对入站表与桌面输入租约。
3. **首连配对主路：可信带外一次性签名邀请（Out-of-Band Pairing Ticket）**：
   - Host 在本地界面/CLI 生成一次性高熵邀请票据（支持二维码或文本复制导入），字段包含：`version`、`host_endpoint_id`、`one_time_secret (256-bit)`、`expires_at`、`granted_scopes`、`allowed_addrs`（直连 IP:Port / 自建 `RelayUrl`）。
   - 凭据不经公开目录、不入日志；Controller 凭票据拨号并完成 TLS 1.3 握手后，校验 `conn.remote_id() == host_endpoint_id`，通过 `HelloAuth` 提交经 `RFC 9266 tls-exporter`（`conn.export_keying_material`）派生的通道绑定证明；Host 校验通过后**原子核销**一次性票据，双方落盘对应方向的持久化信任记录。
   - **无人值守重连**：首次配对落盘后，个人设备重连直接凭持久化 `EndpointId` 寻址并校验双向授权，无需 9 位设备码或公开目录。
   - *(按需后置)* 9 位临时协助码仅作定位辅路，须配套严格限速目录与基于 `RFC 9266 tls-exporter` 通道绑定的标准 `SPAKE2`（RFC 9382），绝不使用裸 Argon2id 做网络认证。

---

### 3.3 线协议定界、QUIC 流分配与会话不变量

#### 线协议定界（`nn-core::proto`）
- **版本与能力协商**：ALPN `nnremote/1` 标识不兼容主版本；首条控制流 `Hello` 协商次版本、编解码能力向量、最大消息字节上限（默认控制消息 `<= 1 MiB`、单帧视频 `<= 8 MiB`）与会话代号；**首版禁用 0-RTT 业务数据**。
- **显式流定界**：QUIC 流为无边界字节流，每条流以 1 字节 `StreamKind` 开头，所有消息均采用 `u32(big-endian length) + payload`（或固定长度二进制视频/音频帧头 + payload）定界，超限即按协议错误中止连接。
- **全作用域代号**：严格区分 `session_epoch`（会话连接代）、`window_epoch`（窗口生命周期代）、`geometry_epoch`（布局几何代）、`codec_config_gen`（编码参数集代）与 `input_seq`（输入序号）。

#### QUIC 逻辑通道规划

| 通道类型 | QUIC 承载 | 承载内容与调度规则 |
| :--- | :--- | :--- |
| **Control Stream** | Bidirectional Reliable（最高优先级） | `Hello` / 鉴权 / 授权变更、窗口树快照与增量、几何回执、光标形状与显隐、心跳、链路遥测与能力协商 |
| **Input Stream** | Bidirectional Reliable（最高优先级） | 物理键、快捷键、本地 IME 提交文本、鼠标按键/拖拽边界/滚轮（**点击与拖拽内联携带精确坐标与 `geometry_epoch`**） |
| **Cursor Pos Datagram** | Unreliable Datagram | **仅在只读旁观态或 Pointer-Lock 相对捕获态启用**，携带单调序号只保留最新值；主控单窗口交互态不发送下行位置流 |
| **Video Segment Stream** | Unidirectional Reliable（每窗口每个闭合 GOP 一条流） | 以 `VPS/SPS/PPS + IDR` 开始的闭合 GOP 分段；正常切段用 `FIN`，过期/卡顿流用 `RESET_STREAM` 中止，接收端按段号淘汰迟到旧数据 |
| **Popup Overlay Stream** | Unidirectional Reliable（受限面积与带宽） | 越界右键菜单/Tooltip 的带版本透明位图更新与关闭事件（绑定 `parent_window_epoch`、`geometry_epoch`、相对坐标与层级） |
| **Audio Stream** | Unidirectional / Datagram（独立队列） | 48 kHz 立体声 Opus，携带与视频同源单调时钟 `pts_us`，按毫秒控制抖动目标与上限 |
| **Clipboard & File** | Bidirectional Reliable（最低权重让行） | 剪贴板预告/按需分块拉取、文件分块传输（受发送缓冲水位与 Pacer 限速，绝不挤占控制与输入预算） |

#### 最小会话状态机不变量

| 阶段 | 允许动作 | 强制不变量 |
| :--- | :--- | :--- |
| **1. 寻址与握手** | 按当前网络策略过滤候选、建立 QUIC 连接、核对 `remote_id` | 未完成双向授权前不返回窗口列表、不启动采集、不接受任何输入 |
| **2. 授权与提交** | 校验一次性邀请或入站 ACL，协商版本/能力，原子提交唯一业务连接 | 每个逻辑会话**仅有 1 条已提交业务连接**；每个交互桌面**最多 1 个限时 Input Lease** |
| **3. 已连接** | 窗口树增量、按需订阅编码流、输入与剪贴板交互 | 所有帧、浮层、点击按 `session_epoch` + `window_epoch` + `geometry_epoch` 严格匹配 |
| **4. 换路与恢复** | 同 Iroh 连接内换路只更新遥测与预算；跨连接重建则冻结旧代、重验身份权限、递增 `session_epoch` | 旧代迟到消息全部丢弃；**未确认的非幂等输入绝不自动重放**；恢复时重拉窗口快照与新 IDR |
| **5. 撤销与关闭** | 本地一键断开或撤销权限立即生效 | 先阻断新输入并释放所有按下按键，再停采集回调、清理状态、关闭连接（幂等可重入） |

---

### 3.4 低延迟媒体流水线与参考链保护

```mermaid
flowchart LR
    A["GPU 原生采集<br/>(IOSurface / ID3D11Texture2D)"] --> B["编码前最新帧合并<br/>(仅替换未入编码器的原始帧)"]
    B --> C["硬件编码器<br/>H.264 8-bit 必选 / 协商 HEVC<br/>(禁止 B 帧，无 Intra Refresh 承诺)"]
    C --> D["不可变 EncodedAccessUnit<br/>(引用计数/可释放自有缓冲)<br/>含 config_gen / pts / 依赖标记"]
    D --> E["按订阅者隔离队列<br/>闭合 GOP 单向流 + HoL 熔断<br/>+ 冷却降码率 IDR 恢复"]
    E --> F["控制端硬解<br/>VideoToolbox / MF·D3D11VA<br/>+ Device-Lost 自愈"]
```

关键工程规则：
1. **绝不在编码后盲覆写 P 帧**：关闭 B 帧不意味着 P 帧可随意丢弃；原始帧合并严格发生在**采集与编码器之间**。编码产出标记为不可变 `EncodedAccessUnit`（记录窗口代、配置代、帧号、`pts_us`、是否随机接入 IDR、依赖标记；依赖未知一律视为不可丢）。
2. **闭合 GOP 恢复与防 IDR 雪崩**：每个订阅者独立维护解码状态与发送滞留水位。一旦发生流内队头阻塞或滞留超过 `max(25 ms, 1.5 * srtt)`，停止转发后续依赖帧，对旧流发送 `RESET_STREAM`，并由统一调度者先下调码率、合并多订阅者刷新请求，经冷却窗口限频后输出新的 `参数集 + IDR` 闭合 GOP 流。
3. **编解码能力协商与并发预算**：双方在 `Hello` 交换试建验证后的真实编解码能力向量（含色彩空间、位深、HDR→SDR 变换）；**`H.264 8-bit` 为跨平台强制互通底线**，HEVC（8-bit Main / 10-bit Main10 分开表示）仅在双方均试建通过时优选。多窗口/多订阅者并发硬编数量通过**运行时试建 + 活跃焦点池调度**动态控制（不硬编码驱动会话数上限），仅在配置与带宽预算相容时共享编码输出，异构冲突默认拒绝或经主控确认切至公共档，绝不静默劣化主控画质。
4. **跨语言表面寿命与设备自愈**：原始 GPU 表面严格留在 macOS Swift / Windows 原生适配器内，同步 C-ABI 借用指针仅在回调返回前有效，进入异步 Rust 队列的压缩帧采用引用计数或自有缓冲；遇到 `DXGI_ERROR_DEVICE_REMOVED` / `kVTInvalidSessionErr` 时立即停发、作废旧代回调、重建编解码与渲染资源并请求新 IDR，绝不保留冻结画面继续接受点击。

---

### 3.5 单应用窗口、输入租约、光标、音频与剪贴板规约

1. **单窗口作用域与焦点边界**：
   - 协议显式区分 `ShareScope::{SingleWindow, App, Display}`；维护带 `window_epoch` 的窗口树（owner、模态阻塞、层级、最小化/受保护状态），绝不裸按同 PID 合并窗口。
   - **明确契约**：单应用投射与被控机本地桌面共享前台焦点（不支持“后台静默无焦点点按”）；控制端操作窗口时由 Host 自动取消最小化并激活置顶，本地用户抢回焦点时 Host 立即感知并暂停远端盲投。
2. **单桌面限时 Input Lease 与防卡键**：
   - 每个本地交互桌面同一时刻仅授予 1 个带租期（心跳保活）的输入所有者；每次注入校验 `(session_epoch, window_epoch, geometry_epoch, actual_foreground)`，任一不匹配则拒绝注入并返回原因。
   - 维护本会话已按下的键盘修饰键与鼠标键集合；**在切窗、抢焦点、断链、租约超时、锁屏或撤权瞬间 100% 自动合成 KeyUp / ButtonUp**。
   - 严格区分物理键扫描码、快捷键映射与本地 IME 组合提交文本（一次文字输入仅有单一提交者，避免中文拼音与提交结果重复输入）。
3. **拖拽几何与越界菜单浮层**：
   - 拖拽边框时控制端先本地 GPU 缩放预览，由 Host 实际完成调整后返回 `WindowGeometryAck(geometry_epoch, actual_logical_size, actual_pixel_size, content_insets)` 再原子切换布局代；编码像素宽高按 **16 像素对齐** 配合 `visible_rect` 裁剪，杜绝奇数宽高硬编报错与跨 DPI 偏移。
   - 右键菜单 / Tooltip 等超出父窗口边界的小浮层不单开硬件编码器、不重建父窗分辨率，先验证归属后经轻量 `Popup Overlay Stream` 传输带版本的透明位图（限制面积与带宽），由客户端不抢焦点的伴随浮层窗按相对坐标叠加；无法确定归属或跨越安全边界（如受保护系统弹窗）时暂停单窗输入并引导用户切整屏或降为只读。
4. **独立光标通道（Phase 1/2 纳入）**：
   - **单窗口主控态**：被控端在平台支持时剥离视频内光标（macOS `SCStreamConfiguration.showsCursor = false` / Windows WGC `IsCursorCaptureEnabled = false`），下行仅通过可靠控制消息同步光标形状、热点与显隐，控制端直接设置本地 **0ms 原生 OS 硬件光标（`NSCursor` / `HCURSOR`）**，严禁回传 `(x,y)` 画软件光标引入 1 RTT 延迟；当平台无法可靠剥离时自动保留视频内光标并停用叠加。
   - **只读旁观态 / Pointer-Lock 相对捕获态**：按需开启下行最新值位置 Datagram。
5. **进程音频与剪贴板安全**：
   - **音频**：macOS 14.2+ 使用 `CoreAudio Process Tap`（或 SCK 按应用过滤）；Windows 进程树回环最低基线为 **Build `20348+`（Windows 11 / Server 2022）**——Windows 10（`1904x`）单窗口模式**默认静音**（禁止静默回退整机系统混音导致隐私泄露），须用户显式授权才允许整机音频；同应用多窗口按去重 PID 单实例采音，异常退出自动恢复本地静音状态。
   - **剪贴板**：读写分方向授权；事件含 `(source_endpoint_id, epoch, content_sha256)` 配合本地系统变更计数防回环；命中系统隐私标记（macOS `org.nspasteboard.ConcealedType` / Windows `ExcludeClipboardContentFromMonitorProcessing`）时整项静默跳过且不发预告；图片或 `> 64 KiB` 内容采用「元数据预告 + 粘贴时按需分块拉取（Offer/Pull）」。

---

## 4. 极简 Monorepo 目录设计（2–3 Crate 起步）

遵循「职责边界在模块内清晰隔离，编译单元不过早碎化」原则，首期仅建 **2 个 Crate**（后续有公网目录或独立信令需求再增 `crates/nn-coord`）：

```text
nnremote/
├── Cargo.toml                     # Rust Workspace（首期仅 nn-core + nn-cli）
├── crates/
│   ├── nn-core/                   # 核心库（内部按严格模块边界隔离）
│   │   └── src/
│   │       ├── identity.rs        # 永久 Ed25519 EndpointId、方向性信任库、带外邀请票据
│   │       ├── proto.rs           # ALPN、流类型、显式定界帧编解码、代号与上限校验
│   │       ├── policy.rs          # 三档网络策略（TailnetOnly / LanAndTailnet / AllowSelfHostedWan）与 Egress Guard
│   │       ├── transport.rs       # 单 iroh::Endpoint 管理、显式绑定、路径遥测与连接生命周期
│   │       ├── session.rs         # 会话提交点、SessionEpoch、InputLease、权限鉴权状态机
│   │       ├── media.rs           # 能力协商、不可变 EncodedAccessUnit、闭合 GOP 队列与恢复调度
│   │       └── ffi.rs             # 窄 C-ABI 同步/可释放句柄导出（Phase 1 接入原生壳时启用）
│   └── nn-cli/                    # Phase 0 诊断、配对演练、跨 NAT 连通与回放压测 CLI
├── apps/
│   ├── macos/                     # Phase 1：Swift/AppKit + ScreenCaptureKit + VideoToolbox + Metal
│   └── windows/                   # Phase 2：Win32 + WGC/DXGI + MF/D3D11VA + AppUserModelID
├── deploy/                        # 自建 iroh-relay Docker Compose / 配置模板
└── docs/
    └── ARCHITECTURE.md            # 本文档
```

---

## 5. 分阶段路线、Phase 0 四天门禁与推翻条件

### 5.1 Phase 0 冻结前最小门禁（3–5 天，硬证据不齐不冻结 v1 协议）

| 阶段 | 验证主题 | 必须拿到的实机硬证据 |
| :--- | :--- | :--- |
| **D1** | **身份、信任隔离与协议定界** | 双端带外邀请配对、重启保持同一 `EndpointId`、半包/粘包/超限测试；验证 100% 拒绝未授权反向控制、只读输入、已撤销重连、重放/过期邀请及旧代输入 |
| **D2** | **三网连通与硬隔离（Mac + Win 真机 + 双 NAT）** | 隔离验证 LAN、仅系统 TS、两端不同 IPv4 NAT 真打洞（直连有业务数据，中继成功不充当打洞）及禁 UDP 后自建 `iroh-relay` 兜底；抓包核验受限模式 0 越界应用出站、退出 VPN 立即停连，并与裸 `quinn` 对照 LAN 尾延迟 |
| **D3** | **媒体参考链与背压** | 回放两路预录 H.264 + 输入回显，对照正常网络、2% 丢包、突发限速与过期 GOP 流 `RESET_STREAM`；验 0 花屏、内存有界、健康流持续推进、正常 LAN 输入回显 p95 增量 `< 1 帧`（60Hz 约 `16.7 ms`） |
| **D4–5** | **双平台采集/几何/浮层/自愈边界** | Mac + Win 互解 H.264、跨 DPI 四角点击误差 `<= 1 px`、越界右键菜单伴随浮层与失焦 100% 放键、模拟 GPU Device-Lost 重建出新帧且旧回调失效 |

### 5.2 统一延迟测量口径（4 项分列，附测试条件与 p50/p95/p99）
1. **网络 RTT**（路径遥测基准）；
2. **管线延迟（Capture-to-Present）**：采集时间戳 → 编码 → 传输 → 解码 → 提交渲染（LAN 120fps 参考目标 `p95 < 15 ms`）；
3. **画面到光子（Screen-to-Photon）**：源画面真实变化到控制端显示呈现；
4. **输入到光子（Input-to-Photon）**：本地键鼠动作到屏幕像素反馈（含刷新相位等待与远端应用重绘，LAN 120fps 参考目标 `p95 < 30 ms`）。

### 5.3 实施里程碑
- **Phase 0（门禁与协议冻结）**：`nn-core` + `nn-cli` + `deploy/iroh-relay` 跑通 D1–D5 门禁，冻结 v1 线协议与窄 C-ABI。
- **Phase 1（macOS 闭环）**：签名版 `apps/macos`（单主进程多 `NSWindow` + 整屏切换 + 独立硬件光标形状 + 越界浮层 + 剪贴板防回环）。
- **Phase 2（Windows 双向互通）**：`apps/windows`（WGC + 硬件编解码试建 + `AppUserModelID` 任务栏独立窗口 + Win11 `20348+` 进程音频）与 macOS 双向互通。
- **Phase 3（按需立项：免安装 Web 端）**：Host 内置薄 `str0m` 标准 WebRTC Video Track（`H.264 8-bit` 底线、单预建轨切窗、可信 HTTPS 入口 + 可选独立 `coturn`）。
- **Phase 4（独立门禁准入的可选增强）**：独立 Dock 多进程 Helper、`64×64` 分块文字补帧、双端无头虚拟屏、Windows 锁屏/UAC 代理、`tsnet` 插件与 9 位协助码目录。

### 5.4 架构推翻条件（Falsification Conditions）
- **单 `iroh::Endpoint` 证伪**：若在 macOS 或 Windows 上叠加自定义 Socket Egress Guard 后仍无法保证严格策略隔离/接口绑定，或尾延迟持续超出预算且裸 `quinn` 对照能解决 → 切换为互斥单活动连接双后端（LAN/TS 用 `quinn`，公网用 `iroh`）。
- **单窗口浮层证伪**：若目标主流应用的右键菜单/模态框在真机无法稳定确定归属或命中 → 对该类应用自动收窄为只读或显式引导切整屏，绝不静默截整屏绕过授权。
- **Web 成为首期硬主入口**：若产品定位改为浏览器为主控制端 → 提前立项 Host 内置薄 `str0m` 桥（路线 1），若全 WebRTC 同时通过多窗与穿透门禁才重评全栈 WebRTC（路线 2）。

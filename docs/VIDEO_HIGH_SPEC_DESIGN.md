# NNRemote 高规格视频管线技术设计：4K 144 Hz · 500 Mbps · 10-bit HDR · 4:4:4 真彩

> **状态**：设计已定稿（已闭合 47 / 47 项跨模型审阅缺陷，进入分阶段实施）
> **基线**：当前分支 `nobody/architecture-design` + `pacingE` 实测基线（4K60 HEVC 真机 **59.97 fps**、0 次 >100 ms 停顿、Windows 总 CPU < 1%）
> **关联文档**：[VIDEO_FRAME_PACING.md](VIDEO_FRAME_PACING.md) · [VIDEO_FRAME_PACING_VALIDATION.md](VIDEO_FRAME_PACING_VALIDATION.md)

---

## 1. 目标规格与双端真机硬件底数

### 1.1 对标规格与升级目标

| 维度 | Parsec | 网易 UU 远程（会员） | NNRemote 现有基线（`pacingE`） | **本次升级目标** |
|---|---|---|---|---|
| **最高分辨率** | 4K（硬顶 8K） | 4K（不限原生分辨率） | 4K（3840×2160） | **4K（3840×2160）**（协议留足 8K 扩展空间） |
| **最高帧率** | 4K 60 / 1080p 240 | **4K 144 fps** | 60 fps | **30 / 60 / 120 / 144 fps**（含 4K 144 Hz） |
| **最高码率** | UI 50 Mbps（配置可超） | **500 Mbps** | 80 Mbps（自动 ~18–25 Mbps） | **最高 500 Mbps**（自动 / 20 / 50 / 100 / 200 / 500 Mbps） |
| **HDR 10-bit** | 有限支持 | **HDR10** | 枚举占位（未实现） | **10-bit HEVC Main10 + BT.2020 ST.2084 PQ + Metal EDR** |
| **真彩 4:4:4** | Warp / Teams 付费 | **4:4:4 真彩** | 仅 4:2:0 8-bit | **HEVC RExt 4:4:4（8-bit SDR & 10-bit HDR）** |

### 1.2 双端真机实测硬件能力底数

以下结论均已在目标测试环境（**Apple M5 · macOS 27.2.1** 与 **Intel Core Ultra X7 358H / Intel Arc B390 驱动 `32.0.101.8359` · Windows 11**）上直接运行硬件探针验证，不依赖纸面文档推测；同时严格区分“探针已证事项”与“实施时必须经运行时校验的视图/码流边界”：

| 探测项 | Apple M5（macOS）实测 | Intel Arc B390（Windows 11）实测 |
|---|---|---|
| **4K HEVC 8-bit 4:2:0** | 硬编+硬解 `true`（解码 **2.0–3.5 ms**） | `Intel® Hardware H265 Encoder MFT` 零拷贝 **134.1 fps**（P50 7.05 ms），接受 `3840×2160 @ 144 fps`（注：仅单编探针，不代表端到端 144 fps） |
| **4K HEVC 10-bit 4:2:0 (HDR)** | 硬编+硬解 `true`（解码 **4.22 ms**，SPS `profile_idc=2`） | `Intel® Hardware H265 Encoder MFT` 接受 `Main10 + P010 @ 4K144`；`D3D11 VideoProcessor` 支持 `P010` 输出（`vpov_ok=true`），但**拒绝 `RGBA16F` 输入**（`flags=0x0`，须走 Compute/Pixel Shader 转换并做运行时视图校验与 SPS VUI 核验） |
| **4K HEVC 4:4:4 8-bit** | 硬编+硬解 `true`（解码 **5.41 ms**，SPS `profile_idc=4` RExt） | `D3D11 VideoProcessor` 支持 `AYUV` 输出（`vpov_ok=true`）；**Windows MF MFT 封装层拒绝 `RExt` / `AYUV`**，驱动库已自带 **`libmfx64-gen.dll`（Intel oneVPL Runtime）** |
| **4K HEVC 4:4:4 10-bit (HDR)** | 硬编+硬解 `true`（解码 **6.45 ms**，SPS `profile_idc=4` RExt） | `D3D11 VideoProcessor` 支持 `Y410` 输出（`vpov_ok=true`，但拒绝 `RGBA16F` 输入且 D3D11 FL 11.0 下 `Y410` 无 RTV 支持，须走探测验证后的 Typed UAV）；编码需经 **Intel oneVPL / NVENC** 绕开 MF MFT 4:2:0 限制 |
| **4K H.264 8-bit 4:2:0** | 硬解 `true`（注：`pacingE` 下 Intel Arc H.264 P 帧触发解码失败，列入阶段 0 修复） | `Intel® Quick Sync Video H.264 Encoder MFT` 零拷贝 **109.3 fps**（P50 7.38 ms），接受 `4K144` |

**核心架构结论**：
1. **4K 144 Hz + 500 Mbps + 10-bit HDR (4:2:0)** 在 Windows 被控端与 macOS 控制端上均可用**纯系统 API（WGC + D3D11 + Media Foundation + VideoToolbox + Metal）**实现，零外部依赖。
2. **Windows 端 4:4:4 真彩**不能依赖 Media Foundation MFT（实测 Intel MFT、以及已知 NVIDIA/AMD MFT 封装层均只暴露 4:2:0），必须在编码后端抽象一层，按适配器安全加载显卡驱动自带的 **Intel oneVPL (`libmfx64-gen.dll`)** 与 **NVIDIA NVENC (`nvEncodeAPI64.dll`)** 走 D3D11 零拷贝直入。

---

## 2. 阶段 0：前置地基修复（Intel Arc H.264 P 帧与 VideoToolbox 兼容）

在 `pacingE` 真机实测中，HEVC 2,017 / 2,017 帧 100% 正常解码，但 H.264 仅 7 帧 IDR 正常解码，第 2 帧起的 P 帧在 macOS `VideoToolboxDecoder` 中失败并返回 `0×0`。

- **已知事实与必查假设**：
  - Intel Arc H.264 SPS 解码结果为 `profile=77 (Main), level=52, log2_fn=8, poc_type=2, max_ref=1, gaps=0, 3840x2160`。
  - 源码核查暴露 [VideoToolboxDecoder.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoToolboxDecoder.swift)（`decode` / `rebuildSessionLocked`）当前只拼接**当前单帧内**扫到的参数集来对比 `lastConfigBytes`：一旦编码器（Intel Arc H.264 MFT 或阶段 3 的 oneVPL/NVENC）在 P 帧附带独立 `PPS`（不含 `SPS`），会先销毁既有 `VTDecompressionSession`，再用缺 `SPS` 的参数集调用 `CMVideoFormatDescriptionCreateFromH264ParameterSets` 失败并遗留 `session = nil`。注意该路径为高概率候选假设，但不会经过 `decodeStatus != noErr` 分支，异步回调失败亦是独立路径，尚不能在未取证前提前排除 slice header / 参考帧问题。
- **取证、修复与验收**：
  1. 抓取 1 组**纯合成画面（零桌面隐私）**的 Intel Arc H.264 `IDR + P1 + P2` 码流，记录完整 NAL 顺序、P 帧 slice header（`nal_ref_idc`、`slice_type`、`frame_num`、多 slice）以及 `VideoToolboxDecoder` 三条错误路径（`rebuildSessionLocked` 格式创建、同步 `decodeStatus != noErr`、异步解码回调）的精确 `OSStatus`；只有在抓包证伪 `max_ref=1` 时才调整 `CODECAPI_AV_ENC_VIDEO_MAX_NUM_REF_FRAME`。
  2. 无论上述哪条路径为本次主因，**均在阶段 0 同步修复 `VideoToolboxDecoder.swift` 的参数集缓存契约**：按编码格式与配置代分别缓存 `activeVPS` / `activeSPS` / `activePPS`，禁止跨代拼接，仅当完整且一致的参数集齐备且字节确实变化时才重建 `VTDecompressionSession`（先成功构造新格式与新会话再替换旧会话，失败不破坏当前会话）。
  3. **准入门槛**：Intel Arc B390 → Mac M5 合成 4K60 H.264 连续 30 秒，解码帧率 **≥ 59 fps**、**0 解码失败**、全部帧宽高为 `3840×2160`，未达标不得进入阶段 1。

---

## 3. 协议层、热切换事务与 C-ABI 设计（严格向后兼容）

### 3.1 跨版本兼容基线（区分 `minor = 0 / 1 / 2`）

- **ALPN 不变**（仍为 `nnremote/1`），`PROTOCOL_MINOR` 由工作树当前 `1` 升至 `2`（[proto.rs](../crates/nn-core/src/proto.rs) 中 `PROTOCOL_MINOR`）。
- **明确区分三个次版本**（严禁复用 `transport.rs` 既有的 `verifies_video_profile: bool` 推算 `minor >= 2`，会话状态必须保存精确协商值 **`peer_minor: u16`**）：
  - `minor == 0`（已发布 `v0.1.1` 正式标签，以及未接入确认回调的旧 Host）：`MAX_VIDEO_FRAME_BYTES = 8 MiB`、`max_fps <= 60`、`max_bitrate_mbps <= 80`、仅 `H264_8Bit / Hevc8BitMain`、SDR BT.709、不认识 `minor >= 2` 的控制枚举变体。
  - `minor == 1`（当前 `nobody/architecture-design` 工作树）：支持确认式订阅与 `<= 120 fps`、`80 Mbps`、`8 MiB` 单帧上限，同样不认识 `minor >= 2` 新增的 `ControlMsg` 变体。
  - `minor >= 2`（本设计目标）：支持 `144 fps`、`500 Mbps`、HDR10 PQ、4:4:4、`StreamPreferencesAck` 携带逐目标新 `NegotiatedVideoProfile`、按代解码失败排除上报以及按权限门控的异步色彩状态推送。
- **结构体字段级增量兼容**：`write_control_msg` / `read_control_msg` 使用 `serde_json`（[proto.rs](../crates/nn-core/src/proto.rs)）。所有新增**结构体字段**均带 `#[serde(default)]`（可选字段并加 `#[serde(skip_serializing_if = "Option::is_none")]`）；同步补全 `crates/nn-jni` 与 `crates/nn-web` 中显式构造 `CodecCapabilities` / `StreamPreferences` 的位置。
- **枚举变体不可靠 `#[serde(default)]` 保护**：`ControlMsg` 为默认外部标签枚举，老端执行 `read_control_msg` 遇到未知变体会返回反序列化错误并退出推送读取循环（`ffi.rs` / `nn-jni` / `nn-web`），永久中断光标与剪贴板推送。因此新枚举变体**必须严格执行按连接版本 + 权限 + 订阅门控**（详见 §3.3）。
- **视频分段线头零改动 & 单帧上限维持 8 MiB**：`VideoSegmentHeader` 保持精确 **29 字节 Big-Endian**（[media.rs](../crates/nn-core/src/media.rs)），第 16 字节 `codec: u8` 扩展 `4` / `5`；仅在双端 `Hello`/`HelloAck` 均声明对应位且 `peer_minor >= 2` 时才允许协商出 `4` / `5`。**`MAX_VIDEO_FRAME_BYTES` 维持 `8 MiB` 不变**（见 §4.2），彻底杜绝与 `minor = 0/1` 节点的单帧上限冲突。

### 3.2 核心协议类型定义（`crates/nn-core/src/media.rs` & `proto.rs`）

```rust
/// media.rs — 编解码格式（严格区分位深与色度抽样；线协议占用 1 字节）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum VideoCodec {
    H264_8Bit = 1,       // 4:2:0 8-bit SDR（跨端强制底线）
    Hevc8BitMain = 2,    // 4:2:0 8-bit SDR
    Hevc10BitMain10 = 3, // 4:2:0 10-bit（SDR 或 HDR10 PQ）
    Hevc8Bit444 = 4,     // 4:4:4 8-bit SDR（HEVC RExt Main 4:4:4）
    Hevc10Bit444 = 5,    // 4:4:4 10-bit（HEVC RExt Main 4:4:4 10，SDR 或 HDR10 PQ）
}

/// media.rs — 色彩空间与动态范围（权威来源：码流 SPS VUI；控制面仅补充参考白与状态）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum VideoColorSpace {
    #[default]
    SdrBt709 = 0,       // BT.709 primaries, BT.709/sRGB transfer, BT.709 matrix, video range
    Hdr10PqBt2020 = 1,  // BT.2020 primaries (9), ST.2084 PQ (16), BT.2020 NCL (9), video range
}

/// proto.rs — 编解码能力声明（能力位仅表示“硬件可用”，不代表默认启用；新增字段均 #[serde(default)]）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodecCapabilities {
    pub h264_8bit: bool,
    pub hevc_8bit_main: bool,
    pub hevc_10bit_main10: bool,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    // ---- PROTOCOL_MINOR >= 2 增量字段 ----
    #[serde(default)]
    pub hevc_8bit_444: bool,
    #[serde(default)]
    pub hevc_10bit_444: bool,
    #[serde(default)]
    pub hdr10_pq: bool,
    /// 0 表示按老端默认 80 Mbps 处理；新版声明 500
    #[serde(default)]
    pub max_bitrate_mbps: u32,
    /// 分档安全帧率上限（RD-036）：0 表示该档已按全局 max_width × max_height @ max_fps（含所需 High Tier）实测通过；
    /// 非 0 表示该高阶档位实际通过探测的帧率上限（如 4:2:0 支持 4K144、4:4:4 仅支持 4K60 时必须填 60，严禁虚报全局 144）
    #[serde(default)]
    pub max_fps_444: u32,
    #[serde(default)]
    pub max_fps_hdr10: u32,
}

/// proto.rs — 会话流媒体偏好（实时生效、零重连；新增字段均 #[serde(default)]）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamPreferences {
    /// 目标帧率上限：30 / 60 / 120 / 144（0 表示保持 Host 默认 60）
    pub max_fps: u32,
    /// 最大码率上限（Mbps）：0 = 自动 ABR；手动可选 20 / 50 / 100 / 200 / 500
    pub max_bitrate_mbps: u32,
    /// 视频流内渲染远端系统光标
    pub show_remote_cursor: bool,
    // ---- PROTOCOL_MINOR >= 2 增量字段 ----
    /// 优先 4:4:4 真彩（默认 false 保持 4:2:0；工具栏/设置一键热切）
    #[serde(default)]
    pub prefer_444: bool,
    /// 允许 10-bit HDR10 PQ 透传（默认 false；工具栏/设置一键热切）
    #[serde(default)]
    pub prefer_hdr: bool,
}

/// media.rs — 协商后的单目标流配置（新增字段均 #[serde(default)]）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NegotiatedVideoProfile {
    pub codec: VideoCodec,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    #[serde(default)]
    pub color_space: VideoColorSpace,
    /// 0 表示未上报（控制端按默认 203 nits 处理）；有效值钳制在 [80, 1000]
    #[serde(default)]
    pub sdr_white_nits: u16,
    #[serde(default)]
    pub max_luminance_nits: u16,
}

/// proto.rs — StreamPreferencesAck 增量携带逐目标实际配置与线配置代
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedTargetProfile {
    pub window_epoch: u64,
    pub codec_config_gen: u32,
    pub profile: NegotiatedVideoProfile,
}
// ControlMsg::StreamPreferencesAck 保留原 applied 字段，增量附加：
// #[serde(default)] pub targets: Vec<AppliedTargetProfile>

// ControlMsg::RequestKeyFrame（复用既有结构体变体，不新增枚举变体）增量附加可选解码失败字段（仅 peer_minor >= 2 填充）：
// #[serde(default, skip_serializing_if = "Option::is_none")] pub failed_codec_config_gen: Option<u32>,
// #[serde(default, skip_serializing_if = "Option::is_none")] pub failed_codec: Option<VideoCodec>,
```

- **旧 Host 偏好回弹保护**：当对端 `peer_minor < 2` 时，旧 Host 会通过 `serde` 静默忽略 `prefer_444` / `prefer_hdr`；控制端在 `ControllerSession::set_stream_preferences`（[transport.rs](../crates/nn-core/src/transport.rs)）中必须核验 `peer_minor >= 2` 以及回执 `applied.prefer_444` / `applied.prefer_hdr` 与 `targets`，若旧 Host 或当前硬件不支持则立即将 UI 开关回弹并提示原因，严禁出现开关假阳性亮起。

### 3.3 会话内热切换事务、媒体/控制解耦、硬解失败排除与动态色彩通知

所有配置变更——包括**首次订阅、用户点击 `SetStreamPreferences`（帧率/码率/HDR/4:4:4）、Host 显示器开关系统 HDR / 窗口跨屏、编码器运行时降级（如 oneVPL → MFT 4:2:0 → H.264）以及控制端上报当前代异步硬解失败**——统一走同一条**影子准备与原子提交事务**，**保持既有 `window_epoch` 不变**（不断连、不重建控制端窗口视图）：

1. **Host 侧单一选档与准备事务（`host_video.rs` + `video_send.rs` + `HostHooks`）**：
   - 扩展 `HostHooks` 增加目标实时显示属性查询 `query_target_display_state(target) -> TargetDisplayState { hdr_active, sdr_white_nits, max_luminance_nits }` 与异步变更通知入口，并把 `negotiate_video_profile` 升级为：
     `negotiate_video_profile(host_caps, ctrl_caps, prefs, host_hdr_active, preferred_codec, excluded_codecs) -> Result<NegotiatedVideoProfile, String>`。
   - **发送侧保留严格精确围栏**：`CaptureGate` 与 `Target::publish`（[video_send.rs](../crates/nn-core/src/video_send.rs)）继续严格校验 `input.codec == spec.profile.codec`，绝不放宽到“任意 Hello 交集”。
   - **变更事务**：
     - 手动 `SetStreamPreferences` 继续复核 `VIEW + INPUT` 权限、当前输入租约、实例匹配及单订阅目标规则；共享目标存在其他并发订阅时，手动跨档请求明确拒绝并返回原因、保留旧流（系统 HDR 变化与运行时降级则按该目标所有在线订阅的共同能力交集重协商，确保老端或只读端不被迫收到非法编码）。
     - **准备期输入释放（防粘键 / 鼠标按住不放）**：`host_video.rs` 在将受影响订阅置为 `switching`（暂停输入路由）之前，必须复用 `session.rs` / `app_engine.rs` 的按窗释放机制，对所有已按下的远端键盘按键与鼠标按键（同步补齐鼠标按键按下状态记账）执行一次有序释放并清账；提交、回滚或撤权均不得重放过期输入。
     - **整组准备与超时**：复用现有 `Prepared::start` 影子管线机制，但将涉及编解码器/Shader 重建的影子准备超时由 `800 ms` 放宽至 **`2500 ms`**，内置有界回退链（`4:4:4 → 4:2:0 → H.264`）；准备前预检并发许可与显存预算（见 §8.1），**任一路准备失败或资源不足时整组回滚并保留原流，绝不半组提交**。
     - **原子提交**：仅当新采集管线产出首帧**经 SPS/VUI 验证且携带完整参数集的闭合 GOP `IdrWithConfig`**后，通过 `Target::replace` 原子切换 `spec.profile`，保留同一 `window_epoch` 并严格递增线序号 **`segment_id` 与 `codec_config_gen`**（修改 [media.rs](../crates/nn-core/src/media.rs) 使跨编码/跨色彩切换必须同时递增 `segment_id` 与 `codec_config_gen`，普通同配置 IDR 可沿用 `codec_config_gen`）。若旧流已因窗口失效中断，允许对同一授权目标直接走恢复构建而不强依赖旧流处于活动态。
2. **控制端侧零竞态切换状态机与异步硬解失败排除（`video_receive.rs` + `transport.rs` + `RD-056`）**：
   - 每个 `ReceiveLane` 在绑定订阅时记录该订阅受 `preferred_codec` 与双端 `Hello` 约束后的不可越权白名单 **`allowed_codecs`**（例如 WebRTC 订阅仅含 `{H264_8Bit}`），绝不放开到未经约束的全局集合。
   - **同段内严格锁定编码**：同一 `segment_id` 内（含可靠流与 FEC 重组路径）仍严格校验 `au.codec == active_codec`，违者丢弃并重置该段；任何迟到的旧代段或旧解码回调均不得覆盖新代画面。
   - **跨段切换与媒体/Ack 乱序处理**：
     - 控制端同时仅允许 1 个未决 `SetStreamPreferences` 请求（连续快速点击合并为最新意图）；发送请求前在本地登记该请求预期可能产出的受限候选集。
     - 当新闭合 GOP `IdrWithConfig` 携带严格递增的 `(segment_id, codec_config_gen)` 且 `au.codec ∈ allowed_codecs` 抵达时：
       - 若其对应**已获准的 Host 自主变更**（如运行时降级、解码失败排除后降级，或 `prefer_hdr == true` 已被接受后的系统 SDR↔HDR 切换），立即原子提交 `active_codec` 与 `codec_config_gen`，清空旧段队列与旧 FEC 状态；迟到的旧回执绝不回退更高的 `codec_config_gen`。
       - 若新 `au.codec` 属于**尚未收到 Ack 的未决手动偏好请求候选**，将该单段首帧有界暂存于既有接收队列预算内，待 `StreamPreferencesAck` 确认该 `codec_config_gen` 后放行切换；若 Ack 拒绝、超时或超出接收预算则丢弃候选段并按需请求恢复 IDR。
   - **异步硬解连续失败上报与按代排除降级（解耦手动偏好权限，`RD-056`）**：
     - 控制端（[NNRemoteApp.swift](../apps/macos/Sources/NNRemote/NNRemoteApp.swift) 与 Windows 控制端）在**同一活跃 `window_epoch` 与当前 `codec_config_gen`**上若连续 2 个 IDR 触发异步硬解失败，**绝不复用受 `INPUT` 租约与独占约束的手动 `SetStreamPreferences`**，而是通过既有 `VIEW` 权限放行的 `ControlMsg::RequestKeyFrame { window_epoch, due_to_congestion: false, failed_codec_config_gen: Some(gen), failed_codec: Some(codec) }` 上报（仅 `peer_minor >= 2` 填充后两项；对 `minor < 2` Host 省略新字段保持原关键帧请求格式）。
     - Host 收到后执行五步校验与裁决：① 复核连接身份与当前 `VIEW` 权限；② 核对匹配活跃 `window_epoch` 订阅且 `failed_codec_config_gen == current_wire_config_gen`（**迟到的旧代报告直接去重忽略，不影响新代**）；③ 将 `failed_codec` 加入**该订阅的会话级排除集 `excluded_codecs`**；④ 复用 Host 自主降级事务按当前目标所有在线订阅扣除各自 `excluded_codecs` 后的**共同剩余能力交集**重协商（例如默认 `prefer_hdr = false / prefer_444 = false` 下 `Hevc8BitMain` 连败 → 排除 `Hevc8BitMain` → 自动切换为 `H264_8Bit`；不改动手动改档权限，绝不越权改变健康订阅）；⑤ 若排除后共同交集为空（如连底线 `H264_8Bit` 也失败，或共享目标中其他健康订阅有硬性冲突无法共同降级），则**仅终止该受影响订阅并向其控制端返回明确解码不兼容终态错误通知 UI**，彻底杜绝无限循环请求相同坏配置 IDR。
3. **动态色彩元数据与 `ControlMsg::VideoColorState` 最小权限门控**：
   - **色彩权威原则**：实际像素格式、色域原色、传输函数（BT.709 vs ST.2084 PQ）与矩阵系数**永远以码流 SPS VUI（macOS `CMVideoFormatDescription`）为最终权威**，杜绝控制流与视频流异步引起的色偏闪烁。
   - **RPC 同步元数据**：`SubscribeAck` 与 `StreamPreferencesAck` 通过 `NegotiatedVideoProfile` 的 `#[serde(default)]` 字段随回执携带初始 `color_space`、`sdr_white_nits` 与 `max_luminance_nits`。
   - **Host 自主变更异步推送**：针对 Host 中途开关系统 HDR 或调整系统「SDR 内容亮度滑块」（无控制端 RPC 请求可搭车），在**单向推送流**定义按连接定向投递的 `ControlMsg::VideoColorState { window_epoch, codec_config_gen, color_space, max_luminance_nits, sdr_white_nits }`：
     - **严禁经未过滤的全局 `push_tx` 广播**；发送前逐连接校验三项条件全部成立：① `peer_minor >= 2`、② 当前持有 `VIEW` 权限、③ 存在匹配该 `window_epoch` 的活动订阅。
     - `codec_config_gen` 必须填 `Target::publish` 重映射后的线序号；接收端钳制 `sdr_white_nits ∈ [80, 1000]`（事件丢失、滞后被丢弃或为 `0` 时统一回退 `203 nits`）；禁止写入主双向 RPC 流。
     - [ffi.rs](../crates/nn-core/src/ffi.rs) 下行控制循环同步消费 `VideoColorState` 并写入逐窗口/逐代状态，供 `nn_controller_video_status_v1` 与 `MetalVideoView` 读取。

### 3.4 C-ABI（`crates/nn-core/include/nn_core.h` & `ffi.rs`）向后兼容扩展（前移至阶段 1）

为避免阶段 1 macOS 控制端在握手阶段被老 `v1` 默认能力 `max_fps = 60` 锁死，**全部 `v2` C-ABI 扩展前移至阶段 1 交付**。遵循既有 macOS `weak_import` 惯例（[NNCoreBridge.swift](../apps/macos/Sources/NNRemoteCore/NNCoreBridge.swift) 与 [nn_core.h](../crates/nn-core/include/nn_core.h)），不改动任何已发布函数签名：

- 新增编解码与色彩常量：`NN_CODEC_HEVC_8BIT_444 = 4`、`NN_CODEC_HEVC_10BIT_444 = 5`、`NN_COLOR_SDR_BT709 = 0`、`NN_COLOR_HDR10_PQ = 1`。
- `caps_json` 边界校验：所有 `*_v2` 入口对 `caps_json` 施加 **`4 KiB`（4096 字节）硬长度上限**与严格 JSON 校验；空指针按保守默认处理，超长或非法 JSON **失败关闭返回错误码**，绝不静默放行高阶位。
- 新增增量 C-ABI 函数：
  - `nn_controller_connect_ticket_v2(..., const char *caps_json, ...)`
  - `nn_controller_connect_persisted_v2(..., const char *caps_json, ...)`
  - `nn_controller_set_stream_prefs_v2(ctrl, max_fps, max_bitrate_mbps, show_remote_cursor, prefer_444, prefer_hdr)`
  - `nn_controller_report_decode_failure_v1(ctrl, window_epoch, failed_codec_config_gen, failed_codec)`（按 `VIEW` 权限透传 `RequestKeyFrame` 增量字段）
  - `nn_host_start_v2(..., uint16_t udp_port, const char *caps_json, const NnHostVideoCallbacksV2 *video_v2, ...)`:
    - **显式保留 `udp_port` 参数**（与现有带端口入口一致）；
    - `NnHostVideoCallbacksV2`（可选）补齐 **Mac 被控端确认式生命周期**：逐目标准备（含 `target_id / local_capture_id / codec / max_fps / color_space / bitrate_bps`）、确认首帧、取消、退役，以及**按 `local_capture_id` 定向更新码率的回调**（消除 `MultiCaptureManager.swift` 全局二次均分与跨连接互相覆写码率）；仅当 `video_v2` 完整提供确认回调时 `CBridgeHostHooks::verifies_video_profile()` 才返回 `true` 并广播 `minor = 2`，否则保持保守 `minor = 0`（`<= 60 fps`、不广告 HDR / 4:4:4）且旧全局码率回调继续受单目标限制。
  - `nn_controller_video_status_v1` 返回的 JSON 增量附加 `colorSpace`（`"sdr"` / `"hdr10_pq"`）、`chroma`（`"420"` / `"444"`）、`sdrWhiteNits` 与 `codecConfigGen`，老解析器自动忽略。

---

## 4. 阶段 1：4K 144 Hz 与 500 Mbps 高码率设计

### 4.1 全栈硬编码钳制清理清单（旧端 `minor < 2` 严格保持回落）

阶段 1 必须一次性打通握手、偏好、回执、编码器、ABR 与双端 UI 全部旧上限，同时按 `peer_minor` 保护旧端兼容：

| 层级 | 文件与关键符号 | 当前钳制 | 阶段 1 目标（`peer_minor >= 2`） | 旧端回落（`minor < 2`） |
|---|---|---|---|---|
| **Windows Host 广告** | [app_engine.rs](../apps/windows/src/app_engine.rs)（`host_capabilities`） | `capture_fps_limit().min(60)` | 直接使用 `capture_fps_limit()`（最高 `144`）与 `max_bitrate_mbps = 500` | 握手交集自然回落 `60 / 80` |
| **Windows 控制端连接** | [app_engine.rs](../apps/windows/src/app_engine.rs)（3 处控制端连接入口） | 未传 `max_fps=144` / `max_bitrate_mbps=500` | 填实际探测上限 `144 fps / 500 Mbps`（阶段 1 维持 8-bit 4:2:0 能力位） | 同上 |
| **Mac C-ABI / 默认能力** | [ffi.rs](../crates/nn-core/src/ffi.rs)（`CodecCapabilities` 构造与 `*_v2`）、[proto.rs](../crates/nn-core/src/proto.rs) | 默认 `max_fps = 60` | 走 `*_v2` 传入实测能力（`144 fps / 500 Mbps`）；旧 `v1` 入口维持 `60` | `v1` 入口与老二进制保底 `60` |
| **核心握手与订阅校验** | [transport.rs](../crates/nn-core/src/transport.rs)（`ControllerSession::handshake`、`subscribe_target`、`set_stream_preferences`） | `.min(if verifies { 120 } else { 60 })`、`clamp(15, 120)` | `peer_minor >= 2` 放宽至 `144 fps`、`0..=500 Mbps` | `minor == 1` 限 `120 / 80`；`minor == 0` 限 `60 / 80` |
| **Host 偏好应用** | [host_video.rs](../crates/nn-core/src/transport/host_video.rs)（`preferences`） | `clamp(15, 120)`、`min(80)` | `peer_minor >= 2` 放宽至 `clamp(15, 144)`、`min(500)` | `minor < 2` 保持旧上限 |
| **Windows 采集与 MFT** | [capture.rs](../apps/windows/nn-win-platform/src/capture.rs)（`capture_fps_limit`、`EncoderRun::bitrate`、码率应用）、[mf_codec.rs](../apps/windows/nn-win-platform/src/mf_codec.rs) | `60 fps` / `clamp(15, 120)` / `80_000_000` / 自动模式 `MAX_BITRATE = 27 Mbps` | `144 fps`（无高精度计时器回落 `60`）、`fps.clamp(15, 240)`、上限 `500_000_000`；见下述 **MFT 静态 `MAX_BITRATE` 与 HEVC High Tier 修正**；`set_bitrate` 返回 `false` 时绝不推进本地 `applied` | 对旧端按其上限钳制 |
| **ABR 与 Mac 编码** | [abr.rs](../crates/nn-core/src/abr.rs)、[video_send.rs](../crates/nn-core/src/video_send.rs)（`IdrController`）、[VideoToolboxEncoder.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoToolboxEncoder.swift) | `80 Mbps` / `40 Mbps` | 统一提至 `500 Mbps`；自动档重算不误触手动提档跳升 | 按协商上限钳制 |
| **双端设置 UI 与 Mac Host** | [control_ui.rs](../apps/windows/nn-win-platform/src/control_ui.rs)、[NNRemoteApp.swift](../apps/macos/Sources/NNRemote/NNRemoteApp.swift)、[ScreenCapturer.swift](../apps/macos/Sources/NNRemoteCore/Host/ScreenCapturer.swift) | UI 仅 `30/60/120` 与 `<= 50 Mbps`；Mac 保存钳 `<= 120`；`ScreenCapturer` 固定 `60` | 补齐 `144 fps` 与 `100 / 200 / 500 Mbps` 档位及 HDR / 4:4:4 开关；`ScreenCapturer` 改为按请求 `max_fps` 配置 | 连接 `minor < 2` 自动禁用超限档位与新开关 |

**关键硬件编码约束修正（MFT 静态 `MAX_BITRATE` 与 HEVC Level 6.1/6.2 High Tier）**：
1. **消除自动 ABR 模式 `27 Mbps` 天花板**：当前默认自动模式（`max_bitrate_mbps == 0`）下，`EncoderRun::bitrate` 以 `18 Mbps` 初始化 MFT，`mf_codec.rs` 随即将静态 `CODECAPI_AV_ENC_COMMON_MAX_BITRATE` 锁死在 `18 × 1.5 = 27 Mbps`，而运行期 `set_bitrate` 仅更新动态 `MEAN_BITRATE`，导致 ABR 升至 `50 / 60 / 120 Mbps` 时违反 `Mean <= Max` 约束被拒或硬钳在 `27 Mbps`。修正方案：初始化 MFT / oneVPL / NVENC 时，将静态 `MAX_BITRATE`（及对应 VBV 缓冲）按**当前会话档位允许的峰值上限**（手动档取 `1.25×–1.5× user_cap` 并钳于 `500 Mbps`；自动档按 §4.2 单窗天花板 `25/50/60/120 Mbps × 1.5`）预先留足，初始 `MEAN_BITRATE` 从保守起步值按 §4.2 逐窗权重封顶规则平滑爬升。
2. **显式启用 HEVC `Level 6.1 / 6.2 High Tier`**：按 ITU-T H.265 Table A.8/A.9，`3840×2160 @ 144 fps` 采样率达 `1.194 Gsamples/s`（超出 Level 5.2 上限 `1.070 Gsamples/s`），且 HEVC **所有 Main Tier 等级最高均不超过 `240 Mbps`**（`Level 6.1 High Tier = 480 Mbps`，`Level 6.2 High Tier = 800 Mbps`）。当目标为 `4K > 120 fps` 或码率上限 `> 120 Mbps` 时，MFT / oneVPL（`MFX_TIER_HEVC_HIGH`）/ NVENC（`NV_ENC_TIER_HEVC_HIGH`）必须显式配置 **High Tier + Level 6.1/6.2（或 Auto）**，并在双端解码探测中核验 High Tier 硬解能力。

### 4.2 流水线深度、QUIC 窗口、IDR 写入期参考链保护、多窗/共享预算与 RS-FEC 边界

**采集与编码流水线**：
- `MAX_INFLIGHT`（[pacing.rs](../apps/windows/nn-win-platform/src/pacing.rs)）：`3 → 4`（144 Hz 帧周期 `6.94 ms`，4 帧流水压满 GPU 编码管线）。
- `GPU_NV12_RING_LEN`（[capture.rs](../apps/windows/nn-win-platform/src/capture.rs)）：`6 → 8`（`4 in_flight + 1 latest + 1 retained + 2 capture headroom`）。
- WGC `Direct3D11CaptureFramePool` 缓冲数：`2 → 3`（同步将 `TryGetNextFrame` 排空循环改为 `0..3`）。
- `Cadence`（[pacing.rs](../apps/windows/nn-win-platform/src/pacing.rs)）：保持有理数纳秒节拍，补充 120 / 144 Hz 单元测试（60 fps 片源在 144 Hz 档自然保持 60 fps 零空转）。

**传输、队列与预算（明确区分单路、单连接与 12 路进程预算；不以字节窗口推导端到端延迟上界）**：

| 参数 | 文件 | 当前值 | 目标值 | 设计依据与约束 |
|---|---|---|---|---|
| `MAX_VIDEO_FRAME_BYTES` | [proto.rs](../crates/nn-core/src/proto.rs) | `8 MiB` | **维持 `8 MiB`** | 已充分覆盖 4K 4:4:4 10-bit 复杂 IDR 估算（`0.8–2.5 MiB`），且与 `minor = 0/1` 零协商兼容；仅当约束编码突发后实测仍稳定超 `8 MiB` 才引入按连接帧长协商 |
| `QUEUE_BYTES` | [video_send.rs](../crates/nn-core/src/video_send.rs) | `10 MiB` | **`16 MiB`**（按 12 路全局内存预算核算） | 覆盖高码率突发而不把 12 路进程内存放大到 `384 MiB` |
| `QUEUE_FRAMES` | [video_send.rs](../crates/nn-core/src/video_send.rs) & [video_receive.rs](../crates/nn-core/src/video_receive.rs) | `4` | **稳态：`<= 60 Hz: 4`、`> 60 Hz: 6`（收发两端同步）；发送端段首 `IdrWriting` / `StartupDraining` 过渡窗口：`IDR_STARTUP_QUEUE_FRAMES = 14`** | 稳态防止接收端提前触发 4 帧队满重置；发送端过渡窗口与接收端读取额度联动详见下方 **`RD-007` 契约** |
| `VIDEO_INITIAL_CWND` | [transport.rs](../crates/nn-core/src/transport.rs) | `128 KiB` | **`512 KiB`**（A/B 实测对比 `128 KiB`） | 针对性消除首个 400 KiB+ IDR 的慢启动停顿（目标 `< 45 ms`） |
| `send_window` | [transport.rs](../crates/nn-core/src/transport.rs) | `16 MiB` | **维持 `16 MiB`**（仅作传输层字节容量约束） | 500 Mbps × 20 ms BDP 为 `1.25 MiB`；明确 **`send_window` 仅限定传输层字节容量，不直接推导滞留时延上界**（如 16 MiB 在 100 Mbps 下纯排空约 1.34 s）；在途量由 BBR3 `cwnd` 与应用层旧段 `SendStream::reset` 协同收敛；带宽骤降（500→100 Mbps）验收看**应用队龄、旧段终止耗时与可见画面恢复时延**，仅当 500 Mbps 实测出现流控停顿且不恶化恢复时延时才小步调窗（`RD-022`） |
| `stream_receive_window` / `receive_window` | [transport.rs](../crates/nn-core/src/transport.rs) | `8 MiB` / `16 MiB` | **`16 MiB` / `32 MiB`** | 支撑 500 Mbps 单流与多窗口接收流控，且不改变发送端在途容量约束 |
| `IdrWithConfig` 写时限与后继参考链联动 | [video_send.rs](../crates/nn-core/src/video_send.rs) & [media.rs](../crates/nn-core/src/media.rs) | 全帧静态 `now + hol_threshold(srtt)`（LAN `25 ms`） | **段首 `IdrWithConfig` 写截止 `idr_deadline = enqueue_at + max(hol_threshold(srtt), 80 ms)`；同段后继参考帧动态锚定至 IDR 写完成** | 彻底消除 144 fps 下 IDR 本地写受阻 `35 / 42 / 79 ms` 时 `P1` 按 `31.94 ms` 先过期或 `P6` 撞 6 帧断链（详见下文 `RD-007` 契约） |
| `MAX_FEC_FRAME_BYTES` / `datagram_send_buffer_size` | [fec.rs](../crates/nn-core/src/fec.rs) & [transport.rs](../crates/nn-core/src/transport.rs) | `216,000 B` / `256 KiB` | **维持 `216,000 B` / 调至 `512 KiB`** | `fec.rs` 在可靠流外通过 Datagram 额外发全量数据片+校验片且受 `GF(256)` 255 片限制，严禁为 500 Mbps 扩大 FEC；仅将本地 datagram 缓冲提至 `512 KiB` 防 `211 KiB × 1.25 = 264 KiB` 尾片丢弃；`> 216,000 B` 大帧与 IDR 仅走 QUIC 可靠流，待 ABR 将码率降回 `<= 216,000 B` 区间后再启用 RS-FEC |

**段首 `IdrWithConfig` 两阶段启动保护与排空过渡契约（`IdrWriting → StartupDraining → Steady`，`RD-007`）**：
1. **阶段 1 · `IdrWriting`（段首 `IdrWithConfig` 在写期间）**：写截止为 `idr_deadline = idr_enqueue_at + max(hol_threshold(srtt), 80 ms)`；发送侧 `SubscriberVideoQueue` 按订阅、按段启用 `IDR_STARTUP_QUEUE_FRAMES = 14`（仍受单路 `QUEUE_BYTES = 16 MiB` 硬约束）；在写期间同段已入队参考帧（`P1..Pn`）不早于 `idr_deadline + hol_threshold(srtt)` 过期。
2. **阶段 2 · `StartupDraining`（IDR 于 `t_done <= idr_deadline` 完成 `end_write()` 后的有界排空过渡）**：
   - 只要 `end_write()` 时刻队列占用（含在写帧）仍 `>= steady_frames`（`<= 60 Hz: 4`、`> 60 Hz: 6`）或队头帧龄 `>= hol_threshold(srtt)`，该订阅即进入显式有界状态 **`StartupDraining`**，并设一次性排空总上界 **`D = t_done + max(80 ms, 2 * hol_threshold(srtt))`**（新到达帧绝不顺延 `D`，防止无余量慢路无限滞留）。
   - **排空期准入**：在 `StartupDraining` 期间持续保留 **`IDR_STARTUP_QUEUE_FRAMES = 14`**（与 `QUEUE_BYTES = 16 MiB`），允许持续到达的同段新参考帧（如 `P12+`）合规入队并标记为排空期保护帧；**仅当队列占用（含在写帧）首次回落至 `< steady_frames` 且队头帧龄 `< hol_threshold(srtt)`（或队空）时**，原子退出 `StartupDraining` 恢复稳态 `6 / 4` 槽（换段或取消立即清除旧段状态）。
   - **逐帧队头写时限**：排空期每张标记参考帧在成为队头开始写出（`t_begin`）时，有效写截止取 **`min(D, max(enqueued_at, prev_write_done) + hol_threshold(srtt))`**（`P1` 的 `prev_write_done = t_done`），既避免所有积压帧共享同一 `t_done + 25 ms` 导致中后段参考帧在串行写出时被误熔断，又受统一上界 `D` 严控尾部延迟。
   - **独占目标前端合并联动**：独占目标（单订阅）将 `IdrWriting || StartupDraining` 背压持续反馈至采集/编码前端，使未编码新原帧留在 `PreEncodeLatestSlot` 合并，直至阻塞前已在途的 `<= 4` 张编码帧彻底排空并退出 `StartupDraining`。
   - **严禁跳帧续发依赖帧**：若 `IdrWithConfig` 超 `80 ms`、单帧写超限、排空超过总上界 `D` 或突破 `14` 槽 / `16 MiB`，仅中止该订阅整段、重置流并在解除阻塞后以完整新 `IdrWithConfig` + 可解码后继参考链有界恢复（绝不跳过已编码参考帧续发依赖帧）。
3. **接收侧 `ReceiveLane` 对齐边界**：`video_receive.rs` 高刷稳态保留 `6` 槽（合计在读、排队与交付中帧），依靠既有的读前等待额度（启动解码 `350 ms` / 平时 `25 ms`）与 `16 MiB` 流窗口吸收突发；在 `starting_decoder` 启动窗口允许有界突发额度且 `fec = true` 推测入队须预留至少 `1` 槽余量（`occupied + reading + 1 < cap`）不抢占活跃可靠流，避免发送端排空突发撞断接收端。

**自动码率（`max_bitrate_mbps == 0`）、异构多窗封顶分配与共享目标慢路限速契约（`RD-023`）**：
1. **单窗档位上限表**：

| 单窗场景组合 | 自动 ABR 单窗上限 (`win_cap`) | 用户手动档位（连接上限） |
|---|---:|---|
| 4K 30/60 fps · 4:2:0 SDR | 25 Mbps | 20 / 50 / 100 / 200 / 500 Mbps |
| 4K 120/144 fps · 4:2:0 SDR | 60 Mbps | 同上 |
| 4K 60 fps · 10-bit HDR 或 4:4:4 | 50 Mbps | 同上 |
| 4K 120/144 fps · 10-bit HDR 或 4:4:4 | 120 Mbps | 同上 |

2. **动态重算与异构多窗按窗封顶分配**：在 [transport.rs](../crates/nn-core/src/transport.rs)（`abr_task`）中，每当**新增/撤销订阅、热切分辨率/帧率/HDR/4:4:4 或降级**时，连接自动上限取 `min(conn_hard_cap, sum(win_cap_i))`（`conn_hard_cap` 涵盖中继 `12 Mbps`、用户手动上限、协商 `max_bitrate_mbps` 与 `500 Mbps` 硬顶），且修复 [abr.rs](../crates/nn-core/src/abr.rs) 避免自动上限重算误触手动提档跳升。`host_video.rs::budgets` **不再按窗口数简单均分**，而是按各窗 `win_cap_i` 权重分配并严格按单窗上限封顶：**`win_budget_i = min(win_cap_i, floor(conn_budget * win_cap_i / sum(win_cap_j)))`**（例如 4K60 SDR `25 Mbps` 与 4K60 HDR `50 Mbps` 双窗在 `75 Mbps` 连接下分别得 `25` 与 `50 Mbps`，绝不会均分为各 `37.5 Mbps` 突破 SDR 单窗上限）。
3. **共享目标慢路 / 中继限速处置**：同一编码 `Target` 被多个连接（例如直连 `25 Mbps` 与中继 `12 Mbps`）共享时，编码器维持按健康直连观看者优先的预算（不因慢路或瞬时丢包拖低健康直连画质）；对静态路径硬上限（如中继 `12 Mbps`）低于共享编码实际输出码率、或发送队列持续超预算的慢路订阅 `Lane`，**单路限流/暂停该慢路或拒绝其接入超限共享编码**（仅影响该慢路订阅，预算恢复后从下一个闭合 GOP 重新接入），严禁把 `25 Mbps` 码流直接压向 `12 Mbps` 中继连接。
4. **总暴露流量分账与 `app_limited` 不变量**：连接与中继硬上限核对实际线上视频总暴露字节（**`content_bytes + key_bytes + fec_data_copy_bytes + fec_parity_bytes`**；对 `<= 216,000 B` 帧开启 RS-FEC 时按冗余开销折算预留编码器目标上限，杜绝叠加双份数据+校验片冲破中继限速）；同时**保留 `abr.rs::observe_video` 仅使用 `content_bytes` 判定静止桌面 `app_limited` 的现有不变量**，防止静止画面因关键帧或 FEC 触发假性码率爬升。

### 4.3 macOS 高刷呈现调优

- [MetalVideoView.swift](../apps/macos/Sources/NNRemoteCore/Controller/MetalVideoView.swift)：显式配置 `metalLayer.maximumDrawableCount = 3`、`metalLayer.displaySyncEnabled = true`，并将 `nextDrawable()` 重试退避从 `24 ms` 收窄为 `4 ms`，确保在 120 Hz ProMotion / 144 Hz 外接屏下不因单次退避丢失多帧。

---

## 5. 阶段 2：10-bit HDR（HEVC Main10 + BT.2020 PQ）端到端设计

### 5.1 数据流架构（源采集与线上动态范围解耦）

```mermaid
flowchart LR
    DISP["Windows 目标显示器\nIDXGIFactory2 IsCurrent 刷新探测"] --> HDR_SRC{"显示器开启\n系统 HDR?"}
    HDR_SRC -- "否 (SDR 屏)" --> BGRA["WGC / DXGI\nB8G8R8A8_UNORM"]
    HDR_SRC -- "是 (HDR 屏)" --> FP16["WGC / DuplicateOutput1\nR16G16B16A16_FLOAT (scRGB)"]
    BGRA --> VP["D3D11 VideoProcessor\nNV12 / AYUV (8-bit SDR)"]
    FP16 --> CS["离线编译 cs_5_0 Compute Shader\nTyped UAV 单趟转换"]
    CS -- "HDR10 + NVENC RGB" --> RGB10["PQ OETF 后前置分流\n10-bit PQ RGB -> ABGR10/ARGB10"]
    CS -- "HDR10 + YUV" --> YUV10["BT.2020 PQ -> YCbCr 量化\nP010 (4:2:0) / Y410 (4:4:4)"]
    CS -- "默认/回落 SDR" --> SDR_OUT["Host 色调映射 -> BT.709\nNV12 (4:2:0) / AYUV (4:4:4)"]
    RGB10 --> ENC["HEVC Main10 / RExt 硬编\n首帧 & 流变化校验 SPS VUI"]
    YUV10 --> ENC
    SDR_OUT --> ENC
    VP --> ENC
    ENC --> QUIC["QUIC 闭合 GOP 流\n29B 段头 + 单调配置代"]
    QUIC --> VT["macOS VideoToolbox\n按 SPS VUI 硬解 x420 / x444"]
    VT --> EDR{"显示器 Potential EDR > 1.0?"}
    EDR -- "是 (XDR/HDR)" --> METAL_EDR["rgba16Float EDR 图层\n按实时 Headroom 软膝盖滚降"]
    EDR -- "否 (SDR 屏)" --> METAL_TM["bgra8Unorm 图层\nBT.2020 PQ -> Filmic ToneMap -> BT.709"]
```

### 5.2 Windows 端 HDR 探测、高光保留采集、Compute Shader 与 MFT 校验

1. **防陈旧动态 HDR 探测与高光保留采集**：
   - 探测目标 `HMONITOR`（单窗口跟随 `MonitorFromWindow` 及 `WM_DISPLAYCHANGE` 动态刷新）时，**必须先检查 `IDXGIFactory2::IsCurrent()`，为 `false` 时重建工厂**再枚举匹配 `HMONITOR` 的 `IDXGIOutput6::GetDesc1()`，不可依赖缓存工厂或假设 WGC 池会自动改格式：
     - `ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020` 判定当前显示器开启系统 HDR；
     - 通过 `DisplayConfigGetDeviceInfo(DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL)` 读取系统 SDR 白点（`sdr_white_nits = raw * 80 / 1000`，钳制至 `[80, 1000]`）。
   - **源采集格式由显示器决定，输出格式由协商决定**：只要目标显示器开启系统 HDR——**即便当前会话默认 `prefer_hdr == false`、连接 `minor < 2` 旧端或回落 SDR**——采集端均使用 `R16G16B16A16_FLOAT`（WGC `DirectXPixelFormat::R16G16B16A16Float`；DXGI 兜底由会硬裁切 HDR 高光到 BGRA8 的旧 `IDXGIOutput1::DuplicateOutput` 升级为 **`IDXGIOutput5::DuplicateOutput1` 请求 FP16**，并保留现有主屏、光标与目标限制），避免 DWM 在 >80 nits 截断常规 200–300 nits 桌面或 HDR 画面过曝。
2. **合规 D3D11 转换管线（收敛为 `cs_5_0` Compute Shader，且 RGB 后端与 YUV 后端在矩阵前严格分流，`RD-057`）**：
   - 严格遵守 D3D11 FL 11.0 规范（`P010` 为可选格式、`OMSetRenderTargets` 禁止绑定不同宽高的 Y/UV RTV、`Y410` 无 RenderTarget 支持）：
   - **主路径：离线编译内嵌的单趟 `cs_5_0` Compute Shader（写 Typed UAV，零 `d3dcompiler_47.dll` 运行时依赖）**：
     - 每个线程处理 `2×2` 像素块，单次读取 `RGBA16F`：
       - **HDR10 分支步骤 1（公共线性光 → PQ RGB）**：`scRGB` 线性值（`1.0 = 80 nits`）乘 `80.0 / 10000.0` 归一化 → 标准 BT.709→BT.2020 线性矩阵 → SMPTE ST.2084 PQ OETF，产出 `[0.0, 1.0]` 的 **10-bit PQ RGB**。
       - **HDR10 分支步骤 2（在 YCbCr 矩阵之前分流 RGB 输入后端，`RD-057`）**：
         - **NVENC 10-bit 4:4:4 RGB 路径（`ABGR10` / `ARGB10`）**：**直接将步骤 1 产出的 PQ RGB** 按驱动约定的 10-bit RGB 通道顺序（`A2B10G10R10` / `A2R10G10B10`，绝不经过 BT.2020 NCL YCbCr 矩阵或 YCbCr Video Range 偏置）写入 Typed UAV，由 NVENC 编码器内部执行 RGB → BT.2020 YCbCr 4:4:4 转换。
       - **HDR10 分支步骤 3（YUV 输入后端 `P010` / `Y410`）**：将步骤 1 产出的 PQ RGB 经 BT.2020 NCL YCbCr 矩阵（`Y = 0.2627*R' + 0.6780*G' + 0.0593*B'`、`Cb = (B' - Y) / 1.8814`、`Cr = (R' - Y) / 1.4746`）→ 10-bit Video Range 量化 `Y ∈ [64, 940]`、`Cb/Cr ∈ [64, 960]`：
         - 写入 `P010`（`R16_UNORM` / `R16G16_UNORM` UAV 时输出归一化值 **`round(code10) * 64.0 / 65535.0`**，或绑定 `R16_UINT` / `R16G16_UINT` UAV 直写 **`uint(code10) << 6`**——**严禁向 `UNORM` 视图直接输出左移整数 `[4096, 60160]` 导致全白饱和**）；
         - 写入 `Y410`（经试建验证的 `DXGI_FORMAT_Y410` 纹理与 Typed UAV）。
       - **HDR 源 → SDR 输出分支（`prefer_hdr = false` / 旧端 / 降级）**：按 `sdr_white_nits` 将 scRGB 归一化后执行平滑 Filmic 色调映射 → sRGB OETF → BT.709 Video Range，输出 `NV12` / `AYUV`。
     - **受控备选（仅 `P010`）**：若目标显卡 `P010` Typed UAV 创建失败但平面 RTV 可用，允许 `P010` 降级为**双 Pass Pixel Shader**（Pass 1 `W×H` 视口写 `R16_UNORM` Y 平面；Pass 2 `W/2×H/2` 视口写 `R16G16_UNORM` UV 平面，同样使用 `round(code10) * 64.0 / 65535.0`）。
   - **运行时强校验（失败关闭）**：启动时对带真实编码绑定标志的目标纹理调用 `CheckFormatSupport` 并实际试建 UAV（或双 Pass RTV）+ 跑 1 帧合成色块 GPU 读回验证（YUV 路径校验 Y ∈ `[64, 940]`、UV ∈ `[64, 960]` 且 P010 低 6 位为 `0`；NVENC `ABGR10` RGB 路径必须校验中性黑 `(0,0,0)`、中灰与纯红/绿/蓝色块编码后再解码的 10-bit 色彩值偏差 `<= ±2 LSB`）。若 `P010` 视图不可用则关闭 `hdr10_pq` / `hevc_10bit_main10` 回落 8-bit SDR（不回退到已实测拒绝 `RGBA16F` 的 `VideoProcessor`）；若 `ABGR10` 色彩验证失败则关闭该档。
3. **HEVC Main10 MFT 配置与流重协商 SPS/VUI 校验**：
   - 配置 `MFVideoFormat_HEVC` + `eAVEncH265VProfile_Main_420_10 (2)` + `BT2020 / ST.2084 / BT2020_10 / VideoRange` 与 `MFVideoFormat_P010` 输入。
   - 强化 `mf_codec.rs::renegotiate_output_type()`：处理 Intel Arc 必触发的 `MF_E_TRANSFORM_STREAM_CHANGE` 后，不得仅匹配 `MFVideoFormat_HEVC` 与尺寸，**必须核对 `MF_MT_MPEG2_PROFILE` 并保留/重设全部 BT.2020 PQ VUI 属性**。
   - **实际码流核验**：初始化首帧 IDR 以及每次流重协商后的首帧 IDR，解析实际 HEVC SPS 验证 `profile_idc`、`chroma_format_idc`、`bit_depth` 及 VUI（原色、传输函数、矩阵、范围）；若与协商配置冲突，立即判定该档不可用并触发降级。

### 5.3 控制端 HDR10 解码与呈现（macOS 主路径 & Windows 控制端边界）

1. **macOS `VideoToolboxDecoder.swift`**：
   - 从 `CMVideoFormatDescription`（SPS VUI）自动识别位深与色度并选择对应输出像素格式：
     - 8-bit 4:2:0 → `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange`（`420v`）
     - 10-bit 4:2:0 → `kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange`（`x420`）
     - 8-bit 4:4:4 → `kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange`（`444v`）
     - 10-bit 4:4:4 → `kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange`（`x444`）
2. **macOS `MetalVideoView.swift`（10-bit 精确解包 + 无黑闪 EDR）**：
   - **10-bit 高位对齐解包**：`x420` / `x444` 的 10-bit 码值位于 16-bit 无符号通道的**高 10 位**（低 6 位恒为 `0`，采样最大值 `65472.0 / 65535.0`）。Fragment Shader 必须先按 `code10 = sample * (65535.0 / 64.0)` 还原精确 10-bit 整数码值，再套用 10-bit Video Range（Y `[64, 940]`、Cb/Cr `[64, 960]`）矩阵，严禁直接复用 8-bit 系数导致灰阶与黑位偏移。
   - **EDR 图层稳定性与实时滚降**：预编译 3 套管线（`sdr_bt709`、`hdr_pq_to_edr`、`hdr_pq_to_sdr_tonemap`），按当前 `drawable.texture.pixelFormat` 原子绑定渲染管线：
     - 当窗口所在屏 `NSScreen.maximumPotentialExtendedDynamicRangeColorComponentValue > 1.0` 时，固定启用 `wantsExtendedDynamicRangeContent = true`、`pixelFormat = .rgba16Float`、`colorspace = extendedLinearITUR_2020`（避免拖动系统亮度滑块时切换 Swapchain 像素格式造成黑闪）；每帧向 Shader Uniform 传入实时 **`maximumExtendedDynamicRangeColorComponentValue`** 与 `sdr_white_nits`（缺省 `203 nits`），执行 BT.2020 PQ → Linear nits → 参考白归一化 → 按实时 headroom 平滑软膝盖压缩高光（实时 headroom 降至 `1.0` 时平滑退化为 `[0, 1]` SDR 映射），并监听屏幕切换/EDR 变化主动触发重绘。
     - 当 `maximumPotential... <= 1.0`（普通 SDR 屏）时，使用 `.bgra8Unorm` + `sRGB/BT.709` + Filmic Tone Mapping + BT.2020→BT.709 矩阵。
3. **Windows 控制端 HDR / 4:4:4 解码呈现边界（保守不虚报原则）**：
   - 源码核查确认现有 Windows 控制端 [mf_codec.rs](../apps/windows/nn-win-platform/src/mf_codec.rs)（`MfHardwareDecoder::select_best_output_type`）仅协商 `NV12` / `RGB32`、[types.rs](../apps/windows/nn-win-platform/src/types.rs)（`DecodedPixelFormat`）无 `P010`/色彩元数据、[win_driver.rs](../apps/windows/src/win_driver.rs) 将 8/10-bit HEVC 合并处理、[d3d_window.rs](../apps/windows/nn-win-platform/src/d3d_window.rs) resize 强制回 `BGRA8` 且未配置 `ID3D11VideoContext1` 色彩空间。
   - **明确分期与失败关闭契约**：
     - 阶段 2A 与阶段 3A 聚焦 **Windows 被控端 → macOS 控制端**核心对标链路；在此期间 Windows 控制端必须保持 **`hevc_10bit_main10 = false`、`hdr10_pq = false`、`hevc_8bit_444 = false`、`hevc_10bit_444 = false`**，严禁在未打通硬解与色彩管线前广告能力位导致 Win↔Win 偏色或解码报错。
     - 阶段 2B（Windows 控制端 HDR 补齐）完整改造：`WinCodecKind` 与 `DecodedPixelFormat` 扩展至全 5 档与 `P010` + 色彩元数据、`MfHardwareDecoder` 协商 `MFVideoFormat_P010` + 独立 10-bit 硬解探针、`D3dPresenter` 升级 `IDXGISwapChain3` + resize 保持格式 + `ID3D11VideoContext1` 色彩空间设置及普通 SDR 屏色调映射 Shader；4:4:4 解码亦须先通过独立 RExt 硬解探针才允许广告。

---

## 6. 阶段 3：4:4:4 真彩（HEVC RExt 8-bit & 10-bit）设计

### 6.1 编码后端统一抽象与 Windows Host 发布链路（前置格式决策 & 区分 CPU NV12 / BGRA，`RD-030`）

打破现有 [capture.rs](../apps/windows/nn-win-platform/src/capture.rs)“先分配 `NV12` 池、拿到首帧后再建编码器”的顺序，改为**先由协商的 `VideoCodec + VideoColorSpace + 适配器类型` 选定后端并确定 `GpuInputFormat`，再分配 8 槽环形 `CaptureSurfacePool`**，同时升级 `WinCodecKind`（或直接透传 `VideoCodec`）打通 `win_driver.rs` → `capture_gate.rs` → `types.rs` 全部 5 档发布围栏：

```rust
pub(crate) enum GpuInputFormat {
    Nv12,   // 4:2:0 8-bit SDR（MFT / oneVPL / NVENC）
    P010,   // 4:2:0 10-bit HDR / SDR（MFT / oneVPL / NVENC）
    Ayuv,   // 4:4:4 8-bit SDR（oneVPL；NVENC 可按支持度选 AYUV 或 Bgra8）
    Y410,   // 4:4:4 10-bit HDR / SDR（oneVPL）
    Bgra8,  // 4:4:4 8-bit 备选直入（NVENC）
    Abgr10, // 4:4:4 10-bit 打包单平面 PQ RGB 直入（NVENC，规避 nvEncodeAPI 无打包 Y410）
}

/// 跨模块 crate 内部 CPU 帧视图（RD-030：不暴露 capture.rs 私有 CapturedPixels，显式区分两类既有回退布局）
pub(crate) enum CpuFrameView<'a> {
    /// 非零拷贝 GPU 回读或合成紧致 NV12（按编码对齐尺寸直交 NV12 编码入口，禁止再当 BGRA 转换）
    Nv12 {
        data: &'a [u8],
        coded_width: u32,
        coded_height: u32,
    },
    /// 无 ID3D11VideoDevice 时的 CPU BGRA 回退（带行步长）
    Bgra {
        data: &'a [u8],
        width: u32,
        height: u32,
        stride: usize,
    },
}

/// 保留既有三项编码器配置诊断状态供 trace 与回落使用
pub(crate) struct EncoderConfigStatus {
    pub rate_control_configured: bool,
    pub gop_configured: bool,
    pub max_bitrate_configured: bool,
}

pub(crate) trait VideoEncoderBackend: Send {
    fn input_format(&self) -> GpuInputFormat;
    fn config_status(&self) -> EncoderConfigStatus;
    fn is_hardware(&self) -> bool;
    fn supports_d3d11_zero_copy(&self) -> bool;
    fn arm(&mut self, wake: Arc<EncoderWake>);
    fn can_submit(&self) -> bool;
    fn in_flight(&self) -> usize;
    fn has_reapable(&self) -> bool;
    fn needs_poll(&self) -> bool;
    fn deadline(&self) -> Option<Instant>;
    fn request_keyframe(&mut self);
    fn set_bitrate(&mut self, bitrate_bps: u32) -> bool;
    fn encode_surface(&mut self, surface: Arc<Surface>, pts_us: u64) -> Result<Vec<EncodedPacket>, String>;
    fn encode_cpu(&mut self, frame: CpuFrameView<'_>, pts_us: u64) -> Result<Vec<EncodedPacket>, String>;
    fn poll(&mut self) -> Result<Vec<EncodedPacket>, String>;
}
```

- `MfHardwareEncoder::encode_cpu` 对 `CpuFrameView::Nv12` 直连 `encode_nv12`（承接 `capture.rs` 非零拷贝回读与静止源合成 NV12 请求 IDR 测试），对 `CpuFrameView::Bgra` 直连 `encode_bgra`，彻底避免误把 NV12 当 BGRA 二次转换。

### 6.2 阶段 3A：Intel oneVPL（`libmfx64-gen.dll`）零拷贝后端

针对 Intel Arc B390 及 Intel Core Ultra / Arc / 11 代+核显，固定唯一清晰、不混用 ABI 层级的初始化与生命周期契约：

1. **单一可信加载路径（严格不混用 Dispatcher 与 Runtime API）**：
   - 通过采集 `ID3D11Device` 的 `DXGI_ADAPTER_DESC` 校验 `VendorId == 0x8086` 并提取 **`AdapterLuid`**。
   - **选定路线：零外带 DLL 直载 Intel oneVPL Runtime 实现库（`libmfx64-gen.dll`）**：
     - 通过 SetupAPI / CfgMgr 匹配相同 `AdapterLuid` 的 Intel 显示适配器 PnP 设备软件键，读取官方值 **`DriverStorePathForVPL`**（规范化路径后**强制校验前缀位于 `%SystemRoot%\System32\DriverStore\FileRepository\`**，并校验目标 `libmfx64-gen.dll` 位于该受信任目录；备选仅允许 `LOAD_LIBRARY_SEARCH_SYSTEM32` 下的 `libmfx64-gen.dll`，严禁扫描工作目录、PATH 或通配遍历多显卡注册表）。
     - 使用 `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)` 加载，**仅绑定 Runtime 实现层真实导出**：`MFXQueryImplsDescription`、`MFXReleaseImplDescription`、`MFXInitialize`（验证 `API 2.x` 且支持 `D3D11 + HEVC RExt`），以及标准会话函数 `MFXVideoCORE_SetHandle(MFX_HANDLE_D3D11_DEVICE)`、`MFXVideoCORE_SetFrameAllocator`、`MFXVideoENCODE_Query`、`MFXVideoENCODE_Init`、`MFXVideoENCODE_GetVideoParam`、`MFXVideoENCODE_EncodeFrameAsync`、`MFXVideoCORE_SyncOperation`、`MFXVideoENCODE_Reset`、`MFXClose`（**严禁从实现库绑定属于上层 Dispatcher 的 `MFXLoad` / `MFXCreateSession`**；若未来决定引入官方 `libvpl` Dispatcher，则整体切换为 `MFXLoad + MFXSetConfigFilterProperty(AdapterLuid) + MFXCreateSession`，禁止两层混用）。
2. **D3D11 零拷贝、16-bit 码率乘数与 HEVC High Tier 配置**：
   - `CodecId = MFX_CODEC_HEVC`、`CodecProfile = MFX_PROFILE_HEVC_REXT`、`LowPower = MFX_CODINGOPTION_ON`（走 Arc VDBOX）、`TargetUsage = 7`、`GopRefDist = 1`、`GopPicSize = fps * 5`、`AsyncDepth = 4`、`IOPattern = MFX_IOPATTERN_IN_VIDEO_MEMORY`。
   - 8-bit 4:4:4：`FourCC = MFX_FOURCC_AYUV`、`ChromaFormat = MFX_CHROMAFORMAT_YUV444`、`BitDepth = 8`。
   - 10-bit 4:4:4 HDR：`FourCC = MFX_FOURCC_Y410`、`ChromaFormat = MFX_CHROMAFORMAT_YUV444`、`BitDepth = 10` + `mfxExtVideoSignalInfo`（`9 / 16 / 9`, video range）。
   - **突破 `mfxU16` 65.5 Mbps 限制**：`mfxInfoMFX` 的 `TargetKbps`、`MaxKbps`、`BufferSizeInKB`、`InitialDelayInKB` 均为 `u16`（最大 `65535`）。必须统一设置 **`BRCParamMultiplier = 16`**（使有效上限超 `1 Gbps`），并将四个参数按同一乘数换算后调用 `Init` / `Reset` 再通过 `MFXVideoENCODE_GetVideoParam` 回读核实；4K `> 120 fps` 或 `> 120 Mbps` 时设置 `CodecLevel = MFX_LEVEL_HEVC_61 / 62 | MFX_TIER_HEVC_HIGH`。`Reset` 失败时返回 `false` 保持原生效值，绝不伪造成功。
3. **输入表面锁与输出同步解耦（防覆写花屏）**：
   - 绝不把 `SyncOperation` 返回等同于输入纹理可回收：`EncodeFrameAsync` 返回 `MFX_ERR_MORE_DATA` 时可能已接纳并锁定输入表面（`Data.Locked > 0`）却尚未产生 `mfxSyncPoint`。
   - 为每个在途输入槽位维护固定内存地址（pinned/boxed）的 `mfxFrameSurface1` 与关联 `Arc<Surface>` 及外部分配器生命周期；输入归还与输出同步分开记账，**仅当同时满足 `Data.Locked == 0`、关联输出完成且 `surface.poll_gpu_complete()` 全部就绪后，才释放 `Arc<Surface>` 回采集池**（`CaptureSurfacePool` 依赖 `Arc::strong_count == 1` 判定可复用）。
   - 若 `SyncOperation` 超时，立即标记当前编码器代号失效并隔离退役（在所有表面解锁前绝不覆盖或提前销毁被锁纹理），触发上层有界重建/回退。
4. **分层与分档真机探测（目标分辨率 + 帧率档位实测验证，`RD-036`）**：
   - `probe_hevc_444_hardware_encoder()` 先以 `640×480` 快速筛选候选，**随后必须以目标 `3840×2160` 试建 `Init`（按 `144 fps` 与 `60 fps` 依次验证目标帧率与所需 High Tier）并产出至少 1 张经 SPS 解析核实（`profile_idc == 4`、`chroma_format_idc == 3`、目标位深与 VUI 一致）的真实 IDR**；仅通过 `60 fps` 档时必须将 `CodecCapabilities::max_fps_444 = 60`（严禁在 `max_fps = 144` 且 `max_fps_444 = 0` 下虚报 4K144 4:4:4）。

### 6.3 阶段 3B：NVIDIA NVENC（`nvEncodeAPI64.dll`）动态加载后端

- 当 `VendorId == 0x10DE` 时，使用 `LoadLibraryExW("nvEncodeAPI64.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)` 加载驱动库获取 `NvEncodeAPICreateInstance`（纯 Rust FFI）。
- 绑定采集 `ID3D11Device`（`NV_ENC_DEVICE_TYPE_DIRECTX`），明确采用 NVENC 原生支持的单平面输入格式：**8-bit 4:4:4 优先验证 `NV_ENC_BUFFER_FORMAT_AYUV` 或 `NV_ENC_BUFFER_FORMAT_ARGB/BGRA`；10-bit 4:4:4 使用 `NV_ENC_BUFFER_FORMAT_ABGR10` / `ARGB10`（按 §5.2.2 步骤 2 直入 10-bit PQ RGB，绝不送入 YCbCr 量化结果）**，配合 `NV_ENC_HEVC_PROFILE_FREXT_GUID`、`chromaFormatIDC = 3`、`NV_ENC_PRESET_P1_GUID`、`NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY`，高码率/高刷时显式设置 `NV_ENC_TIER_HEVC_HIGH`，并校验编码内部 RGB→BT.2020 YCbCr 转换及解码色块（失败关闭该档）。
- **AMD 显卡**：在 `VideoEncoderBackend` 预留扩展点；未实现 RExt 后端前自动走 4:2:0 `MfHardwareEncoder`。

### 6.4 macOS 端 4:4:4 全链路、1:1 可见矩形与 Mac Host HDR / 确认边界

1. **硬编与硬解分离实测（修复 SDK 符号、分档上限与探测方法）**：
   - **控制端硬解探测**（解码器不接受压缩 `ProfileLevel`）：内置合法 4K HEVC RExt（8-bit 与 10-bit，含 Level 6.1/6.2 High Tier）`VPS/SPS/PPS + IDR` 样本构造 `CMVideoFormatDescription`，以 `RequireHardwareAcceleratedVideoDecoder` 创建 `VTDecompressionSession`，**校验 `UsingHardwareAcceleratedVideoDecoder == true` 且成功解出首帧并核实输出 `CVPixelBuffer` 为 `444v` / `x444`** 后才声明 `hevc_8bit_444` / `hevc_10bit_444`，并如实填写 `max_fps_444` / `max_fps_hdr10`。
   - **被控端硬编探测**（本机 macOS SDK `VTCompressionProperties.h` 未导出公开 `kVTProfileLevel_HEVC_Main444*_AutoLevel` C 符号）：使用运行时 `CFString` `"HEVC_Main444_AutoLevel"` / `"HEVC_Main44410_AutoLevel"`，**显式校验 `VTSessionSetProperty == noErr`**（补齐 `VideoToolboxEncoder.swift` 当前未检查返回值的属性设置），校验 `UsingHardwareAcceleratedVideoEncoder == true`，并实际编码 1 帧核实输出 SPS `profile_idc == 4` 与位深/色度。
2. **1:1 真彩边缘与鼠标坐标统一可见矩形（消除填充边与指针偏移）**：
   - `media.rs` 与 `mf_codec.rs` 区分编码对齐尺寸（如 `1920×1088`）与内容可见尺寸（如 `1910×1074`，仅右下填边、原像素绝不拉伸）。
   - 将每帧可见矩形（`visibleWidth × visibleHeight`）随帧元数据贯通 `NNCoreBridge.swift` → `VideoTimeline.swift` → `MetalVideoView.swift`。Metal 渲染按可见矩形计算纹理 UV（若解码器已通过 `CVImageBufferCleanRect` 裁切则按实际平面尺寸避免重复裁切），1:1 原始像素模式采用 `nearest` 采样，鼠标点击坐标按同一可见矩形反算，实现 1px 彩色细线零糊化、零填充边外露、零四角点击偏移。
3. **Mac 作为被控端（Host）高规格与 HDR 完整契约（`RD-020`）**：
   - 在未接入 `NnHostVideoCallbacksV2` 确认回调前，Mac Host 维持保守 `minor = 0`（`<= 60 fps`、不广告 HDR / 4:4:4）。
   - **Mac Host HDR 采集、输入样本校验与 VT 色彩契约（严禁仅凭 10-bit 像素格式或 VUI 标签广告 `hdr10_pq`）**：
     - 仅在 Apple Silicon `macOS >= 15` 上通过显示器 EDR 能力查询真实 `host_hdr_active`；
     - **显式目标采集配置（修正本机 SDK 符号与预设默认差异）**：本机 macOS SDK 真实预设符号为 `SCStreamConfigurationPresetCaptureHDRStreamCanonicalDisplay`（Swift `.captureHDRStreamCanonicalDisplay`），实测其默认返回 `DisplayP3_PQ + ITU_R_709_2 + Full Range 'xf44'`，而单设 `.captureDynamicRange = .hdrCanonicalDisplay` 仍保持 8-bit `'420v'`。因此协商 `Hdr10PqBt2020` 时，`ScreenCapturer.swift` 必须显式配置 `captureDynamicRange = .hdrCanonicalDisplay`、`colorSpaceName = CGColorSpace.itur_2100_PQ`、`colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_2020` 与协商档对应的视频范围 10-bit 像素格式（`4:2:0` 为 `'x420'`，`4:4:4` 为 `'x444'`；或 `macOS >= 26` 原生 HDR10 预设）。
     - **实收 `CVPixelBuffer` 附件核验与显式像素转换**：探测、开流及配置变更的首个有效样本必须读取实际 `CVPixelBuffer` 的像素格式与 `CVImageBuffer` 色彩附件（原色、传递函数、矩阵、Full/Video Range）。凡实收样本并非真实 **`BT.2020 + ST.2084 PQ + BT.2020 NCL + Video Range`**（例如 `SCStream` 仅提供 Full Range `'xf44'` / `DisplayP3_PQ` / `'RGhA'` 时），**必须先经 `VTPixelTransferSession`（或 Metal 转换管线）显式完成色域、矩阵与 Full→Video Range 转换并复验输出附件后再送入 `VTCompressionSession`**，严禁未转换像素仅靠压缩会话属性重标 VUI。
     - **VT 压缩属性与已知饱和色度闭环核验**：`VideoToolboxEncoder.swift` 显式配置 `kVTCompressionPropertyKey_ColorPrimaries = ITU_R_2020`、`kVTCompressionPropertyKey_TransferFunction = SMPTE_ST_2084_PQ`、`kVTCompressionPropertyKey_YCbCrMatrix = ITU_R_2020`（全部检查 `VTSessionSetProperty == noErr`）；启动探测与阶段 3A 验收核验输出 SPS VUI 为 **`9 / 16 / 9` 且 `video_full_range_flag == 0`**，并以**已知色度的饱和 HDR 原色色块 + 中性黑白阶梯**执行编解码闭环校验（防 P3→BT.2020 偏色与范围截断）。任一档位（如 4:4:4 HDR 或 4:2:0 HDR）不满足时**按档失败关闭（禁用该档 HDR 或保持 `hdr10_pq = false`）**。
   - **Mac Host `v2` 其他三项不变量**：① `ScreenCapturer.swift` 解除硬编码 `420YpCbCr8BiPlanarVideoRange` 与固定 `60 fps`，按协商规格提供无损色度/高刷采集源；② 接入按 `local_capture_id` 定向的码率回调，由 `nn-core` 统一按订阅分配预算、Swift 仅更新匹配且仍活跃的编码器（消除 `MultiCaptureManager.swift` 二次均分与跨连接干扰）；③ **唯一系统音频源无中断交接**：以新 `local_capture_id` 准备影子视频采集器时，准备期由旧源继续发布音频、新源预备音频就绪但不重复发布，提交瞬间原子切换唯一音频发布者并保持时间戳连续，准备失败或回滚继续保留旧音频源且维持既有 `AUDIO` 权限校验。

---

## 7. 能力协商矩阵与多级自动回落策略

### 7.1 严格约束与分档范围优先的协商决策流（`RD-036`）

`negotiate_video_profile(host_caps, ctrl_caps, prefs, host_hdr_active, preferred_codec, excluded_codecs)` 按以下顺序确定性裁决（**无交集直接返回错误，绝不无条件落回 H.264**）：

```mermaid
flowchart TD
    START["SubscribeTarget / SetStreamPreferences / DisplayChange / DecodeFailure"] --> FILTER["1. 过滤订阅硬约束与排除集\npreferred=H264_8Bit 清零全部 HEVC/4:4:4 位（含 WebRTC）\n扣除 excluded_codecs 中已失败档位"]
    FILTER --> INTERSECT{"2. 双端能力交集\n是否为空?"}
    INTERSECT -- "是" --> ERR["返回明确错误\n禁止静默强推不支持编码"]
    INTERSECT -- "否" --> CHK_HDR{"3. peer_minor>=2 且\nprefer_hdr=true 且\nhost_hdr_active=true 且\n双端 hdr10_pq=true?"}
    CHK_HDR -- "是 (HDR)" --> H444{"prefer_444=true 且\n双端 hevc_10bit_444=true?"}
    H444 -- "是" --> C5["Hevc10Bit444 + Hdr10PqBt2020\nfps 按双方 max_fps_444/hdr10 交集钳制"]
    H444 -- "否" --> H10{"双端 hevc_10bit_main10=true?"}
    H10 -- "是" --> C3["Hevc10BitMain10 + Hdr10PqBt2020\nfps 按双方 max_fps_hdr10 交集钳制"]
    H10 -- "否" --> SDR_PATH

    CHK_HDR -- "否 (SDR)" --> SDR_PATH{"4. peer_minor>=2 且\nprefer_444=true 且\n双端 hevc_8bit_444=true?"}
    SDR_PATH -- "是" --> C4["Hevc8Bit444 + SdrBt709\nfps 按双方 max_fps_444 交集钳制"]
    SDR_PATH -- "否" --> S8{"双端 hevc_8bit_main=true?"}
    S8 -- "是" --> C2["Hevc8BitMain + SdrBt709"]
    S8 -- "否" --> S1{"双端 h264_8bit=true?"}
    S1 -- "是" --> C1["H264_8Bit + SdrBt709"]
    S1 -- "否" --> ERR
```

- **默认关闭不变量**：能力位 `hevc_10bit_main10 = true` 仅表示硬件可用；只要 `prefer_hdr == false`（默认）或 `host_hdr_active == false`，绝不自动选中 `Hevc10BitMain10`（彻底修复现有 `media.rs` 在 `hevc_10bit_main10 == true` 时无条件直选 10-bit 的行为）。
- **分档安全范围不变量（`RD-036`）**：选定候选 `VideoCodec` 后，`profile.max_fps` 必须按该档位的双端实测可用上限交集钳制（定义 `effective_tier_fps(caps, tier_cap) = if tier_cap == 0 { caps.max_fps } else { caps.max_fps.min(tier_cap) }`）：4:4:4 档同时受 `max_fps_444` 约束、HDR10 档同时受 `max_fps_hdr10` 约束、`Hevc10Bit444 + Hdr10PqBt2020` 取两者交集最小值，彻底避免 4:2:0 跑 4K144 而 4:4:4 仅支持 4K60 的端点被协商出超范围帧率。

### 7.2 故障与边界场景回落表

| 故障 / 边界场景 | 检测方式 | 自动回落 / 处理行为 | 用户可见体验 |
|---|---|---|---|
| **老版本 `v0.1.1` (`minor=0`) 或 `minor=1` 互通** | 握手精确记录 `peer_minor` | 自动锁回 `Hevc8BitMain / H264_8Bit`、`max_fps <= 60 (m=0) / 120 (m=1)`、`<= 80 Mbps`、SDR BT.709；绝不下发 `VideoColorState` 或 `RequestKeyFrame` 扩展字段 | 100% 正常连接，光标与剪贴板不中断 |
| **共享目标或并发资源不足时热切** | 复核 VIEW+INPUT+租约+单订阅与 `active + shadow + retiring` 许可/自有显存/总采集显存预算 | 整组拒绝新请求、保持旧管线与原流运行，绝不半组提交或越权切档 | 清晰提示原因（如共享观看中或窗口数/显存不足），画面不黑屏 |
| **热切准备期用户松开按键/鼠标** | 进入 `switching` 暂停输入前 | 对受影响订阅已按下按键与鼠标按键执行有序释放并清账 | 绝不残留卡键或鼠标拖死 |
| **控制端当前代连续 2 个 IDR 异步硬解失败（`RD-056`）** | 控制端通过 `VIEW` 权限 `RequestKeyFrame` 携带 `(failed_codec_config_gen, failed_codec)` | Host 核验身份、当前代并排除 `failed_codec` 后按共同剩余交集自主降级（含默认 `Hevc8BitMain → H264_8Bit`）；无可行候选时仅终止该受影响订阅并报错 | 只读端与共享端均可安全降级或清晰报错，绝不无限重请坏 IDR |
| **Windows oneVPL 加载/初始化/编码运行时失败** | `LoadLibraryExW` / `MFXQueryImplsDescription` / `Init` / `SyncOperation` 超时或 SPS 校验失败 | 启动探测失败则不声明 `hevc_*_444`；运行时失败隔离旧代、经 `Prepared + Target::replace` 回退至 `MfHardwareEncoder` 4:2:0 并递增 `codec_config_gen` | 无缝降级至 4:2:0，不断连 |
| **控制端无 4:4:4 / HDR 硬解（老 Mac 或阶段 2A/3A 的 Windows 控制端）** | 硬解试建返回 `false` 或处于保守边界 | 控制端不声明对应能力位，UI 置灰并标明原因 | 杜绝 CPU 软解 4K 卡死或偏色 |
| **Host 开启系统 HDR 但默认 `prefer_hdr = false`（或连接旧端）** | `IDXGIFactory2::IsCurrent()` 刷新后 `IDXGIOutput6` 为 HDR | Host 仍用 `RGBA16F` 采集高光，经 Compute Shader 色调映射为 BT.709 SDR 输出 | 桌面不发白过曝；用户一键开 HDR 后秒切真 HDR10 |
| **控制端外接普通 SDR 屏观看 HDR 流** | `NSScreen.maximumPotentialExtendedDynamicRangeColorComponentValue <= 1.0` | Metal 自动走 Filmic Tone Mapping 管线压回 BT.709 | 不发灰、不过曝 |
| **4K 144 Hz 下显卡实际编码吞吐 < 144 fps** | `PreEncodeLatestSlot` 编码前合并 + `Cadence` 不追帧突发 | 按 GPU 实际吞吐平滑出帧，不积压延迟、不破参考链（验收单列为 `HARDWARE_LIMITED`，不伪装通过 144 标称线） | 维持最低端到端延迟 |
| **弱网或中继下开启高码率 / 4:4:4** | `AbrController` 观测 RTT 排队延迟、丢包或中继 12 Mbps 静态路径上限 | **大帧（`> 216,000 B`）与 IDR 仅走 QUIC 可靠流**，拥塞降速期暂停冗余副本；共享编码下对无法承载的慢路单路限流/暂停不拖累健康路；ABR 将码率压回单帧 `<= 216,000 B` 区间后再按需启用 10–25% RS-FEC（`datagram_send_buffer_size = 512 KiB`） | 优先保跟手，绝不因大帧双倍发包或共享超发冲垮慢路/中继 |

---

## 8. 显存与并发许可预算、改动清单与量化验收规划

### 8.1 精确显存记账、自有配额与总采集显存分列（`capture_surface.rs` & `win_driver.rs` & `RD-038`）

1. **按真实 `DXGI_FORMAT` 精确记账**：改造 [capture_surface.rs](../apps/windows/nn-win-platform/src/capture_surface.rs)（当前对非 `NV12` 一律按 `4 B/px` 记账，会漏计 `RGBA16F` 一半、多计 `P010` 33%），按对齐后每像素字节精确计费：

| 纹理格式 | 精确字节/像素 | 单张 4K（3840×2160） | 8 槽自有环形池 | 归属与备注 |
|---|---:|---:|---:|---|
| `NV12`（4:2:0 8-bit） | 1.5 B/px | 11.9 MiB | 95.0 MiB | 自有输出池（`TEXTURE_BYTES`） |
| `P010`（4:2:0 10-bit） | 3.0 B/px | 23.7 MiB | 189.8 MiB | 自有输出池（`TEXTURE_BYTES`） |
| `AYUV` / `Y410` / `BGRA8` / `ABGR10` | 4.0 B/px | 31.6 MiB | 253.125 MiB | 自有输出池（`TEXTURE_BYTES`） |
| `RGBA16F`（WGC / DXGI HDR 外部源池） | 8.0 B/px | 63.3 MiB | 3 槽 WGC = **189.844 MiB** | 外部系统池（不计入 `TEXTURE_BYTES`，单独计入总采集显存预检） |

2. **自有纹理配额与含 WGC 总采集显存双轨预检规则（消除 `1771.9 MiB > 1536 MiB` 矛盾，`RD-038`）**：
   - 保持 [win_driver.rs](../apps/windows/src/win_driver.rs) 稳态并发采集硬上限 **`MAX_CONCURRENT_CAPTURES = 4`**。
   - **轨道 A — 自有纹理配额（`capture_surface.rs::MAX_TEXTURE_BYTES = 1536 MiB`）**：仅统计 `Surface::allocate` 分配的自有纹理。2 路 4K 4:4:4 在播 + 2 路影子准备的自有输出池为 `4 × 253.125 = 1012.5 MiB <= 1536 MiB`；全部退订后 `TEXTURE_BYTES` 必须精确归 `0`。
   - **轨道 B — 含 WGC/DXGI 外部源池的总采集显存预算（`TOTAL_CAPTURE_VRAM_BUDGET = 2048 MiB`）**：由于系统 HDR 开启时每路还持有 3 槽 `RGBA16F` WGC 源缓冲（`189.844 MiB`），2 窗 HDR 4:4:4 并发热切（4 条管线）总采集表面显存为 `4 × (253.125 + 189.844) = 1771.875 MiB <= 2048 MiB`。热切发起前先对在途 `nn-retire` 回收线程做有界排空，再联合核验三项条件全部满足：
     1. **`active + shadow + retiring <= MAX_CONCURRENT_CAPTURES (4)`**；
     2. **`projected_owned_texture_bytes <= 1536 MiB`**；
     3. **`projected_owned_texture_bytes + projected_wgc_source_bytes <= min(2048 MiB, available_adapter_vram_budget)`**（通过 `IDXGIAdapter3::QueryVideoMemoryInfo` 查询当前适配器可用显存余量，不再无条件保证低显存设备支持 2 窗 HDR 4:4:4 并发热切）。
   - **1–2 窗场景**：满足上述三项预检时执行全组并发影子准备与一次性原子提交；**3–4 窗或低显存设备预检不通过时**，默认**整组失败关闭、保留旧流并向用户提示明确原因（窗口数/显存不足）**，绝不半组提交。

### 8.2 分阶段改动文件清单与量化验收标准

验收统一固定高复杂度运动测试源、同档屏幕刷新率、2 s 预热及 30 s 稳态窗口，并**分列统计编码输出、接收、解码与可见呈现（不重复新帧）四段指标**（不以单段指标或匹配率冒充端到端达标，`RD-039`）：

| 阶段 | 核心涉及文件 | 量化验收标准（Windows Intel Arc B390 → Mac M5 真机） |
|---|---|---|
| **阶段 0**：修 H.264 兼容性 | [mf_codec.rs](../apps/windows/nn-win-platform/src/mf_codec.rs)、[VideoToolboxDecoder.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoToolboxDecoder.swift) | 合成 4K60 H.264 连续 30 s 解码 **≥ 59 fps**、**0 解码失败**、宽高全为 `3840×2160`；完成 `IDR+P1+P2` 抓包与按类型 VPS/SPS/PPS 独立缓存改造 |
| **阶段 1**：4K 144 Hz + 500 Mbps + C-ABI `v2` | [proto.rs](../crates/nn-core/src/proto.rs)、[media.rs](../crates/nn-core/src/media.rs)、[transport.rs](../crates/nn-core/src/transport.rs)、[host_video.rs](../crates/nn-core/src/transport/host_video.rs)、[video_send.rs](../crates/nn-core/src/video_send.rs)、[video_receive.rs](../crates/nn-core/src/video_receive.rs)、[abr.rs](../crates/nn-core/src/abr.rs)、[nn_core.h](../crates/nn-core/include/nn_core.h)、[ffi.rs](../crates/nn-core/src/ffi.rs)、`crates/nn-jni`、`crates/nn-web`、[app_engine.rs](../apps/windows/src/app_engine.rs)、[control_ui.rs](../apps/windows/nn-win-platform/src/control_ui.rs)、[capture.rs](../apps/windows/nn-win-platform/src/capture.rs)、[pacing.rs](../apps/windows/nn-win-platform/src/pacing.rs)、[mf_codec.rs](../apps/windows/nn-win-platform/src/mf_codec.rs)、[NNCoreBridge.swift](../apps/macos/Sources/NNRemoteCore/NNCoreBridge.swift)、[VideoTimeline.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoTimeline.swift)、[VideoToolboxEncoder.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoToolboxEncoder.swift)、[MetalVideoView.swift](../apps/macos/Sources/NNRemoteCore/Controller/MetalVideoView.swift)、[ScreenCapturer.swift](../apps/macos/Sources/NNRemoteCore/Host/ScreenCapturer.swift)、[NNRemoteApp.swift](../apps/macos/Sources/NNRemote/NNRemoteApp.swift) | ① **120 Hz 档**：编码、接收、解码与**可见呈现（不重复新帧）均 ≥ 118 fps**、0 次 >100 ms 停顿；**144 Hz 档**：在 144 Hz 屏上编码、接收、解码与**可见呈现均 ≥ 138 fps**、0 次 >100 ms 停顿（**禁用匹配率替代通过**；若受被测硬件物理硬编极限如 Arc B390 `134.1 fps` 限制未达 `138 fps`，须显式标记为 `HARDWARE_LIMITED` 未达标称线并单列四段数据）；② **500 Mbps 档压测**：≥ 1 Gbps 局域网与固定高复杂度源下 30 s 稳态**媒体码率 ≥ 450 Mbps**（区分总发送线速）、0 次假拥塞重置、首个 400 KiB+ IDR 到达 **< 45 ms**、带宽骤降（500→100 Mbps）记录应用队龄、旧段停止与可见恢复时延；③ **IDR 写阻塞与排空过渡注入**：144 fps 低 RTT 下注入 `35 / 42 / 79 ms` 本地 IDR 写阻塞（同时覆盖**共享目标持续产帧且 `P12` 在 `P1` 写完前到达**、**排空期单帧写 3 ms**、**独占 500 Mbps 前端合并排空**及接收端短暂满队场景），验证 `IDR + P1..P12+` 在同一 `segment_id` 内完整可解码并回落稳态、0 次误 `reset_stream` / `suspended`（`> 80 ms` 或超排空上界 `D` 触发整段取消并有界恢复）；④ **异构双窗与共享中继单测**：4K60 SDR (`25`) + HDR (`50`) 双窗不超各自上限，直连 `25` + 中继 `12` 共享目标不向中继超发且不拖低直连，分账一致；⑤ 60 fps 片源在 144 Hz 档保持 ~60 fps 零空转，**`minor = 0 / 1 / 2` 混连**老端不收未知消息、光标与剪贴板正常 |
| **阶段 2**：10-bit HDR（2A Win→Mac；2B Win 控制端） | [media.rs](../crates/nn-core/src/media.rs)、[proto.rs](../crates/nn-core/src/proto.rs)、[transport.rs](../crates/nn-core/src/transport.rs)、[host_video.rs](../crates/nn-core/src/transport/host_video.rs)、[video_send.rs](../crates/nn-core/src/video_send.rs)、[video_receive.rs](../crates/nn-core/src/video_receive.rs)、[ffi.rs](../crates/nn-core/src/ffi.rs)、[win_driver.rs](../apps/windows/src/win_driver.rs)、[capture_gate.rs](../apps/windows/src/app_engine/capture_gate.rs)、[types.rs](../apps/windows/nn-win-platform/src/types.rs)、[capture.rs](../apps/windows/nn-win-platform/src/capture.rs)、[capture_surface.rs](../apps/windows/nn-win-platform/src/capture_surface.rs)、新增 `hdr_shader.rs`（`cs_5_0`）、[mf_codec.rs](../apps/windows/nn-win-platform/src/mf_codec.rs)、[VideoToolboxDecoder.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoToolboxDecoder.swift)、[MetalVideoView.swift](../apps/macos/Sources/NNRemoteCore/Controller/MetalVideoView.swift)；（2B 追加 [d3d_window.rs](../apps/windows/nn-win-platform/src/d3d_window.rs) 与 Windows 控制端 P010 解码） | ① Windows 系统开启 HDR 但默认 `prefer_hdr = false` 时，会话**保持 `SdrBt709`** 且经 Host 色调映射无 >80 nits 截断过曝；② 工具栏/设置一键开启 `prefer_hdr = true` 零重连热切为 `Hevc10BitMain10 + Hdr10PqBt2020`（首帧及流重协商后 SPS VUI 校验通过、GPU 读回 Y/UV 码值合规）；③ Mac XDR 屏触发 EDR 高光且拖动亮度滑块无黑闪，普通 SDR 屏 Filmic 色调映射正常；④ 会话中途开关系统 HDR 无断连恢复；⑤ 异步硬解连败上报单测覆盖默认 `Hevc8BitMain → H264_8Bit`、仅 `VIEW` 权限、共享目标、迟到旧代忽略与无候选终态；⑥ 同步连接的 `minor = 0/1` 老端不收 `VideoColorState`、无推送中断；⑦ 2A 阶段 Windows 控制端严格不广告 HDR/Main10 |
| **阶段 3A**：4:4:4（Intel oneVPL + Apple VT） | 新增 `encoder_backend.rs`、`onevpl_codec.rs`（Windows）、[win_driver.rs](../apps/windows/src/win_driver.rs)、[capture_gate.rs](../apps/windows/src/app_engine/capture_gate.rs)、[types.rs](../apps/windows/nn-win-platform/src/types.rs)、[capture.rs](../apps/windows/nn-win-platform/src/capture.rs)、[capture_surface.rs](../apps/windows/nn-win-platform/src/capture_surface.rs)、[NNCoreBridge.swift](../apps/macos/Sources/NNRemoteCore/NNCoreBridge.swift)、[VideoTimeline.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoTimeline.swift)、[VideoToolboxDecoder.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoToolboxDecoder.swift)、[VideoToolboxEncoder.swift](../apps/macos/Sources/NNRemoteCore/Media/VideoToolboxEncoder.swift)、[MetalVideoView.swift](../apps/macos/Sources/NNRemoteCore/Controller/MetalVideoView.swift)、[ScreenCapturer.swift](../apps/macos/Sources/NNRemoteCore/Host/ScreenCapturer.swift)、[MultiCaptureManager.swift](../apps/macos/Sources/NNRemoteCore/Host/MultiCaptureManager.swift) | ① Intel Arc B390 从 `DriverStorePathForVPL` 安全直载 `libmfx64-gen.dll`（`MFXInitialize` + `BRCParamMultiplier = 16` + `Data.Locked == 0` 回收），分档探测与实测跑通 `Hevc8Bit444`（`AYUV`）与 `Hevc10Bit444`（`Y410`）零拷贝硬编，且保留 `CpuFrameView::Nv12` 非零拷贝与静止源 IDR 测试（零 BGRA 误转）；② Apple M5 硬解 `444v / x444` 零掉帧，Mac Host 仅在满足 `SCStream` HDR 动态范围 + VT BT.2020 PQ 属性与 SPS VUI 核验后才广告 `hdr10_pq`；③ **两个入口（工具栏与设置）各连续 10 轮** `00→10→11→01→00` 开关与故障注入（媒体早于 Ack、丢失 `VideoColorState`、延迟 FEC、第 2 窗准备失败、撤权、运行时 `5→3→2` 回退）：0 旧代回显、0 半组提交、0 粘键/鼠标残留、0 音频丢失、0 跨目标改码；④ 1px 彩色边缘 + `1910×1074` 补齐 `1920×1088` 四角点击验证：边缘锐利无色度扩散、无填充边外露、零指针偏移；⑤ WebRTC 订阅仍强制 `H264_8Bit`，无 4:4:4 硬件设备无感回落 4:2:0 |
| **阶段 3B**：4:4:4（NVIDIA NVENC） | 新增 `nvenc_codec.rs`（Windows） | 动态加载 `nvEncodeAPI64.dll`（`AYUV`/`BGRA` 与 **PQ RGB 前置分流 `ABGR10`/`ARGB10`** + `NV_ENC_TIER_HEVC_HIGH`）对接 `VideoEncoderBackend`，中性黑/中灰/三原色 10-bit 色彩偏差 `<= ±2 LSB` 校验通过，通过静态与单测校验并预留 NVIDIA RTX 真机验收项 |

### 8.3 设计推翻与证伪条件（Falsification Conditions）

若后续原型验证出现以下任一结果，则对应方案分支被证伪，须按预设退路调整设计后再推进：
1. **阶段 0 门槛未达标**：合成 4K60 H.264 连续 30 s `< 59 fps` 或出现任何解码失败 → 阻断阶段 1。
2. **IDR 排空过渡与高刷验收证伪**：144 fps 低 RTT 共享目标持续产帧（`P12` 早于 `P1` 写完到达）或独占 500 Mbps 目标注入 `35 / 42 / 79 ms` 本地 IDR 写阻塞后，在有排空余量时若 `P1..P12+` 发生任何中途 `reset_stream` / `suspended`、或在持续拥塞下超过 `D = t_done + max(80 ms, 2 * hol)` 仍未熔断，或把 `120 / 120 / 120 / 60 fps` 样本送入 144 Hz 判据未判未达标 → 必须重修发送队列或验收脚本。
3. **D3D11 Typed UAV 与色彩正确性证伪**：在 Intel Arc B390 或主流 RTX 显卡上，对编码纹理创建 `P010` / `Y410` Typed UAV 失败或 4K `cs_5_0` 耗时 `> 1.0 ms` → `P010` 切双 Pass Pixel Shader，`Y410` 评估中间 UAV + `CopyResource` 或回退 4:2:0；NVENC `ABGR10` 路径中性黑/原色色块解码偏差 `> ±2 LSB`，或 Mac Host 在未转换 Display P3 / `ITU_R_709_2` / Full Range `'xf44'` 样本下放行 `hdr10_pq = true`、或输出 VUI 非 `9 / 16 / 9` / `video_full_range_flag != 0` / 饱和 HDR 原色编解码失配 → 立即关闭对应档位。
4. **帧长与发送窗口边界证伪**：约束编码突发后 4K 4:4:4 10-bit 必需 IDR 仍稳定超过 `8 MiB`，则改为按连接协商帧长上限；若 `16 MiB` `send_window` 在 5/20/40 ms RTT 500 Mbps 下通过 trace 证实流控停顿且小步扩容不恶化 500→100 Mbps 带宽骤降恢复时延，再上调相应窗口。
5. **热切与双轨显存边界证伪**：连续 10 轮热切及故障注入出现任一旧代回显、粘键、音频源丢失、跨目标改码、异构双窗/中继超发、自有 `TEXTURE_BYTES > 1536 MiB`、含 WGC 源池总采集表面显存 `> 2048 MiB` 或退订后 `TEXTURE_BYTES != 0` → 必须修正事务或退回单窗热切后再放行。

---

## 9. 已确认的设计决策

1. **默认开关策略（已确认）**：`HDR` 与 `4:4:4 真彩` 均**默认关闭**，在顶部工具栏与设置中提供一键实时热切换（日常 4:2:0 省带宽稳跑高刷，写代码/修图/看 HDR 时按需开启）。
2. **阶段 3 显卡范围（已确认）**：阶段 3A 先打通并真机验通 **Intel oneVPL (`libmfx64-gen.dll`) + Apple Silicon VideoToolbox** 4:4:4 全链路；阶段 3B 再补齐 **NVIDIA NVENC (`nvEncodeAPI64.dll`)** 动态加载后端。
3. **当前落盘与实施范围（已确认）**：本设计文档已定稿落盘至 `docs/VIDEO_HIGH_SPEC_DESIGN.md`，按阶段 0 → 阶段 1 → 阶段 2 → 阶段 3A / 3B 依次推进业务实施与真机验收。

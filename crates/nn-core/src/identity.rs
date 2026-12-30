use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use iroh::{EndpointId, SecretKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use crate::error::{NnError, Result};

/// 配对票据文本前缀（可放入二维码或剪贴板带外传递）。
pub const TICKET_PREFIX: &str = "nnr1:";
pub const TICKET_VERSION: u16 = 1;

/// 细粒度入站授权掩码（严禁将“可看”与“可控/剪贴板/文件”混为一谈）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PermissionMask(u32);

impl PermissionMask {
    pub const NONE: Self = Self(0);
    pub const VIEW: Self = Self(1 << 0);
    pub const INPUT: Self = Self(1 << 1);
    pub const WINDOW_MANAGE: Self = Self(1 << 2);
    pub const AUDIO: Self = Self(1 << 3);
    pub const CLIPBOARD_READ: Self = Self(1 << 4);
    pub const CLIPBOARD_WRITE: Self = Self(1 << 5);
    pub const FILE_TRANSFER: Self = Self(1 << 6);

    pub const READ_ONLY: Self = Self(Self::VIEW.0);
    pub const FULL_CONTROL: Self = Self(
        Self::VIEW.0
            | Self::INPUT.0
            | Self::WINDOW_MANAGE.0
            | Self::AUDIO.0
            | Self::CLIPBOARD_READ.0
            | Self::CLIPBOARD_WRITE.0
            | Self::FILE_TRANSFER.0,
    );

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains(self, required: Self) -> bool {
        (self.0 & required.0) == required.0
    }
}

/// 获取当前 Unix 秒时间戳。
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 持久化设备身份：底层为唯一 32 字节 Ed25519 私钥，派生完整 32 字节公钥 `EndpointId`。
#[derive(Clone)]
pub struct DeviceIdentity {
    secret_key: SecretKey,
}

impl DeviceIdentity {
    /// 生成全新随机设备身份。
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        Self {
            secret_key: SecretKey::from_bytes(&bytes),
        }
    }

    /// 从目录加载或创建持久化身份文件（`identity.key`，Unix 下设为 0600 权限）。
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir)?;
        let key_path = data_dir.join("identity.key");
        if key_path.is_file() {
            let text = fs::read_to_string(&key_path)?;
            let raw = URL_SAFE_NO_PAD
                .decode(text.trim())
                .map_err(|e| NnError::Protocol(format!("身份密钥解码失败: {e}")))?;
            let bytes: [u8; 32] = raw
                .try_into()
                .map_err(|_| NnError::Protocol("身份密钥长度必须为 32 字节".into()))?;
            return Ok(Self {
                secret_key: SecretKey::from_bytes(&bytes),
            });
        }

        let id = Self::generate();
        let encoded = URL_SAFE_NO_PAD.encode(id.secret_key.to_bytes());
        write_private_file(&key_path, encoded.as_bytes())?;
        Ok(id)
    }

    pub fn secret_key(&self) -> SecretKey {
        self.secret_key.clone()
    }

    /// 跨路径全局唯一身份根：完整 32 字节 Ed25519 公钥。
    pub fn endpoint_id(&self) -> EndpointId {
        self.secret_key.public()
    }
}

/// 出站记录：本机主动连接过的远端被控主机。
/// 硬不变量：绝不可作为入站控制授权依据！
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownHostRecord {
    pub host_id: String,
    pub label: String,
    pub direct_addrs: Vec<SocketAddr>,
    pub relay_urls: Vec<String>,
    pub paired_at_unix_s: u64,
}

/// 入站授权记录：获准连入控制本机 Host 的远端控制端。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorizedController {
    pub controller_id: String,
    pub label: String,
    pub permissions: PermissionMask,
    pub granted_at_unix_s: u64,
    pub expires_at_unix_s: Option<u64>,
    pub revoked: bool,
}

impl AuthorizedController {
    pub fn is_active_for(&self, required: PermissionMask, now_unix_s: u64) -> bool {
        if self.revoked {
            return false;
        }
        if let Some(exp) = self.expires_at_unix_s {
            if now_unix_s > exp {
                return false;
            }
        }
        self.permissions.contains(required)
    }
}

/// 物理隔离的双向信任库：
/// - `known_remote_hosts` 仅用于出站连接验证；
/// - `authorized_controllers` 仅用于入站访问控制与撤权。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrustStore {
    known_remote_hosts: HashMap<String, KnownHostRecord>,
    authorized_controllers: HashMap<String, AuthorizedController>,
}

impl TrustStore {
    pub fn load_or_default(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("trust-store.json");
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&path)?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join("trust-store.json");
        let tmp = data_dir.join("trust-store.json.tmp");
        let bytes = serde_json::to_vec_pretty(self)?;
        write_private_file(&tmp, &bytes)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// 写入出站已知主机（不会授予该主机任何入站权限）。
    pub fn upsert_known_host(
        &mut self,
        host_id: EndpointId,
        label: impl Into<String>,
        direct_addrs: Vec<SocketAddr>,
        relay_urls: Vec<String>,
    ) {
        let key = host_id.to_string();
        self.known_remote_hosts.insert(
            key.clone(),
            KnownHostRecord {
                host_id: key,
                label: label.into(),
                direct_addrs,
                relay_urls,
                paired_at_unix_s: now_unix_secs(),
            },
        );
    }

    pub fn get_known_host(&self, host_id: &EndpointId) -> Option<&KnownHostRecord> {
        self.known_remote_hosts.get(&host_id.to_string())
    }

    /// 连接成功或发现对端新直连地址后，刷新已保存主机的最新直连端口/地址与中继地址。
    /// - 新观测到的有效直连地址置于最前，并替换相同 IP 的旧端口；
    /// - 若观测到被控端新的私网/Tailscale 监听端口，同步刷新同主机已记录的其他私网/Tailscale IP 的旧端口；
    /// - 返回 `true` 表示记录发生实际变更，调用方可按需落盘。
    pub fn refresh_known_host_addrs(
        &mut self,
        host_id: EndpointId,
        observed_direct: &[SocketAddr],
        observed_relays: &[String],
    ) -> bool {
        let Some(rec) = self.known_remote_hosts.get_mut(&host_id.to_string()) else {
            return false;
        };

        let is_usable_direct = |sock: &SocketAddr| {
            let ip = sock.ip();
            let is_link_local = match ip {
                std::net::IpAddr::V4(v4) => v4.is_link_local(),
                std::net::IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
            };
            sock.port() > 0 && !ip.is_unspecified() && !ip.is_multicast() && !is_link_local
        };

        let mut merged_direct: Vec<SocketAddr> = Vec::with_capacity(6);
        let mut latest_private_port: Option<u16> = None;

        for sock in observed_direct.iter().copied().filter(is_usable_direct) {
            if latest_private_port.is_none()
                && (crate::policy::is_tailscale_ip(sock.ip())
                    || crate::policy::is_lan_private_ip(sock.ip()))
            {
                latest_private_port = Some(sock.port());
            }
            if !merged_direct.contains(&sock) {
                merged_direct.push(sock);
            }
        }

        for &old in &rec.direct_addrs {
            if !is_usable_direct(&old) {
                continue;
            }
            if merged_direct.iter().any(|m| m.ip() == old.ip()) {
                continue;
            }
            let candidate = if let Some(port) = latest_private_port.filter(|_| {
                crate::policy::is_tailscale_ip(old.ip())
                    || crate::policy::is_lan_private_ip(old.ip())
            }) {
                SocketAddr::new(old.ip(), port)
            } else {
                old
            };
            if !merged_direct.contains(&candidate) {
                merged_direct.push(candidate);
            }
        }
        if merged_direct.is_empty() {
            merged_direct = rec.direct_addrs.clone();
        }
        merged_direct.truncate(6);

        let mut merged_relays: Vec<String> = Vec::with_capacity(4);
        for r in observed_relays {
            let trimmed = r.trim();
            if !trimmed.is_empty() && !merged_relays.iter().any(|x| x == trimmed) {
                merged_relays.push(trimmed.to_string());
            }
        }
        for r in &rec.relay_urls {
            if !merged_relays.iter().any(|x| x == r) {
                merged_relays.push(r.clone());
            }
        }
        merged_relays.truncate(4);

        if merged_direct == rec.direct_addrs && merged_relays == rec.relay_urls {
            return false;
        }
        rec.direct_addrs = merged_direct;
        rec.relay_urls = merged_relays;
        true
    }

    /// 授予远端控制端入站权限（独立于出站表）。
    pub fn grant_inbound_controller(
        &mut self,
        controller_id: EndpointId,
        label: impl Into<String>,
        permissions: PermissionMask,
        expires_at_unix_s: Option<u64>,
    ) {
        let key = controller_id.to_string();
        self.authorized_controllers.insert(
            key.clone(),
            AuthorizedController {
                controller_id: key,
                label: label.into(),
                permissions,
                granted_at_unix_s: now_unix_secs(),
                expires_at_unix_s,
                revoked: false,
            },
        );
    }

    /// 撤销指定控制端的入站权限。
    pub fn revoke_controller(&mut self, controller_id: &EndpointId) -> bool {
        if let Some(entry) = self
            .authorized_controllers
            .get_mut(&controller_id.to_string())
        {
            entry.revoked = true;
            return true;
        }
        false
    }

    /// 查询入站控制权限（硬约束：绝不查询 `known_remote_hosts`）。
    pub fn check_inbound(
        &self,
        controller_id: &EndpointId,
        required: PermissionMask,
        now_unix_s: u64,
    ) -> Result<&AuthorizedController> {
        let key = controller_id.to_string();
        let entry = self
            .authorized_controllers
            .get(&key)
            .ok_or_else(|| NnError::Unauthorized(format!("未授权的入站控制端: {key}")))?;
        if entry.revoked {
            return Err(NnError::Unauthorized(format!("控制端授权已撤销: {key}")));
        }
        if let Some(exp) = entry.expires_at_unix_s {
            if now_unix_s > exp {
                return Err(NnError::Unauthorized(format!("控制端授权已过期: {key}")));
            }
        }
        if !entry.permissions.contains(required) {
            return Err(NnError::Unauthorized(format!(
                "控制端权限不足: 需要 {:?}，当前 {:?}",
                required, entry.permissions
            )));
        }
        Ok(entry)
    }

    pub fn known_hosts(&self) -> impl Iterator<Item = &KnownHostRecord> {
        self.known_remote_hosts.values()
    }

    pub fn authorized_controllers(&self) -> impl Iterator<Item = &AuthorizedController> {
        self.authorized_controllers.values()
    }
}

/// 可信带外一次性配对票据（二维码/剪贴板传递，不入目录、不入日志）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingTicket {
    pub version: u16,
    pub host_id: String,
    pub ticket_id: [u8; 16],
    pub one_time_secret: [u8; 32],
    pub expires_at_unix_s: u64,
    pub granted_permissions: PermissionMask,
    pub direct_addrs: Vec<SocketAddr>,
    pub relay_urls: Vec<String>,
}

impl PairingTicket {
    pub fn issue(
        host_id: EndpointId,
        ttl_secs: u64,
        granted_permissions: PermissionMask,
        direct_addrs: Vec<SocketAddr>,
        relay_urls: Vec<String>,
    ) -> Self {
        let mut ticket_id = [0u8; 16];
        let mut one_time_secret = [0u8; 32];
        rand::rng().fill_bytes(&mut ticket_id);
        rand::rng().fill_bytes(&mut one_time_secret);
        Self {
            version: TICKET_VERSION,
            host_id: host_id.to_string(),
            ticket_id,
            one_time_secret,
            expires_at_unix_s: now_unix_secs().saturating_add(ttl_secs),
            granted_permissions,
            direct_addrs,
            relay_urls,
        }
    }

    pub fn host_endpoint_id(&self) -> Result<EndpointId> {
        self.host_id
            .parse::<EndpointId>()
            .map_err(|e| NnError::InvalidTicket(format!("非法 Host EndpointId: {e}")))
    }

    pub fn encode(&self) -> Result<String> {
        let json = serde_json::to_vec(self)?;
        Ok(format!("{TICKET_PREFIX}{}", URL_SAFE_NO_PAD.encode(json)))
    }

    /// 从裸票据字符串或 `#ticket=nnr1:...` 一键邀请链接中提取 `nnr1:...` 票据正文。
    pub fn extract_ticket_str(raw: &str) -> Option<&str> {
        let trimmed = raw.trim();
        if trimmed.starts_with(TICKET_PREFIX) {
            return Some(trimmed);
        }
        let idx = trimmed.find(TICKET_PREFIX)?;
        let tail = &trimmed[idx..];
        let end = tail
            .find(|c: char| c == '&' || c == '#' || c.is_whitespace())
            .unwrap_or(tail.len());
        Some(&tail[..end])
    }

    pub fn decode(raw: &str) -> Result<Self> {
        let extracted = Self::extract_ticket_str(raw)
            .ok_or_else(|| NnError::InvalidTicket("缺少 nnr1: 前缀".into()))?;
        let body = extracted
            .strip_prefix(TICKET_PREFIX)
            .ok_or_else(|| NnError::InvalidTicket("缺少 nnr1: 前缀".into()))?;
        let bytes = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|e| NnError::InvalidTicket(format!("Base64 解码失败: {e}")))?;
        let ticket: Self = serde_json::from_slice(&bytes)
            .map_err(|e| NnError::InvalidTicket(format!("JSON 解析失败: {e}")))?;
        if ticket.version != TICKET_VERSION {
            return Err(NnError::InvalidTicket(format!(
                "不支持的票据版本: {}",
                ticket.version
            )));
        }
        let _ = ticket.host_endpoint_id()?;
        Ok(ticket)
    }
}

/// Host 侧一次性票据核销表：保证每张票据最多成功核销 1 次，过期或重放一律拒绝。
#[derive(Debug, Default)]
pub struct TicketRegistry {
    active: HashMap<[u8; 16], PairingTicket>,
    consumed: HashSet<[u8; 16]>,
}

impl TicketRegistry {
    pub fn register(&mut self, ticket: PairingTicket) {
        self.active.insert(ticket.ticket_id, ticket);
    }

    /// 签发新票据并立即作废之前尚未使用的全部旧邀请票据（“换新码”防旧码残留有效）。
    pub fn replace_active(&mut self, ticket: PairingTicket) {
        self.active.clear();
        self.active.insert(ticket.ticket_id, ticket);
    }

    /// 原子校验并核销一次性票据（包含 TLS 1.3 Channel Binding 证明核对）。
    pub fn redeem(
        &mut self,
        ticket_id: &[u8; 16],
        tls_exporter: &[u8; 32],
        host_id: &EndpointId,
        controller_id: &EndpointId,
        proof: &[u8; 32],
        now_unix_s: u64,
    ) -> Result<PairingTicket> {
        if self.consumed.contains(ticket_id) {
            return Err(NnError::Unauthorized("一次性邀请票据已被核销（拒绝重放）".into()));
        }
        let ticket = self
            .active
            .get(ticket_id)
            .ok_or_else(|| NnError::Unauthorized("未知的一次性邀请票据".into()))?;
        if now_unix_s > ticket.expires_at_unix_s {
            self.active.remove(ticket_id);
            return Err(NnError::Unauthorized("一次性邀请票据已过期".into()));
        }
        let expected = compute_channel_binding_proof(
            tls_exporter,
            host_id,
            controller_id,
            &ticket.one_time_secret,
        );
        if !constant_time_eq(&expected, proof) {
            return Err(NnError::Unauthorized("通道绑定证明不匹配".into()));
        }
        let redeemed = self
            .active
            .remove(ticket_id)
            .expect("ticket existed moments ago");
        self.consumed.insert(redeemed.ticket_id);
        Ok(redeemed)
    }
}

/// 计算绑定当前 TLS 1.3 通道（RFC 9266 `tls-exporter`）、双端完整公钥及一次性凭据的证明。
/// 即使底层经过自建 Relay，任何中间人都无法伪造或跨连接重放该证明。
pub fn compute_channel_binding_proof(
    tls_exporter: &[u8; 32],
    host_id: &EndpointId,
    controller_id: &EndpointId,
    secret: &[u8; 32],
) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_keyed(secret);
    hasher.update(b"nnremote-v1-channel-binding");
    hasher.update(tls_exporter);
    hasher.update(host_id.as_bytes());
    hasher.update(controller_id.as_bytes());
    *hasher.finalize().as_bytes()
}

/// 重连场景（已落盘持久化授权）使用全零密钥做通道角色绑定确认，依赖双方已验证的 Ed25519 TLS 身份。
pub fn compute_reconnect_binding_proof(
    tls_exporter: &[u8; 32],
    host_id: &EndpointId,
    controller_id: &EndpointId,
) -> [u8; 32] {
    compute_channel_binding_proof(tls_exporter, host_id, controller_id, &[0u8; 32])
}

pub fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<()> {
    fs::write(path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_known_host_never_grants_inbound_control() {
        let host = DeviceIdentity::generate();
        let peer = DeviceIdentity::generate();
        let mut store = TrustStore::default();

        // 模拟本机作为 Controller 连接过 peer（写入出站表）
        store.upsert_known_host(peer.endpoint_id(), "remote-peer", vec![], vec![]);
        assert!(store.get_known_host(&peer.endpoint_id()).is_some());

        // 硬不变量（OpenUU #22 防护）：peer 反向连入本机 Host 必须被拒绝！
        let err = store
            .check_inbound(&peer.endpoint_id(), PermissionMask::VIEW, now_unix_secs())
            .unwrap_err();
        assert!(matches!(err, NnError::Unauthorized(_)));
        let _ = host;
    }

    #[test]
    fn ticket_redeems_once_and_rejects_replay_and_expiry() {
        let host = DeviceIdentity::generate();
        let ctrl = DeviceIdentity::generate();
        let exporter = [0x42u8; 32];

        let ticket = PairingTicket::issue(
            host.endpoint_id(),
            60,
            PermissionMask::FULL_CONTROL,
            vec!["127.0.0.1:4433".parse().unwrap()],
            vec![],
        );
        let encoded = ticket.encode().unwrap();
        let decoded = PairingTicket::decode(&encoded).unwrap();

        let mut reg = TicketRegistry::default();
        reg.register(ticket.clone());

        let proof = compute_channel_binding_proof(
            &exporter,
            &host.endpoint_id(),
            &ctrl.endpoint_id(),
            &decoded.one_time_secret,
        );
        let now = now_unix_secs();

        // 首次核销成功
        let ok = reg
            .redeem(
                &decoded.ticket_id,
                &exporter,
                &host.endpoint_id(),
                &ctrl.endpoint_id(),
                &proof,
                now,
            )
            .unwrap();
        assert_eq!(ok.granted_permissions, PermissionMask::FULL_CONTROL);

        // 重放必须被拒
        let replay = reg.redeem(
            &decoded.ticket_id,
            &exporter,
            &host.endpoint_id(),
            &ctrl.endpoint_id(),
            &proof,
            now,
        );
        assert!(matches!(replay, Err(NnError::Unauthorized(_))));

        // 过期票据必须被拒
        let exp_ticket = PairingTicket::issue(
            host.endpoint_id(),
            10,
            PermissionMask::READ_ONLY,
            vec![],
            vec![],
        );
        let exp_proof = compute_channel_binding_proof(
            &exporter,
            &host.endpoint_id(),
            &ctrl.endpoint_id(),
            &exp_ticket.one_time_secret,
        );
        let exp_at = exp_ticket.expires_at_unix_s + 1;
        let tid = exp_ticket.ticket_id;
        reg.register(exp_ticket);
        let expired = reg.redeem(
            &tid,
            &exporter,
            &host.endpoint_id(),
            &ctrl.endpoint_id(),
            &exp_proof,
            exp_at,
        );
        assert!(matches!(expired, Err(NnError::Unauthorized(_))));
    }

    #[test]
    fn revoked_controller_is_immediately_rejected() {
        let ctrl = DeviceIdentity::generate();
        let mut store = TrustStore::default();
        store.grant_inbound_controller(ctrl.endpoint_id(), "laptop", PermissionMask::FULL_CONTROL, None);
        assert!(store
            .check_inbound(&ctrl.endpoint_id(), PermissionMask::INPUT, now_unix_secs())
            .is_ok());

        assert!(store.revoke_controller(&ctrl.endpoint_id()));
        assert!(matches!(
            store.check_inbound(&ctrl.endpoint_id(), PermissionMask::VIEW, now_unix_secs()),
            Err(NnError::Unauthorized(_))
        ));
    }

    #[test]
    fn ticket_decode_accepts_both_raw_and_fragment_link() {
        let host = DeviceIdentity::generate();
        let ticket = PairingTicket::issue(
            host.endpoint_id(),
            300,
            PermissionMask::FULL_CONTROL,
            vec![],
            vec![],
        );
        let encoded = ticket.encode().unwrap();
        let from_raw = PairingTicket::decode(&encoded).unwrap();
        assert_eq!(from_raw.ticket_id, ticket.ticket_id);

        let link = format!("https://100.64.0.1:8420/#policy=tailnet-only&ticket={encoded}&v=1");
        let from_link = PairingTicket::decode(&link).unwrap();
        assert_eq!(from_link.ticket_id, ticket.ticket_id);
    }

    #[test]
    fn replace_active_revokes_previous_unused_ticket() {
        let host = DeviceIdentity::generate();
        let ctrl = DeviceIdentity::generate();
        let exporter = [0x5Au8; 32];
        let mut reg = TicketRegistry::default();

        let old_ticket = PairingTicket::issue(
            host.endpoint_id(),
            300,
            PermissionMask::FULL_CONTROL,
            vec![],
            vec![],
        );
        let old_id = old_ticket.ticket_id;
        let old_proof = compute_channel_binding_proof(
            &exporter,
            &host.endpoint_id(),
            &ctrl.endpoint_id(),
            &old_ticket.one_time_secret,
        );
        reg.replace_active(old_ticket);

        let new_ticket = PairingTicket::issue(
            host.endpoint_id(),
            300,
            PermissionMask::READ_ONLY,
            vec![],
            vec![],
        );
        let new_id = new_ticket.ticket_id;
        let new_proof = compute_channel_binding_proof(
            &exporter,
            &host.endpoint_id(),
            &ctrl.endpoint_id(),
            &new_ticket.one_time_secret,
        );
        reg.replace_active(new_ticket);

        let now = now_unix_secs();
        assert!(matches!(
            reg.redeem(&old_id, &exporter, &host.endpoint_id(), &ctrl.endpoint_id(), &old_proof, now),
            Err(NnError::Unauthorized(_))
        ));
        assert!(reg
            .redeem(&new_id, &exporter, &host.endpoint_id(), &ctrl.endpoint_id(), &new_proof, now)
            .is_ok());
    }

    #[test]
    fn refresh_known_host_addrs_replaces_stale_ports_and_propagates_private_port() {
        let host = DeviceIdentity::generate().endpoint_id();
        let mut store = TrustStore::default();
        store.upsert_known_host(
            host,
            "Host win",
            vec![
                "100.64.10.20:58301".parse().unwrap(),
                "192.168.10.20:58301".parse().unwrap(),
                "198.51.100.10:59989".parse().unwrap(),
            ],
            vec!["https://use1-1.relay.n0.iroh.link./".into()],
        );

        let changed = store.refresh_known_host_addrs(
            host,
            &["100.64.10.20:56106".parse().unwrap()],
            &[],
        );
        assert!(changed);
        let rec = store.get_known_host(&host).unwrap();
        assert_eq!(
            rec.direct_addrs,
            vec![
                "100.64.10.20:56106".parse().unwrap(),
                "192.168.10.20:56106".parse().unwrap(),
                "198.51.100.10:59989".parse().unwrap(),
            ]
        );
        assert_eq!(rec.relay_urls, vec!["https://use1-1.relay.n0.iroh.link./"]);

        // 相同地址再次刷新应幂等返回 false
        assert!(!store.refresh_known_host_addrs(
            host,
            &["100.64.10.20:56106".parse().unwrap()],
            &[],
        ));
    }
}

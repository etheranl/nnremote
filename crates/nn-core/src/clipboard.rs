use std::collections::VecDeque;

use iroh::EndpointId;
use serde::{Deserialize, Serialize};

use crate::identity::PermissionMask;

/// 默认文本内联同步上限（64 KiB），超过此阈值或为图片一律走 Offer/Pull 按需拉取。
pub const DEFAULT_CLIPBOARD_INLINE_LIMIT: usize = 64 * 1024;
/// 剪贴板单次拉取最大允许字节数（32 MiB，防超大二进制阻塞或 OOM）。
pub const DEFAULT_CLIPBOARD_MAX_BYTES: usize = 32 * 1024 * 1024;

/// 系统剪贴板隐私标记（对应 macOS `org.nspasteboard.ConcealedType` / Windows `ExcludeClipboardContentFromMonitorProcessing`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardPrivacyFlags {
    pub concealed: bool,
    pub transient: bool,
    pub auto_generated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardPayloadAction {
    /// 静默忽略（命中隐私标记、无权限或判定为回环写入），不发送任何预告或数据。
    Skip,
    /// 小文本内联直发。
    SendInline {
        mime: String,
        content_sha256: [u8; 32],
        bytes: Vec<u8>,
    },
    /// 图片或大内容仅发元数据预告，对端真实粘贴时再按需分块拉取（Offer/Pull）。
    SendOffer {
        offer_id: u64,
        mime: String,
        size_bytes: usize,
        content_sha256: [u8; 32],
    },
}

/// 剪贴板双向防回环与隐私拦截状态机。
#[derive(Debug)]
pub struct ClipboardGuard {
    inline_limit: usize,
    max_bytes: usize,
    next_offer_id: u64,
    /// 记录本机最近由远端写入的系统 change_count 与内容摘要，防止回送风暴（A→B→A）。
    recent_remote_writes: VecDeque<(Option<u64>, [u8; 32])>,
}

impl Default for ClipboardGuard {
    fn default() -> Self {
        Self::new(DEFAULT_CLIPBOARD_INLINE_LIMIT, DEFAULT_CLIPBOARD_MAX_BYTES)
    }
}

impl ClipboardGuard {
    pub fn new(inline_limit: usize, max_bytes: usize) -> Self {
        Self {
            inline_limit,
            max_bytes,
            next_offer_id: 1,
            recent_remote_writes: VecDeque::with_capacity(16),
        }
    }

    /// 当本地将来自远端的内容写入 OS 剪贴板后登记，用于抑制紧随其后的本地变更回调回送。
    pub fn record_remote_write(&mut self, os_change_count: Option<u64>, content_sha256: [u8; 32]) {
        if self.recent_remote_writes.len() >= 16 {
            self.recent_remote_writes.pop_front();
        }
        self.recent_remote_writes
            .push_back((os_change_count, content_sha256));
    }

    /// 评估一次本地剪贴板变化是否应向外同步（强制隐私跳过、权限核验、回环抑制与 Offer/Pull 分流）。
    pub fn evaluate_local_change(
        &mut self,
        _local_id: EndpointId,
        granted_permissions: PermissionMask,
        os_change_count: Option<u64>,
        mime: &str,
        bytes: &[u8],
        privacy: ClipboardPrivacyFlags,
    ) -> ClipboardPayloadAction {
        // 1. 隐私敏感项（密码管理器等）绝对静默跳过，连 Offer 都不发！
        if privacy.concealed || privacy.transient {
            return ClipboardPayloadAction::Skip;
        }
        // 2. 分方向权限校验
        if !granted_permissions.contains(PermissionMask::CLIPBOARD_READ) {
            return ClipboardPayloadAction::Skip;
        }
        if bytes.is_empty() || bytes.len() > self.max_bytes {
            return ClipboardPayloadAction::Skip;
        }

        let digest = *blake3::hash(bytes).as_bytes();
        // 3. 回环去重：匹配最近由远端写入的系统版本或相同内容摘要则跳过
        if self.recent_remote_writes.iter().any(|(cnt, hash)| {
            *hash == digest || (os_change_count.is_some() && *cnt == os_change_count)
        }) {
            return ClipboardPayloadAction::Skip;
        }

        let is_plain_text = mime.starts_with("text/");
        if is_plain_text && bytes.len() <= self.inline_limit {
            ClipboardPayloadAction::SendInline {
                mime: mime.to_string(),
                content_sha256: digest,
                bytes: bytes.to_vec(),
            }
        } else {
            let offer_id = self.next_offer_id;
            self.next_offer_id = self.next_offer_id.saturating_add(1);
            ClipboardPayloadAction::SendOffer {
                offer_id,
                mime: mime.to_string(),
                size_bytes: bytes.len(),
                content_sha256: digest,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    #[test]
    fn clipboard_skips_concealed_suppresses_echo_and_offers_images() {
        let local = DeviceIdentity::generate().endpoint_id();
        let mut guard = ClipboardGuard::default();

        // 密码管理器标记 concealed -> 静默跳过（不发预告）
        let secret_action = guard.evaluate_local_change(
            local,
            PermissionMask::FULL_CONTROL,
            Some(10),
            "text/plain",
            b"super-secret-password",
            ClipboardPrivacyFlags {
                concealed: true,
                ..Default::default()
            },
        );
        assert_eq!(secret_action, ClipboardPayloadAction::Skip);

        // 远端写入登记后，紧接着触发的本地变更必须被抑制防回环
        let remote_bytes = b"hello from mac";
        let hash = *blake3::hash(remote_bytes).as_bytes();
        guard.record_remote_write(Some(11), hash);
        let echo = guard.evaluate_local_change(
            local,
            PermissionMask::FULL_CONTROL,
            Some(11),
            "text/plain",
            remote_bytes,
            ClipboardPrivacyFlags::default(),
        );
        assert_eq!(echo, ClipboardPayloadAction::Skip);

        // 图片一律走 Offer/Pull
        let img = guard.evaluate_local_change(
            local,
            PermissionMask::FULL_CONTROL,
            Some(12),
            "image/png",
            &[0x89, 0x50, 0x4E, 0x47],
            ClipboardPrivacyFlags::default(),
        );
        assert!(matches!(img, ClipboardPayloadAction::SendOffer { .. }));

        // 小文本允许内联发送
        let txt = guard.evaluate_local_change(
            local,
            PermissionMask::FULL_CONTROL,
            Some(13),
            "text/plain",
            b"normal text",
            ClipboardPrivacyFlags::default(),
        );
        assert!(matches!(txt, ClipboardPayloadAction::SendInline { .. }));
    }
}

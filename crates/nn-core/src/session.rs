use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use iroh::EndpointId;

use crate::error::{NnError, Result};
use crate::identity::PermissionMask;
use crate::proto::InputAction;

/// 全作用域三代号戳：每次输入注入前必须全部匹配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpochStamp {
    pub session_epoch: u64,
    pub window_epoch: u64,
    pub geometry_epoch: u64,
}

/// 单交互桌面输入租约：同一时刻仅允许 1 个控制端持有，且带有限租期与按下按键追踪。
#[derive(Debug, Clone)]
pub struct InputLease {
    pub lease_id: u64,
    pub holder: EndpointId,
    pub session_epoch: u64,
    pub expires_at: Instant,
}

/// Host 侧会话与桌面控制权权威状态机：
/// - 强制单桌面单一限时 `InputLease`；
/// - 每次输入操作核对 `(session_epoch, window_epoch, geometry_epoch, permissions)`；
/// - 失焦、抢占、断连或撤权时返回所有已按下扫描码供 100% 自动放键。
#[derive(Debug)]
pub struct SessionAuthority {
    current_session_epoch: u64,
    active_window_epoch: u64,
    active_geometry_epoch: u64,
    /// 支持多窗口并发订阅：`window_epoch -> geometry_epoch` 授权映射表。
    subscribed_windows: HashMap<u64, u64>,
    next_lease_id: u64,
    active_lease: Option<InputLease>,
    pressed_scancodes: HashSet<u32>,
}

impl Default for SessionAuthority {
    fn default() -> Self {
        Self::new(1, 1, 1)
    }
}

impl SessionAuthority {
    pub fn new(session_epoch: u64, window_epoch: u64, geometry_epoch: u64) -> Self {
        let mut subscribed_windows = HashMap::new();
        subscribed_windows.insert(window_epoch, geometry_epoch);
        Self {
            current_session_epoch: session_epoch,
            active_window_epoch: window_epoch,
            active_geometry_epoch: geometry_epoch,
            subscribed_windows,
            next_lease_id: 1,
            active_lease: None,
            pressed_scancodes: HashSet::new(),
        }
    }

    pub fn register_subscribed_window(&mut self, window_epoch: u64, geometry_epoch: u64) {
        self.active_window_epoch = window_epoch;
        self.active_geometry_epoch = geometry_epoch;
        self.subscribed_windows.insert(window_epoch, geometry_epoch);
    }

    pub fn unregister_subscribed_window(&mut self, window_epoch: u64) {
        self.subscribed_windows.remove(&window_epoch);
    }

    pub fn session_epoch(&self) -> u64 {
        self.current_session_epoch
    }

    pub fn active_window_epoch(&self) -> u64 {
        self.active_window_epoch
    }

    pub fn active_geometry_epoch(&self) -> u64 {
        self.active_geometry_epoch
    }

    /// 跨连接重建或策略重置时递增会话代，同时作废旧租约并清空按下键。
    pub fn bump_session_epoch(&mut self) -> (u64, Vec<u32>) {
        self.current_session_epoch = self.current_session_epoch.saturating_add(1);
        let released = self.revoke_active_lease();
        (self.current_session_epoch, released)
    }

    /// 申请或续期单桌面输入租约（只读权限或旧代会话一律拒绝）。
    pub fn acquire_input_lease(
        &mut self,
        peer: EndpointId,
        granted_permissions: PermissionMask,
        session_epoch: u64,
        ttl: Duration,
        now: Instant,
    ) -> Result<InputLease> {
        if !granted_permissions.contains(PermissionMask::INPUT) {
            return Err(NnError::Unauthorized("当前会话无 INPUT 权限（仅允许只读观看）".into()));
        }
        if session_epoch != self.current_session_epoch {
            return Err(NnError::LeaseRejected(format!(
                "过期的 session_epoch: 收到 {session_epoch}，当前 {}",
                self.current_session_epoch
            )));
        }

        if let Some(existing) = &self.active_lease {
            if existing.expires_at > now && existing.holder != peer {
                return Err(NnError::LeaseRejected(format!(
                    "桌面输入租约正由其他控制端 {} 持有",
                    existing.holder
                )));
            }
        }

        let lease = InputLease {
            lease_id: self.next_lease_id,
            holder: peer,
            session_epoch,
            expires_at: now + ttl,
        };
        self.next_lease_id = self.next_lease_id.saturating_add(1);
        self.active_lease = Some(lease.clone());
        Ok(lease)
    }

    /// 校验并受理单条输入事件（检查租约归属、超时、三代号匹配），同时追踪按下键集。
    pub fn validate_and_track_input(
        &mut self,
        peer: &EndpointId,
        granted_permissions: PermissionMask,
        epochs: EpochStamp,
        action: &InputAction,
        now: Instant,
    ) -> Result<()> {
        if !granted_permissions.contains(PermissionMask::INPUT) {
            return Err(NnError::Unauthorized("拒绝只读会话注入输入".into()));
        }
        if epochs.session_epoch != self.current_session_epoch {
            return Err(NnError::LeaseRejected(format!(
                "拒绝旧代输入: session_epoch={} != {}",
                epochs.session_epoch, self.current_session_epoch
            )));
        }
        let expected_geom = self
            .subscribed_windows
            .get(&epochs.window_epoch)
            .copied()
            .ok_or_else(|| {
                NnError::LeaseRejected(format!(
                    "窗口代号未授权或已关闭: window_epoch={}",
                    epochs.window_epoch
                ))
            })?;
        if epochs.geometry_epoch != expected_geom {
            return Err(NnError::LeaseRejected(format!(
                "布局几何代号不匹配: geometry_epoch={} != {expected_geom}",
                epochs.geometry_epoch
            )));
        }

        let lease = self
            .active_lease
            .as_ref()
            .ok_or_else(|| NnError::LeaseRejected("尚未获取桌面输入租约".into()))?;
        if lease.holder != *peer {
            return Err(NnError::LeaseRejected("非当前桌面输入租约持有者".into()));
        }
        if lease.expires_at <= now {
            self.active_lease = None;
            return Err(NnError::LeaseRejected("桌面输入租约已超时失效".into()));
        }

        match action {
            InputAction::KeyDown { scancode } => {
                self.pressed_scancodes.insert(*scancode);
            }
            InputAction::KeyUp { scancode } => {
                self.pressed_scancodes.remove(scancode);
            }
            InputAction::MouseMove { norm_x, norm_y }
            | InputAction::MouseDown { norm_x, norm_y, .. }
            | InputAction::MouseUp { norm_x, norm_y, .. }
            | InputAction::MouseClick { norm_x, norm_y, .. }
            | InputAction::Scroll { norm_x, norm_y, .. } => {
                if !(*norm_x >= 0.0 && *norm_x <= 1.0 && *norm_y >= 0.0 && *norm_y <= 1.0) {
                    return Err(NnError::Protocol("鼠标归一化坐标越界".into()));
                }
            }
            InputAction::ImeCommit { .. } => {}
        }
        Ok(())
    }

    /// 本地用户抢回焦点、断连或撤权时立即撤销输入租约并返回须合成 KeyUp 的全部按键。
    pub fn revoke_active_lease(&mut self) -> Vec<u32> {
        self.active_lease = None;
        let mut keys: Vec<u32> = self.pressed_scancodes.drain().collect();
        keys.sort_unstable();
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    #[test]
    fn enforces_single_lease_stale_epoch_and_key_release() {
        let c1 = DeviceIdentity::generate().endpoint_id();
        let c2 = DeviceIdentity::generate().endpoint_id();
        let mut auth = SessionAuthority::new(1, 10, 20);
        let now = Instant::now();

        // 只读会话申请租约必须失败
        assert!(auth
            .acquire_input_lease(c1, PermissionMask::READ_ONLY, 1, Duration::from_secs(5), now)
            .is_err());

        // c1 获取租约成功，c2 在租期内抢占失败
        auth.acquire_input_lease(c1, PermissionMask::FULL_CONTROL, 1, Duration::from_secs(5), now)
            .unwrap();
        assert!(auth
            .acquire_input_lease(c2, PermissionMask::FULL_CONTROL, 1, Duration::from_secs(5), now)
            .is_err());

        // 旧代输入拒绝
        assert!(auth
            .validate_and_track_input(
                &c1,
                PermissionMask::FULL_CONTROL,
                EpochStamp {
                    session_epoch: 0,
                    window_epoch: 10,
                    geometry_epoch: 20,
                },
                &InputAction::KeyDown { scancode: 0x1D },
                now,
            )
            .is_err());

        // 合法按键记录并在撤销时 100% 释放
        auth.validate_and_track_input(
            &c1,
            PermissionMask::FULL_CONTROL,
            EpochStamp {
                session_epoch: 1,
                window_epoch: 10,
                geometry_epoch: 20,
            },
            &InputAction::KeyDown { scancode: 0x1D },
            now,
        )
        .unwrap();
        let released = auth.revoke_active_lease();
        assert_eq!(released, vec![0x1D]);
    }
}

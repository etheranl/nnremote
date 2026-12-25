use std::collections::HashMap;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::{NnError, Result};

/// 越界小浮层单帧像素面积与字节上限（防止大窗口滥用轻量透明位图浮层通道）。
pub const MAX_POPUP_OVERLAY_PIXELS: u32 = 1280 * 960;
pub const MAX_POPUP_OVERLAY_BYTES: usize = 2 * 1024 * 1024; // 2 MiB

/// 协议级共享授权范围：严格区分单窗口、已授权应用、整屏桌面（严禁裸按同 PID 扩大授权）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShareScope {
    SingleWindow { window_id: u64 },
    AuthorizedApp { app_pid: u32 },
    Display { display_id: u32 },
}

/// 窗口逻辑矩形（支持多屏负坐标与跨 DPI 环境）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogicalRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 内容区域四边内边距（用于剔除 Windows DWM 不可见阴影边框等非内容区）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContentInsets {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}

/// 窗口树节点：每个物理窗口句柄分配单调递增 `window_epoch`，避免系统复用 HWND/CGWindowID 导致旧帧误命中。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowNode {
    pub window_id: u64,
    pub window_epoch: u64,
    pub owner_window_id: Option<u64>,
    pub app_pid: u32,
    pub title: String,
    pub logical_rect: LogicalRect,
    pub backing_scale: f32,
    pub minimized: bool,
    pub protected_content: bool,
    pub modal_blocked_by: Option<u64>,
}

/// 窗口实际几何回执：驱动客户端原子切换 `geometry_epoch` 并做精确正反坐标换算。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometryAck {
    pub request_id: u64,
    pub window_epoch: u64,
    pub geometry_epoch: u64,
    pub logical_origin_x: i32,
    pub logical_origin_y: i32,
    pub actual_logical_width: u32,
    pub actual_logical_height: u32,
    pub actual_pixel_width: u16,
    pub actual_pixel_height: u16,
    pub content_insets: ContentInsets,
}

impl WindowGeometryAck {
    /// 将控制端归一化坐标 `(norm_x, norm_y)` ∈ `[0.0, 1.0]` 映射为 Host 实际内容区屏幕逻辑坐标。
    /// 越界或落入非内容区直接拒绝（防跨 DPI / 留白误点）。
    pub fn project_normalized_to_host_logical(&self, norm_x: f32, norm_y: f32) -> Result<(f64, f64)> {
        if !(0.0..=1.0).contains(&norm_x) || !(0.0..=1.0).contains(&norm_y) {
            return Err(NnError::Protocol(format!(
                "点击归一化坐标越界: ({norm_x}, {norm_y})"
            )));
        }
        let usable_w = self
            .actual_logical_width
            .saturating_sub(self.content_insets.left as u32 + self.content_insets.right as u32);
        let usable_h = self
            .actual_logical_height
            .saturating_sub(self.content_insets.top as u32 + self.content_insets.bottom as u32);
        if usable_w == 0 || usable_h == 0 {
            return Err(NnError::Protocol("窗口可用内容区域为 0，拒绝坐标映射".into()));
        }
        let hx = (self.logical_origin_x as f64)
            + (self.content_insets.left as f64)
            + (norm_x as f64) * (usable_w as f64);
        let hy = (self.logical_origin_y as f64)
            + (self.content_insets.top as f64)
            + (norm_y as f64) * (usable_h as f64);
        Ok((hx, hy))
    }
}

/// 窗口树与单窗口归属裁决器：
/// - 校验某子窗口/弹窗是否属于当前已授权范围；
/// - 归属不明、最小化或受保护内容一律显式标为不可交互，绝不静默截整屏绕过授权。
#[derive(Debug, Default)]
pub struct WindowTree {
    nodes: HashMap<u64, WindowNode>,
    next_epoch: u64,
}

impl WindowTree {
    pub fn upsert(&mut self, mut node: WindowNode) -> u64 {
        let epoch = match self.nodes.get(&node.window_id) {
            Some(existing) if existing.app_pid == node.app_pid => existing.window_epoch,
            _ => {
                self.next_epoch = self.next_epoch.saturating_add(1);
                self.next_epoch
            }
        };
        node.window_epoch = epoch;
        self.nodes.insert(node.window_id, node);
        epoch
    }

    pub fn remove(&mut self, window_id: u64) -> Option<WindowNode> {
        self.nodes.remove(&window_id)
    }

    pub fn get(&self, window_id: u64) -> Option<&WindowNode> {
        self.nodes.get(&window_id)
    }

    /// 沿 `owner_window_id` 链判定 `candidate_id` 是否严格归属于已授权 `scope`。
    /// 注意：在 `SingleWindow` 模式下，同 PID 的另一个独立顶层文档窗口（无 owner 链路）返回 `false`！
    pub fn is_authorized_under(&self, scope: ShareScope, candidate_id: u64) -> bool {
        let Some(node) = self.nodes.get(&candidate_id) else {
            return false;
        };
        if node.protected_content || node.minimized {
            return false;
        }
        match scope {
            ShareScope::Display { .. } => true,
            ShareScope::AuthorizedApp { app_pid } => node.app_pid == app_pid,
            ShareScope::SingleWindow { window_id } => {
                if candidate_id == window_id {
                    return true;
                }
                // 向上追溯 owner 链（限深 8 防止环），仅显式隶属该主窗口的菜单/Sheet 才放行
                let mut cur = node.owner_window_id;
                for _ in 0..8 {
                    let Some(owner_id) = cur else {
                        return false;
                    };
                    if owner_id == window_id {
                        return true;
                    }
                    cur = self.nodes.get(&owner_id).and_then(|n| n.owner_window_id);
                }
                false
            }
        }
    }
}

/// 越界右键菜单 / Tooltip 伴随浮层帧（轻量带版本透明位图，绝不单占硬件编码器）。
#[derive(Debug, Clone)]
pub struct PopupOverlayFrame {
    pub parent_window_epoch: u64,
    pub popup_id: u64,
    pub version: u64,
    pub geometry_epoch: u64,
    pub rel_x: i32,
    pub rel_y: i32,
    pub width: u16,
    pub height: u16,
    pub z_order: i32,
    pub payload_bgra_or_png: Bytes,
}

impl PopupOverlayFrame {
    pub fn validate(&self) -> Result<()> {
        let pixels = (self.width as u32) * (self.height as u32);
        if pixels == 0 || pixels > MAX_POPUP_OVERLAY_PIXELS {
            return Err(NnError::Protocol(format!(
                "越界浮层像素面积超限: {}x{} ({pixels} px)",
                self.width, self.height
            )));
        }
        if self.payload_bgra_or_png.len() > MAX_POPUP_OVERLAY_BYTES {
            return Err(NnError::FrameTooLarge {
                actual: self.payload_bgra_or_png.len(),
                limit: MAX_POPUP_OVERLAY_BYTES,
            });
        }
        Ok(())
    }
}

/// 光标运行模式（严格区分主控 0ms 本地硬件光标 vs 旁观/相对捕获位置流）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorMode {
    /// 单窗口主控态：直接使用本地 0ms OS 硬件光标，仅可靠同步形状/热点/显隐，禁用位置回传。
    LocalHardwareShapeOnly,
    /// 只读旁观态或 Pointer-Lock 相对捕获态：启用最新值位置 Datagram 叠加绘制。
    RemotePositionOverlay,
    /// Host 无法剥离视频内光标：客户端禁用一切光标叠加，防止双光标重影。
    BakedInVideo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SystemCursorShape {
    Arrow,
    IBeam,
    Pointer,
    ResizeEW,
    ResizeNS,
    ResizeNWSE,
    ResizeNESW,
    Crosshair,
    Wait,
    CustomHash([u8; 32]),
}

/// 可靠控制流同步的光标形状/显隐快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorShapeUpdate {
    pub shape_version: u64,
    pub visible: bool,
    pub hotspot_x: i16,
    pub hotspot_y: i16,
    pub shape: SystemCursorShape,
    pub captured_in_video: bool,
}

/// 不可靠 Datagram 传输的最新光标位置（仅 `RemotePositionOverlay` 模式下消费）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CursorPosDatagram {
    pub seq: u64,
    pub window_epoch: u64,
    pub geometry_epoch: u64,
    pub shape_version: u64,
    pub norm_x: f32,
    pub norm_y: f32,
}

/// 客户端光标状态机：强制丢弃旧序号位置包，并在 `BakedInVideo` / `LocalHardwareShapeOnly` 下拒绝错误位置叠加。
#[derive(Debug)]
pub struct CursorTracker {
    mode: CursorMode,
    last_shape: Option<CursorShapeUpdate>,
    last_pos_seq: u64,
    last_pos: Option<CursorPosDatagram>,
}

impl CursorTracker {
    pub fn new(mode: CursorMode) -> Self {
        Self {
            mode,
            last_shape: None,
            last_pos_seq: 0,
            last_pos: None,
        }
    }

    pub fn mode(&self) -> CursorMode {
        self.mode
    }

    pub fn apply_shape(&mut self, update: CursorShapeUpdate) {
        if update.captured_in_video {
            self.mode = CursorMode::BakedInVideo;
            self.last_pos = None;
        }
        self.last_shape = Some(update);
    }

    /// 仅在 `RemotePositionOverlay` 模式下接受严格递增序号的最新位置包。
    pub fn apply_pos_datagram(&mut self, dg: CursorPosDatagram) -> bool {
        if self.mode != CursorMode::RemotePositionOverlay {
            return false;
        }
        if dg.seq <= self.last_pos_seq {
            return false;
        }
        if !(0.0..=1.0).contains(&dg.norm_x) || !(0.0..=1.0).contains(&dg.norm_y) {
            return false;
        }
        self.last_pos_seq = dg.seq;
        self.last_pos = Some(dg);
        true
    }

    pub fn last_shape(&self) -> Option<&CursorShapeUpdate> {
        self.last_shape.as_ref()
    }

    pub fn last_pos(&self) -> Option<CursorPosDatagram> {
        self.last_pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_window_scope_rejects_sibling_window_in_same_pid_but_allows_owned_menu() {
        let mut tree = WindowTree::default();
        let doc_a = WindowNode {
            window_id: 100,
            window_epoch: 0,
            owner_window_id: None,
            app_pid: 4242,
            title: "Doc A".into(),
            logical_rect: LogicalRect { x: 0, y: 0, width: 1200, height: 800 },
            backing_scale: 2.0,
            minimized: false,
            protected_content: false,
            modal_blocked_by: None,
        };
        let doc_b_same_pid = WindowNode {
            window_id: 200,
            window_epoch: 0,
            owner_window_id: None,
            app_pid: 4242, // 同 PID 另一文档窗口！
            title: "Secret Doc B".into(),
            logical_rect: LogicalRect { x: 100, y: 100, width: 800, height: 600 },
            backing_scale: 2.0,
            minimized: false,
            protected_content: false,
            modal_blocked_by: None,
        };
        let menu_of_a = WindowNode {
            window_id: 101,
            window_epoch: 0,
            owner_window_id: Some(100),
            app_pid: 4242,
            title: "Context Menu".into(),
            logical_rect: LogicalRect { x: 1180, y: 780, width: 220, height: 300 },
            backing_scale: 2.0,
            minimized: false,
            protected_content: false,
            modal_blocked_by: None,
        };

        tree.upsert(doc_a);
        tree.upsert(doc_b_same_pid);
        tree.upsert(menu_of_a);

        let scope = ShareScope::SingleWindow { window_id: 100 };
        assert!(tree.is_authorized_under(scope, 100));
        assert!(tree.is_authorized_under(scope, 101)); // 显式归属 A 的菜单允许
        assert!(!tree.is_authorized_under(scope, 200)); // 同 PID 独立窗口 B 拒绝！
    }

    #[test]
    fn geometry_projection_handles_negative_origin_and_insets() {
        let ack = WindowGeometryAck {
            request_id: 1,
            window_epoch: 1,
            geometry_epoch: 2,
            logical_origin_x: -1920,
            logical_origin_y: 0,
            actual_logical_width: 1020,
            actual_logical_height: 620,
            actual_pixel_width: 2040,
            actual_pixel_height: 1240,
            content_insets: ContentInsets { left: 10, top: 10, right: 10, bottom: 10 },
        };
        let (x, y) = ack.project_normalized_to_host_logical(0.5, 0.5).unwrap();
        assert!((x - (-1410.0)).abs() < 1e-6);
        assert!((y - 310.0).abs() < 1e-6);
        assert!(ack.project_normalized_to_host_logical(1.2, 0.5).is_err());
    }

    #[test]
    fn cursor_tracker_blocks_position_overlay_in_local_hardware_or_baked_modes() {
        let mut local = CursorTracker::new(CursorMode::LocalHardwareShapeOnly);
        let dg = CursorPosDatagram {
            seq: 1,
            window_epoch: 1,
            geometry_epoch: 1,
            shape_version: 1,
            norm_x: 0.4,
            norm_y: 0.5,
        };
        // 主控态绝不消费位置 Datagram 画 1-RTT 软光标
        assert!(!local.apply_pos_datagram(dg));

        // 旁观态按严格递增序号消费，若 Host 声明光标已合成进视频则自动禁用叠加
        let mut spec = CursorTracker::new(CursorMode::RemotePositionOverlay);
        assert!(spec.apply_pos_datagram(dg));
        assert!(!spec.apply_pos_datagram(dg)); // 乱序/重复丢弃
        spec.apply_shape(CursorShapeUpdate {
            shape_version: 2,
            visible: true,
            hotspot_x: 0,
            hotspot_y: 0,
            shape: SystemCursorShape::Arrow,
            captured_in_video: true,
        });
        assert_eq!(spec.mode(), CursorMode::BakedInVideo);
        assert!(!spec.apply_pos_datagram(CursorPosDatagram { seq: 2, ..dg }));
    }
}

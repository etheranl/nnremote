//! 纯 Rust 二维码矩阵编码器（供 Windows Host 控制中心原生 GDI 绘制，无外部图形库依赖）。

use qrcode::{Color, EcLevel, QrCode};

/// 二维码黑白模块矩阵（行优先，`true` 表示黑色模块）。
#[derive(Debug, Clone)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// 将 `nnr1:...` 一次性配对票据编码为 M 级纠错二维码矩阵。
    pub fn encode_text(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).ok()?;
        let size = code.width();
        let modules = code
            .into_colors()
            .into_iter()
            .map(|c| c == Color::Dark)
            .collect();
        Some(Self { size, modules })
    }

    #[inline]
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        self.modules.get(y * self.size + x).copied().unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_matrix_encodes_nnr1_ticket() {
        let sample = format!("nnr1:{}", "A".repeat(240));
        let mat = QrMatrix::encode_text(&sample).expect("qr encode");
        assert!(mat.size >= 45);
        assert_eq!(mat.modules.len(), mat.size * mat.size);
        // 左上定位符中心点必为黑色
        assert!(mat.is_dark(3, 3));
    }
}

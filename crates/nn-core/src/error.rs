use thiserror::Error;

/// `nn-core` 统一错误类型。
#[derive(Debug, Error)]
pub enum NnError {
    #[error("I/O 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON 序列化错误: {0}")]
    Json(#[from] serde_json::Error),

    #[error("协议格式错误: {0}")]
    Protocol(String),

    #[error("消息长度超限: 收到 {actual} 字节，上限 {limit} 字节")]
    FrameTooLarge { actual: usize, limit: usize },

    #[error("配对票据无效: {0}")]
    InvalidTicket(String),

    #[error("身份或权限校验拒绝: {0}")]
    Unauthorized(String),

    #[error("网络策略禁止: {0}")]
    PolicyDenied(String),

    #[error("输入租约或代号冲突: {0}")]
    LeaseRejected(String),

    #[error("传输层错误: {0}")]
    Transport(String),
}

pub type Result<T> = std::result::Result<T, NnError>;

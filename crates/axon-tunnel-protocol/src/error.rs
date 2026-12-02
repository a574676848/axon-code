//! Axon 零配置内网穿透协议错误定义。

use thiserror::Error;

/// 隧道协议层错误分类。
#[derive(Debug, Error)]
pub enum ProtocolError {
    /// 输入长度或编码格式非法。
    #[error("协议格式非法: {0}")]
    InvalidFormat(String),
    /// X25519 DH 输出全零（低阶点或全零非法公钥）。
    #[error("拒绝低阶或非法曲线点")]
    LowOrderPoint,
    /// TOFU 服务端公钥指纹校验不匹配。
    #[error("服务端公钥指纹不匹配（TOFU 校验失败）")]
    FingerprintMismatch,
    /// AEAD 验签失败（密文被篡改或密钥/Nonce 不一致）。
    #[error("密文验签失败")]
    DecryptionFailed,
    /// 握手状态机未按顺序调用或尚未就绪。
    #[error("握手状态异常: {0}")]
    InvalidHandshakeState(String),
    /// 检测到重放的握手 Message 1 或数据报序号。
    #[error("检测到重放报文")]
    ReplayDetected,
    /// Nonce 达到上限，通道必须重建。
    #[error("通道 Nonce 已耗尽")]
    NonceExhausted,
    /// 本地发送队列或流控窗口背压超限。
    #[error("隧道发送缓冲区或流控窗口已满")]
    BackpressureExceeded,
    /// 系统随机源不可用。
    #[error("读取系统安全随机数失败")]
    EntropyUnavailable,
}

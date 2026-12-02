//! 隧道密码学原语：X25519、ChaCha20-Poly1305、HKDF-SHA256 与公钥指纹校验。
//!
//! 本模块基于 MIT 开源纯 Rust 实现，零 `unsafe` 代码。

use base64::Engine as _;
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead as _, KeyInit as _, Payload},
};
use curve25519_dalek::montgomery::MontgomeryPoint;
use hmac::{Hmac, Mac as _};
use sha2::{Digest as _, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::ProtocolError;

/// 公钥指纹前缀。
pub const FINGERPRINT_PREFIX: &str = "sha256:";

/// X25519 静态或临时密钥对（销毁时自动清零私钥）。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct StaticKeypair {
    private: [u8; 32],
    #[zeroize(skip)]
    public: [u8; 32],
}

impl std::fmt::Debug for StaticKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticKeypair")
            .field("node_id", &self.node_id())
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

impl StaticKeypair {
    /// 使用操作系统安全随机源生成新密钥对。
    ///
    /// # Errors
    ///
    /// 系统熵源不可用时返回 [`ProtocolError::EntropyUnavailable`]。
    pub fn generate() -> Result<Self, ProtocolError> {
        let mut raw = [0_u8; 32];
        getrandom::fill(&mut raw).map_err(|_| ProtocolError::EntropyUnavailable)?;
        Ok(Self::from_private(raw))
    }

    /// 从 32 字节原始标量构造密钥对（按 RFC 7748 夹紧）。
    #[must_use]
    pub fn from_private(mut raw: [u8; 32]) -> Self {
        raw[0] &= 248;
        raw[31] &= 127;
        raw[31] |= 64;
        let public = MontgomeryPoint::mul_base_clamped(raw).0;
        Self {
            private: raw,
            public,
        }
    }

    /// 导出 32 字节私钥原值（仅用于持久化私有文件，严禁打印日志）。
    #[must_use]
    pub fn private_bytes(&self) -> &[u8; 32] {
        &self.private
    }

    /// 返回 32 字节 X25519 公钥。
    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }

    /// 返回标准 base64 编码公钥。
    #[must_use]
    pub fn public_key_b64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.public)
    }

    /// 返回完整公钥指纹：`sha256:<64位小写hex>`。
    #[must_use]
    pub fn fingerprint(&self) -> String {
        fingerprint_of_public_key(&self.public)
    }

    /// 返回适合界面与日志展示的短指纹前缀（前 16 位十六进制）。
    #[must_use]
    pub fn short_fingerprint(&self) -> String {
        short_fingerprint_of_public_key(&self.public)
    }

    /// 返回紧凑节点标识（`sha256(public)[..16]` 的 URL 安全 base64url）。
    #[must_use]
    pub fn node_id(&self) -> String {
        node_id_of_public_key(&self.public)
    }
}

/// 解码 base64 编码的 32 字节 X25519 公钥并检查非全零。
///
/// # Errors
///
/// 编码格式错误、长度不为 32 字节或为全零非法公钥时返回错误。
pub fn decode_public_key_b64(encoded: &str) -> Result<[u8; 32], ProtocolError> {
    let trimmed = encoded.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
        .map_err(|_| ProtocolError::InvalidFormat("公钥 Base64 编码无效".to_owned()))?;
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| ProtocolError::InvalidFormat("公钥长度必须为 32 字节".to_owned()))?;
    if is_all_zero(&array) {
        return Err(ProtocolError::LowOrderPoint);
    }
    Ok(array)
}

/// 由 32 字节公钥计算完整 SHA-256 指纹（`sha256:<64位hex>`）。
#[must_use]
pub fn fingerprint_of_public_key(pub_key: &[u8; 32]) -> String {
    let digest = sha256(pub_key);
    format!("{FINGERPRINT_PREFIX}{}", hex::encode(digest))
}

/// 由 32 字节公钥计算 16 位短指纹，用于 UI 摘要与确认展示。
#[must_use]
pub fn short_fingerprint_of_public_key(pub_key: &[u8; 32]) -> String {
    let digest = sha256(pub_key);
    hex::encode(&digest[..8])
}

/// 由 32 字节公钥派生稳定 `nodeId`（`sha256(pub)[..16]` 的 URL-safe base64url）。
#[must_use]
pub fn node_id_of_public_key(pub_key: &[u8; 32]) -> String {
    let digest = sha256(pub_key);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&digest[..16])
}

/// 常数时间比较公钥与预期指纹字符串（支持带 `sha256:` 前缀与大小写不敏感 hex）。
///
/// # Errors
///
/// 指纹格式非法或与公钥不匹配时返回 [`ProtocolError::FingerprintMismatch`] 或格式错误。
pub fn verify_fingerprint(pub_key: &[u8; 32], expected: &str) -> Result<(), ProtocolError> {
    let normalized = expected
        .trim()
        .strip_prefix(FINGERPRINT_PREFIX)
        .unwrap_or(expected.trim());
    let expected_bytes = hex::decode(normalized)
        .map_err(|_| ProtocolError::InvalidFormat("预期指纹必须是 64 位十六进制".to_owned()))?;
    if expected_bytes.len() != 32 {
        return Err(ProtocolError::InvalidFormat(
            "预期指纹长度必须为 32 字节 SHA-256".to_owned(),
        ));
    }
    let actual = sha256(pub_key);
    if constant_time_equal(&actual, &expected_bytes) {
        Ok(())
    } else {
        Err(ProtocolError::FingerprintMismatch)
    }
}

/// 常数时间比较两段字节；长度不等也不提前返回，避免泄露长度。
#[must_use]
pub fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    let max_len = left.len().max(right.len());
    let mut diff = left.len() ^ right.len();
    for index in 0..max_len {
        let left_byte = left.get(index).copied().unwrap_or(0);
        let right_byte = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(left_byte ^ right_byte);
    }
    diff == 0
}

/// 计算 `RegisterHost` 挑战应答 PoP（X25519 DH + HMAC-SHA256）。
///
/// # Errors
///
/// 对端临时公钥为低阶点或 DH 计算失败时返回错误。
pub fn compute_register_host_proof(
    private_key: &[u8; 32],
    peer_public: &[u8; 32],
    node_id: &str,
    nonce: &str,
) -> Result<String, ProtocolError> {
    let shared = Zeroizing::new(dh(private_key, peer_public)?);
    let msg = format!("axon-relay-pop-v1:{}:{}", node_id.trim(), nonce.trim());
    let mac = hmac_sha256(&shared, msg.as_bytes());
    Ok(hex::encode(mac))
}

/// 计算 SHA-256 摘要。
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// X25519 密钥协商，常数时间拒绝全零输出（RFC 7748 §6.1）。
///
/// # Errors
///
/// 共享秘密为全零时返回 [`ProtocolError::LowOrderPoint`]。
pub fn dh(private: &[u8; 32], peer_public: &[u8; 32]) -> Result<[u8; 32], ProtocolError> {
    let shared = MontgomeryPoint(*peer_public).mul_clamped(*private).0;
    if is_all_zero(&shared) {
        return Err(ProtocolError::LowOrderPoint);
    }
    Ok(shared)
}

/// Noise 协议规范 HKDF-SHA256 双输出（Extract + Expand T1/T2）。
#[must_use]
pub fn hkdf2(chaining_key: &[u8; 32], input_key_material: &[u8]) -> ([u8; 32], [u8; 32]) {
    let temp_key = Zeroizing::new(hmac_sha256(chaining_key, input_key_material));
    let out1 = hmac_sha256(&temp_key, &[0x01]);
    let mut input2 = Zeroizing::new([0_u8; 33]);
    input2[..32].copy_from_slice(&out1);
    input2[32] = 0x02;
    let out2 = hmac_sha256(&temp_key, &*input2);
    (out1, out2)
}

/// Noise 协议规范 HKDF-SHA256 三输出（Extract + Expand T1/T2/T3）。
#[must_use]
pub fn hkdf3(chaining_key: &[u8; 32], input_key_material: &[u8]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let temp_key = Zeroizing::new(hmac_sha256(chaining_key, input_key_material));
    let out1 = hmac_sha256(&temp_key, &[0x01]);
    let mut buf = Zeroizing::new([0_u8; 33]);
    buf[..32].copy_from_slice(&out1);
    buf[32] = 0x02;
    let out2 = hmac_sha256(&temp_key, &*buf);
    buf[..32].copy_from_slice(&out2);
    buf[32] = 0x03;
    let out3 = hmac_sha256(&temp_key, &*buf);
    (out1, out2, out3)
}

/// ChaCha20-Poly1305 AEAD 加密（Noise 12 字节 Nonce：`[0, 0, 0, 0] || n.to_le_bytes()`）。
///
/// # Errors
///
/// AEAD 加密内部失败时返回错误。
pub fn aead_encrypt(
    key: &[u8; 32],
    counter: u64,
    ad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, ProtocolError> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce = make_noise_nonce(counter);
    cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: ad,
            },
        )
        .map_err(|_| ProtocolError::InvalidFormat("AEAD 加密失败".to_owned()))
}

/// ChaCha20-Poly1305 AEAD 解密。
///
/// # Errors
///
/// 认证标签不匹配或密文长度不足 16 字节时返回 [`ProtocolError::DecryptionFailed`]。
pub fn aead_decrypt(
    key: &[u8; 32],
    counter: u64,
    ad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, ProtocolError> {
    if ciphertext.len() < 16 {
        return Err(ProtocolError::DecryptionFailed);
    }
    let cipher = ChaCha20Poly1305::new(&Key::from(*key));
    let nonce = make_noise_nonce(counter);
    cipher
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: ciphertext,
                aad: ad,
            },
        )
        .map_err(|_| ProtocolError::DecryptionFailed)
}

fn hmac_sha256(key: &[u8; 32], data: &[u8]) -> [u8; 32] {
    let mut mac = match Hmac::<Sha256>::new_from_slice(key) {
        Ok(mac) => mac,
        Err(_) => return [0_u8; 32],
    };
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn make_noise_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    nonce[4..12].copy_from_slice(&counter.to_le_bytes());
    nonce
}

fn is_all_zero(bytes: &[u8; 32]) -> bool {
    let mut acc = 0_u8;
    for &byte in bytes {
        acc |= byte;
    }
    acc == 0
}

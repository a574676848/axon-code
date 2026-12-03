//! 宿主端静态 X25519 密钥对持久化与指纹摘要生成。
//!
//! 私钥持久化在 `<axon_root>/data/gateway/tunnel-identity.json`（Unix 下强制 0600），
//! 对外配对二维码与中继注册只暴露 `nodeId`、`publicKey` 与 `fingerprint`。

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use axon_tunnel_protocol::{StaticKeypair, TunnelPairingInfo};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

const TUNNEL_IDENTITY_REL_PATH: &str = "data/gateway/tunnel-identity.json";
const IDENTITY_FILE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredTunnelIdentity {
    version: u32,
    private_key_b64: String,
    node_id: String,
    public_key: String,
    fingerprint: String,
}

/// 解析 `<axon_root>/data/gateway/tunnel-identity.json` 路径。
#[must_use]
pub fn tunnel_identity_path(axon_root: &Path) -> PathBuf {
    axon_root.join(TUNNEL_IDENTITY_REL_PATH)
}

/// 读取现有宿主静态密钥对；若文件不存在则生成、原子写入并收紧权限。
///
/// # Errors
///
/// 文件损坏、无法创建目录或熵源不可用时返回中文错误说明。
pub fn load_or_create_tunnel_identity(axon_root: &Path) -> Result<StaticKeypair, String> {
    if let Some(existing) = load_tunnel_identity_if_present(axon_root)? {
        return Ok(existing);
    }
    let keypair =
        StaticKeypair::generate().map_err(|error| format!("生成隧道密钥失败：{error}"))?;
    let path = tunnel_identity_path(axon_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("创建隧道密钥目录 {} 失败：{error}", parent.display()))?;
    }
    let payload = StoredTunnelIdentity {
        version: IDENTITY_FILE_VERSION,
        private_key_b64: base64::engine::general_purpose::STANDARD.encode(keypair.private_bytes()),
        node_id: keypair.node_id(),
        public_key: keypair.public_key_b64(),
        fingerprint: keypair.fingerprint(),
    };
    let mut json = serde_json::to_vec_pretty(&payload)
        .map_err(|error| format!("序列化隧道密钥失败：{error}"))?;
    let tmp = path.with_extension("json.tmp");
    write_private_file(&tmp, &json)?;
    json.zeroize();
    fs::rename(&tmp, &path)
        .map_err(|error| format!("写入隧道密钥 {} 失败：{error}", path.display()))?;
    enforce_private_permissions(&path);
    Ok(keypair)
}

/// 仅当密钥文件已存在时读取（只读状态接口使用，不主动写盘）。
///
/// # Errors
///
/// 文件存在但无法读取或格式非法时返回错误信息。
pub fn load_tunnel_identity_if_present(axon_root: &Path) -> Result<Option<StaticKeypair>, String> {
    let path = tunnel_identity_path(axon_root);
    if !path.exists() {
        return Ok(None);
    }
    enforce_private_permissions(&path);
    let raw = fs::read_to_string(&path)
        .map_err(|error| format!("读取隧道密钥 {} 失败：{error}", path.display()))?;
    let stored: StoredTunnelIdentity = serde_json::from_str(&raw)
        .map_err(|error| format!("解析隧道密钥 {} 失败：{error}", path.display()))?;
    if stored.version != IDENTITY_FILE_VERSION {
        return Err(format!("不支持的隧道密钥版本：{}", stored.version));
    }
    let mut key_bytes = base64::engine::general_purpose::STANDARD
        .decode(stored.private_key_b64.trim())
        .map_err(|error| format!("解码隧道私钥失败：{error}"))?;
    let key_arr: [u8; 32] = key_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "隧道私钥长度必须为 32 字节".to_owned())?;
    key_bytes.zeroize();
    Ok(Some(StaticKeypair::from_private(key_arr)))
}

/// 从宿主静态密钥与中继地址列表构造用于二维码与档案建档的配对载荷。
#[must_use]
pub fn pairing_info_from_identity(
    keypair: &StaticKeypair,
    relay_urls: Vec<String>,
) -> TunnelPairingInfo {
    TunnelPairingInfo {
        relay_urls,
        node_id: keypair.node_id(),
        host_public_key: keypair.public_key_b64(),
        fingerprint: keypair.fingerprint(),
    }
}

/// 解析逗号、换行或分号分隔的中继地址配置并去重清理空白。
#[must_use]
pub fn parse_relay_urls(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', '\n', '\r', ';']) {
        let trimmed = part.trim().trim_end_matches('/').to_owned();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    out
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("刷盘 {} 失败：{error}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("设置 {} 权限失败：{error}", path.display()))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("写入 {} 失败：{error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("刷盘 {} 失败：{error}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn enforce_private_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.permissions().mode() & 0o777 != 0o600 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
fn enforce_private_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::parse_relay_urls;

    #[test]
    fn parse_relay_urls_splits_commas_newlines_and_semicolons_and_dedups() {
        let raw = " wss://relay-a.example.com/ws/ ,\nwss://relay-b.example.com/ws\r\nwss://relay-a.example.com/ws; wss://relay-c.example.com/ws/ ; ";
        assert_eq!(
            parse_relay_urls(raw),
            vec![
                "wss://relay-a.example.com/ws",
                "wss://relay-b.example.com/ws",
                "wss://relay-c.example.com/ws",
            ]
        );
    }
}

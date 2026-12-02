//! 桌面端系统凭据库适配器：基于 `keyring` 实现 [`SecretStorePort`]。

use axon_client_core::connection::secret_store::{
    SERVICE_NAME, SecretStorePort, SecretStoreStatus,
};

/// 基于系统凭据库（Windows Credential Manager / macOS Keychain / Linux Secret Service）的凭据端口。
#[derive(Debug, Default)]
pub struct DesktopSecretStore;

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
mod platform {
    use super::{SERVICE_NAME, SecretStoreStatus};

    fn entry(key_id: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE_NAME, key_id)
            .map_err(|error| format!("无法打开系统凭据库：{error}"))
    }

    pub(super) fn status() -> SecretStoreStatus {
        match entry("__axon_probe__") {
            Ok(probe) => match probe.get_password() {
                Ok(_) | Err(keyring::Error::NoEntry) => SecretStoreStatus::Available,
                Err(error) => SecretStoreStatus::Unavailable {
                    reason: format!("系统凭据库暂不可用：{error}"),
                },
            },
            Err(reason) => SecretStoreStatus::Unavailable { reason },
        }
    }

    pub(super) fn store(key_id: &str, secret: &str) -> Result<(), String> {
        entry(key_id)?
            .set_password(secret)
            .map_err(|error| format!("写入系统凭据库失败：{error}"))
    }

    pub(super) fn load(key_id: &str) -> Result<Option<String>, String> {
        match entry(key_id)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(format!("读取系统凭据库失败：{error}")),
        }
    }

    pub(super) fn delete(key_id: &str) -> Result<(), String> {
        match entry(key_id)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(format!("删除系统凭据库条目失败：{error}")),
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use super::SecretStoreStatus;

    const REASON: &str =
        "当前平台未接入系统凭据库（缺少 Secret Service），云档案凭据只在本次会话内保留";

    pub(super) fn status() -> SecretStoreStatus {
        SecretStoreStatus::Unavailable {
            reason: REASON.to_owned(),
        }
    }

    pub(super) fn store(_key_id: &str, _secret: &str) -> Result<(), String> {
        Err(REASON.to_owned())
    }

    pub(super) fn load(_key_id: &str) -> Result<Option<String>, String> {
        Err(REASON.to_owned())
    }

    pub(super) fn delete(_key_id: &str) -> Result<(), String> {
        Err(REASON.to_owned())
    }
}

impl SecretStorePort for DesktopSecretStore {
    fn status(&self) -> SecretStoreStatus {
        platform::status()
    }

    fn store(&self, key_id: &str, secret: &str) -> Result<(), String> {
        platform::store(key_id, secret)
    }

    fn load(&self, key_id: &str) -> Result<Option<String>, String> {
        platform::load(key_id)
    }

    fn delete(&self, key_id: &str) -> Result<(), String> {
        platform::delete(key_id)
    }
}

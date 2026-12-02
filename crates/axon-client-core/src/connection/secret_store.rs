//! 云档案凭据的存储端口与「试连接期临时凭据」的生命周期。
//!
//! 两条硬规则：
//!
//! 1. 凭据明文**永不落盘**：要么走宿主注册的 [`SecretStorePort`]（系统凭据库），
//!    要么只在本次会话的内存里（[`crate::connection::profile::CredentialSource::SessionOnly`]）。
//! 2. 试连接阶段用的那把 Key 只存在于一个会在 [`Drop`] 时清零的对象里，
//!    不写凭据库、不写状态文件、不进日志、不进错误文案。

use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

/// 凭据库服务名：同一条目按「服务名 + 档案 id」定位。
pub const SERVICE_NAME: &str = "axon-desktop";

/// 凭据库的可用性结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretStoreStatus {
    /// 可读写系统凭据库。
    Available,
    /// 不可用：调用方必须显式降级为 [`crate::connection::profile::CredentialSource::SessionOnly`]。
    Unavailable {
        /// 中文原因，直接可展示给用户。
        reason: String,
    },
}

impl SecretStoreStatus {
    /// 是否可用。
    #[must_use]
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }
}

/// 平台凭据库端口：由桌面端（`keyring`）或移动端（Keystore / Keychain）实现并在启动时注入。
pub trait SecretStorePort: Send + Sync {
    /// 探测凭据库是否可用。
    fn status(&self) -> SecretStoreStatus;

    /// 写入一条凭据。
    ///
    /// # Errors
    ///
    /// 凭据库不可用或写入失败；错误文案不得包含明文。
    fn store(&self, key_id: &str, secret: &str) -> Result<(), String>;

    /// 读取一条凭据；条目不存在时返回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 凭据库不可用或读取失败。
    fn load(&self, key_id: &str) -> Result<Option<String>, String>;

    /// 删除一条凭据；条目不存在时视为成功。
    ///
    /// # Errors
    ///
    /// 凭据库不可用或删除失败。
    fn delete(&self, key_id: &str) -> Result<(), String>;
}

/// 试连接期的一次性凭据。
///
/// 生命周期固定：由输入框构造 -> 只用于发第一次带鉴权请求 -> 成功则写入凭据库，
/// 失败即随作用域结束被清零。它不实现 `Clone`，也不实现 `Serialize`，
/// 因此无法被顺手塞进全局状态或状态文件。
pub struct PendingCredential {
    /// 明文；`Debug` 输出被遮蔽。
    secret: String,
}

impl PendingCredential {
    /// 由界面输入构造。
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self {
            secret: secret.into().trim().to_owned(),
        }
    }

    /// 取出明文用于发起一次请求。
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.secret
    }

    /// 明文是否为空（空值不应发起请求）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.secret.is_empty()
    }

    /// 把明文交给凭据库；成功后调用方应立即丢掉本对象。
    ///
    /// # Errors
    ///
    /// 凭据库不可用或写入失败。
    pub fn persist(&self, key_id: &str) -> Result<(), String> {
        store(key_id, &self.secret)
    }

    /// 把明文交给指定的凭据存储端口；用于可隔离测试与自定义凭据后端。
    ///
    /// # Errors
    ///
    /// 凭据库不可用或写入失败。
    pub fn persist_with(&self, port: &dyn SecretStorePort, key_id: &str) -> Result<(), String> {
        port.store(key_id, &self.secret)
    }
}

impl fmt::Debug for PendingCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingCredential(<已隐藏>)")
    }
}

impl Drop for PendingCredential {
    fn drop(&mut self) {
        // 没有 unsafe：把所有权取出来并逐字节清零再释放。
        let mut bytes = std::mem::take(&mut self.secret).into_bytes();
        bytes.fill(0);
        drop(bytes);
    }
}

/// 未注册平台凭据库时的默认实现：显式返回不可用，绝不静默落明文。
struct UnconfiguredSecretStore;

const UNCONFIGURED_REASON: &str = "当前宿主尚未接入系统凭据库，云档案凭据仅在本次会话内保留";

impl SecretStorePort for UnconfiguredSecretStore {
    fn status(&self) -> SecretStoreStatus {
        SecretStoreStatus::Unavailable {
            reason: UNCONFIGURED_REASON.to_owned(),
        }
    }

    fn store(&self, _key_id: &str, _secret: &str) -> Result<(), String> {
        Err(UNCONFIGURED_REASON.to_owned())
    }

    fn load(&self, _key_id: &str) -> Result<Option<String>, String> {
        Err(UNCONFIGURED_REASON.to_owned())
    }

    fn delete(&self, _key_id: &str) -> Result<(), String> {
        Err(UNCONFIGURED_REASON.to_owned())
    }
}

fn backend_slot() -> &'static RwLock<Arc<dyn SecretStorePort>> {
    static SLOT: OnceLock<RwLock<Arc<dyn SecretStorePort>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(Arc::new(UnconfiguredSecretStore)))
}

/// 注册当前宿主的系统凭据库后端。
pub fn install_secret_store(port: Arc<dyn SecretStorePort>) {
    let mut guard = backend_slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = port;
}

fn active_backend() -> Arc<dyn SecretStorePort> {
    backend_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// 探测凭据库是否可用。
#[must_use]
pub fn status() -> SecretStoreStatus {
    active_backend().status()
}

/// 写入一把凭据。
///
/// # Errors
///
/// 凭据库不可用或写入失败；错误文案不含明文。
pub fn store(key_id: &str, secret: &str) -> Result<(), String> {
    active_backend().store(key_id, secret)
}

/// 读取一把凭据；条目不存在时返回 `Ok(None)`。
///
/// # Errors
///
/// 凭据库不可用或读取失败。
pub fn load(key_id: &str) -> Result<Option<String>, String> {
    active_backend().load(key_id)
}

/// 删除一把凭据；条目本就不存在时视为成功。
///
/// # Errors
///
/// 凭据库不可用或删除失败。
pub fn delete(key_id: &str) -> Result<(), String> {
    active_backend().delete(key_id)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use super::{PendingCredential, SecretStorePort, SecretStoreStatus};

    #[derive(Default)]
    struct InMemorySecretStore {
        entries: Mutex<HashMap<String, String>>,
    }

    impl SecretStorePort for InMemorySecretStore {
        fn status(&self) -> SecretStoreStatus {
            SecretStoreStatus::Available
        }

        fn store(&self, key_id: &str, secret: &str) -> Result<(), String> {
            self.entries
                .lock()
                .expect("内存凭据锁")
                .insert(key_id.to_owned(), secret.to_owned());
            Ok(())
        }

        fn load(&self, key_id: &str) -> Result<Option<String>, String> {
            Ok(self
                .entries
                .lock()
                .expect("内存凭据锁")
                .get(key_id)
                .cloned())
        }

        fn delete(&self, key_id: &str) -> Result<(), String> {
            self.entries.lock().expect("内存凭据锁").remove(key_id);
            Ok(())
        }
    }

    #[test]
    fn pending_credential_hides_its_secret_from_debug_output() {
        let pending = PendingCredential::new("  sk-live-1234567890  ");
        assert_eq!(pending.expose(), "sk-live-1234567890");
        let rendered = format!("{pending:?}");
        assert!(!rendered.contains("sk-live"), "{rendered}");
        assert!(rendered.contains("已隐藏"), "{rendered}");
        assert!(!pending.is_empty());
    }

    #[test]
    fn empty_input_is_reported_as_empty_instead_of_reaching_the_network() {
        assert!(PendingCredential::new("   ").is_empty());
    }

    #[test]
    fn status_helper_reports_availability_in_the_boolean_form() {
        let status = super::status();
        assert_eq!(
            status.is_available(),
            matches!(status, SecretStoreStatus::Available)
        );
        if let SecretStoreStatus::Unavailable { reason } = status {
            assert!(!reason.is_empty(), "降级必须给出可展示的中文原因");
        }
    }

    #[test]
    fn in_memory_secret_store_round_trips() {
        let port: Arc<dyn SecretStorePort> = Arc::new(InMemorySecretStore::default());
        assert!(port.status().is_available());
        port.store("profile-1", "token-secret").expect("写入");
        assert_eq!(
            port.load("profile-1").expect("读取").as_deref(),
            Some("token-secret")
        );
        port.delete("profile-1").expect("删除");
        assert_eq!(port.load("profile-1").expect("读取"), None);
    }
}

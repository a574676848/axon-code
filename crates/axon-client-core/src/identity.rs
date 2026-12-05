//! Axon 跨端客户端身份注入：决定本端提交消息时的来源渠道与客户端标识。
//!
//! 桌面端在启动时注入 `desktop` 身份，移动端注入 `app` 身份；
//! 两者共用同一份提交与会话代码，不各自硬编码渠道字面量。

use std::sync::{OnceLock, RwLock};

/// 客户端入口身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity {
    /// 会话与提交事件使用的渠道名（例如 `"desktop"` 或 `"app"`）。
    pub session_channel: String,
    /// 提交信封的 `client` 字段值（例如 `"desktop"` 或 `"app"`）。
    pub client_name: String,
    /// 设备型号；移动端注入真实机型（如 Android `Build.MODEL`），桌面端为 `None`。
    pub device_model: Option<String>,
    /// 系统版本号；移动端注入，桌面端为 `None`。
    pub os_version: Option<String>,
    /// App 版本号；移动端注入，桌面端为 `None`。
    pub app_version: Option<String>,
}

impl ClientIdentity {
    /// 桌面工作台默认身份。
    #[must_use]
    pub fn desktop() -> Self {
        Self {
            session_channel: "desktop".to_owned(),
            client_name: "desktop".to_owned(),
            device_model: None,
            os_version: None,
            app_version: None,
        }
    }

    /// 移动端 App 身份。
    #[must_use]
    pub fn app() -> Self {
        Self {
            session_channel: "app".to_owned(),
            client_name: "app".to_owned(),
            device_model: None,
            os_version: None,
            app_version: None,
        }
    }

    /// 附加设备信息；移动端在启动时调用，配对签发时据此上报真实机型与版本。
    #[must_use]
    pub fn with_device_info(
        mut self,
        device_model: Option<String>,
        os_version: Option<String>,
        app_version: Option<String>,
    ) -> Self {
        self.device_model = device_model;
        self.os_version = os_version;
        self.app_version = app_version;
        self
    }
}

impl Default for ClientIdentity {
    fn default() -> Self {
        Self::desktop()
    }
}

fn identity_slot() -> &'static RwLock<ClientIdentity> {
    static SLOT: OnceLock<RwLock<ClientIdentity>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(ClientIdentity::desktop()))
}

/// 注入当前宿主进程的客户端身份；应在宿主启动早期调用。
pub fn install_client_identity(identity: ClientIdentity) {
    let mut guard = identity_slot()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = identity;
}

/// 读取当前生效的客户端身份；未显式注入时回落为桌面端默认身份。
#[must_use]
pub fn client_identity() -> ClientIdentity {
    identity_slot()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::{ClientIdentity, client_identity, install_client_identity};

    #[test]
    fn client_identity_can_switch_between_desktop_and_app() {
        let original = client_identity();
        install_client_identity(ClientIdentity::app());
        assert_eq!(client_identity().session_channel, "app");
        assert_eq!(client_identity().client_name, "app");
        install_client_identity(original);
    }
}

//! 密钥管理卡片的数据面：经 `axon-client-core` 转发的桌面端 IPC 壳。

pub use axon_client_core::connection::keys::{IssuedKeyView, KeyView};

/// 列出全部未吊销的 Key。
///
/// # Errors
///
/// 网关不可达、非 2xx 回执（403 归为「需要超管凭据」），或回执形状不符合契约。
#[tauri::command]
pub fn connection_keys_list() -> Result<Vec<KeyView>, String> {
    axon_client_core::connection::keys::connection_keys_list()
}

/// 签发一把新 Key：明文只在回执里出现一次。
///
/// # Errors
///
/// 标签为空白、网关不可达、非 2xx 回执（403 归为「需要超管凭据」），或回执形状不符。
#[tauri::command]
pub fn connection_keys_create(label: String) -> Result<IssuedKeyView, String> {
    axon_client_core::connection::keys::connection_keys_create(label)
}

/// 吊销一把 Key：对下一次鉴权立即生效。
///
/// # Errors
///
/// 标识为空或含非法字符、网关不可达、非 2xx 回执（403 归为「需要超管凭据」），
/// 或回执没有确认吊销。
#[tauri::command]
pub fn connection_keys_revoke(id: String) -> Result<(), String> {
    axon_client_core::connection::keys::connection_keys_revoke(id)
}

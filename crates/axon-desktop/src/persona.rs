//! 人格状态只读透传的桌面端 IPC 壳。

use serde_json::Value;

/// 读取已持久化的人格状态摘要。
///
/// # Errors
///
/// 网关不可达、未授权或响应不是合法 JSON 时返回中文诊断。
#[tauri::command(async)]
pub fn persona_summary() -> Result<Value, String> {
    axon_client_core::persona::persona_summary()
}

/// 读取形象资产（PNG 的 Base64 视图）。
///
/// # Errors
///
/// 网关不可达、未授权或形象尚未放置时返回中文诊断。
#[tauri::command(async)]
pub fn persona_portrait() -> Result<Value, String> {
    axon_client_core::persona::persona_portrait()
}

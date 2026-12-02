//! 供应商档案与模型目录的桌面端 IPC 转发层。

use crate::ipc::ConfigWriteResponse;
pub use axon_client_core::catalog::{
    ModelInput, ProviderInput, provider_profile_remove_at, provider_profile_upsert_at,
};

/// Tauri IPC 命令：整体保存一个供应商档案。
///
/// # Errors
///
/// 入参不合法、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn provider_profile_upsert(
    input: ProviderInput,
    models: Vec<ModelInput>,
    original_name: Option<String>,
) -> Result<ConfigWriteResponse, String> {
    axon_client_core::catalog::provider_profile_upsert(input, models, original_name)
}

/// Tauri IPC 命令：移除一个供应商档案及其全部模型。
///
/// # Errors
///
/// 供应商不存在、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn provider_profile_remove(name: String) -> Result<ConfigWriteResponse, String> {
    axon_client_core::catalog::provider_profile_remove(name)
}

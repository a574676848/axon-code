//! 上游供应商模型列表发现的桌面端 IPC 转发层。

pub use axon_client_core::discovery::{DiscoverModelsResponse, DiscoveredModelDto};

/// Tauri IPC 命令：获取供应商可用的模型列表。
///
/// # Errors
///
/// 网关不可达、凭据不匹配、后台服务版本过旧、供应商未登记且未给地址，或上游探测失败。
#[tauri::command(async)]
pub fn discover_models(
    provider: Option<String>,
    base_url: Option<String>,
    protocol: Option<String>,
    api_key_env: Option<String>,
) -> Result<DiscoverModelsResponse, String> {
    axon_client_core::discovery::discover_models(provider, base_url, protocol, api_key_env)
}

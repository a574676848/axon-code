//! MCP 运行态转发的桌面端 IPC 壳。

pub use axon_client_core::mcp_runtime::{load_status, reload};

/// Tauri IPC 命令：读取 MCP 运行态。
#[tauri::command(async)]
pub fn mcp_runtime_status(cwd: String) -> Result<serde_json::Value, String> {
    axon_client_core::mcp_runtime::mcp_runtime_status(cwd)
}

/// Tauri IPC 命令：重新加载 MCP 列表。
#[tauri::command(async)]
pub fn mcp_runtime_refresh(cwd: String) -> Result<serde_json::Value, String> {
    axon_client_core::mcp_runtime::mcp_runtime_refresh(cwd)
}

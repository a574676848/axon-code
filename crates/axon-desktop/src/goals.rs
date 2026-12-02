//! 目标看板的桌面端 IPC 转发层。

use serde_json::Value;

/// 列出可见目标。
#[tauri::command(async)]
pub fn goal_list(limit: Option<u32>, workspace_id: Option<String>) -> Result<Value, String> {
    axon_client_core::goals::goal_list(limit, workspace_id)
}

/// 读取单个目标的详情。
#[tauri::command(async)]
pub fn goal_get(goal_id: String) -> Result<Value, String> {
    axon_client_core::goals::goal_get(goal_id)
}

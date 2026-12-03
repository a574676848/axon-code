//! 工作区与会话清单的移动端 IPC 转发层（全部经网关访问远端主机）。

use axon_client_core::workspace::{
    SessionCreation, WorkspaceDto, execute_session_create, execute_session_draft,
    execute_session_rename, execute_session_reorder, execute_session_set_archived,
    execute_session_set_pinned, execute_workspace_add, execute_workspace_remove,
    workspace_list_maintained,
};
use tauri::State;

use crate::{MobileAppState, android_tls};

/// 获取远端工作区与会话清单。
///
/// # Errors
///
/// 网关不可达、鉴权失败或回执格式不合法时返回中文原因。
#[tauri::command(async)]
pub fn workspace_list(state: State<'_, MobileAppState>) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    workspace_list_maintained(state.sessions.as_ref())
}

/// 在远端登记一个工作区目录。
///
/// # Errors
///
/// 路径无效或网关拒绝时返回中文原因。
#[tauri::command(async)]
pub fn workspace_add(
    path: String,
    state: State<'_, MobileAppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    execute_workspace_add(state.sessions.as_ref(), &path)
}

/// 移除已登记的工作区。
///
/// # Errors
///
/// 目标不可移除或状态写入失败时返回中文原因。
#[tauri::command(async)]
pub fn workspace_remove(
    id: String,
    state: State<'_, MobileAppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    execute_workspace_remove(state.sessions.as_ref(), &id)
}

/// 在指定工作区内新建一条客户端草稿会话。
///
/// # Errors
///
/// 工作区不存在或状态写入失败时返回中文原因。
#[tauri::command(async)]
pub fn session_draft(
    workspace_id: String,
    state: State<'_, MobileAppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    execute_session_draft(state.sessions.as_ref(), &workspace_id)
}

/// 将草稿会话物化为远端真实会话。
///
/// # Errors
///
/// 网关不可达或服务端创建失败时返回中文原因。
#[tauri::command(async)]
pub fn session_create(
    workspace_id: String,
    state: State<'_, MobileAppState>,
) -> Result<SessionCreation, String> {
    android_tls::wait_ready();
    execute_session_create(state.sessions.as_ref(), &workspace_id)
}

/// 设置或取消会话置顶。
///
/// # Errors
///
/// 网关写入失败时返回中文原因。
#[tauri::command(async)]
pub fn session_set_pinned(
    session_id: String,
    pinned: bool,
    state: State<'_, MobileAppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    execute_session_set_pinned(state.sessions.as_ref(), &session_id, pinned)
}

/// 设置或取消会话归档。
///
/// # Errors
///
/// 网关写入失败时返回中文原因。
#[tauri::command(async)]
pub fn session_set_archived(
    session_id: String,
    archived: bool,
    state: State<'_, MobileAppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    execute_session_set_archived(state.sessions.as_ref(), &session_id, archived)
}

/// 重命名会话。
///
/// # Errors
///
/// 标题为空或网关写入失败时返回中文原因。
#[tauri::command(async)]
pub fn session_rename(
    session_id: String,
    title: String,
    state: State<'_, MobileAppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    execute_session_rename(state.sessions.as_ref(), &session_id, &title)
}

/// 保存指定工作区下会话的自定义排序。
///
/// # Errors
///
/// 状态写入失败时返回中文原因。
#[tauri::command(async)]
pub fn session_reorder(
    workspace_id: String,
    ordered_ids: Vec<String>,
    state: State<'_, MobileAppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    android_tls::wait_ready();
    execute_session_reorder(state.sessions.as_ref(), &workspace_id, ordered_ids)
}

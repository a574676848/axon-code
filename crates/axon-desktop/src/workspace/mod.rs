//! 工作区与车道的桌面端 IPC 转发层。

use tauri::State;

use crate::AppState;

pub use axon_client_core::workspace::{
    SessionCreation, SessionDto, WorkspaceDto, execute_session_create, execute_session_draft,
    execute_session_rename, execute_session_reorder, execute_session_set_archived,
    execute_session_set_pinned, execute_workspace_add, execute_workspace_remove, is_draft_id,
    strip_extended_prefix, workspace_list_at, workspace_list_maintained,
};

/// Tauri IPC 命令：获取真实工作区与车道列表。
#[tauri::command(async)]
pub fn workspace_list(state: State<'_, AppState>) -> Result<Vec<WorkspaceDto>, String> {
    workspace_list_maintained(state.sessions.as_ref())
}

/// Tauri IPC 命令：登记一个真实存在的工作区目录。
#[tauri::command(async)]
pub fn workspace_add(
    path: String,
    state: State<'_, AppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_workspace_add(state.sessions.as_ref(), &path)
}

/// Tauri IPC 命令：移除已登记的工作区。
#[tauri::command(async)]
pub fn workspace_remove(
    id: String,
    state: State<'_, AppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_workspace_remove(state.sessions.as_ref(), &id)
}

/// Tauri IPC 命令：在指定工作区内登记一条本机草稿会话。
#[tauri::command(async)]
pub fn session_draft(
    workspace_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_session_draft(state.sessions.as_ref(), &workspace_id)
}

/// Tauri IPC 命令：把草稿会话物化成真实会话，返回服务端生成的标识。
#[tauri::command(async)]
pub fn session_create(
    workspace_id: String,
    state: State<'_, AppState>,
) -> Result<SessionCreation, String> {
    execute_session_create(state.sessions.as_ref(), &workspace_id)
}

/// Tauri IPC 命令：设置或取消车道置顶。
#[tauri::command(async)]
pub fn session_set_pinned(
    session_id: String,
    pinned: bool,
    state: State<'_, AppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_session_set_pinned(state.sessions.as_ref(), &session_id, pinned)
}

/// Tauri IPC 命令：设置或取消车道归档。
#[tauri::command(async)]
pub fn session_set_archived(
    session_id: String,
    archived: bool,
    state: State<'_, AppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_session_set_archived(state.sessions.as_ref(), &session_id, archived)
}

/// Tauri IPC 命令：重命名车道。
#[tauri::command(async)]
pub fn session_rename(
    session_id: String,
    title: String,
    state: State<'_, AppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_session_rename(state.sessions.as_ref(), &session_id, &title)
}

/// Tauri IPC 命令：保存某个工作区下车道的自定义顺序。
#[tauri::command(async)]
pub fn session_reorder(
    workspace_id: String,
    ordered_ids: Vec<String>,
    state: State<'_, AppState>,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_session_reorder(state.sessions.as_ref(), &workspace_id, ordered_ids)
}

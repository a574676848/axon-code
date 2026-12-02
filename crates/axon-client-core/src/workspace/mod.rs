//! 工作区与会话车道控制逻辑。

mod model;
mod mutation;
mod projection;
#[cfg(test)]
mod tests;

pub use model::{DRAFT_ID_PREFIX, SessionDto, WorkspaceDto, is_draft_id, strip_extended_prefix};
pub(crate) use model::{generate_uuid, now_millis};
pub use mutation::{
    SessionCreation, execute_session_create, execute_session_draft, execute_session_rename,
    execute_session_reorder, execute_session_set_archived, execute_session_set_pinned,
    execute_workspace_add, execute_workspace_remove,
};
pub use projection::workspace_list_at;

use crate::session_source::SessionSource;

/// 读取工作区与车道列表，并在后台先清掉已经落库或过期的本地待激活记录。
///
/// # Errors
///
/// 数据源查询失败时返回错误消息。
pub fn workspace_list_maintained(source: &dyn SessionSource) -> Result<Vec<WorkspaceDto>, String> {
    mutation::prune_pending_sessions(source);
    workspace_list_at(source)
}

/// 按当前默认数据源读取工作区与车道列表。
///
/// # Errors
///
/// 数据源查询失败时返回错误消息。
pub fn workspace_list() -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    workspace_list_maintained(source.as_ref())
}

/// 在当前默认数据源上登记一个工作区目录。
///
/// # Errors
///
/// 目录不存在或服务端注册失败时返回错误消息。
pub fn workspace_add(path: String) -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    execute_workspace_add(source.as_ref(), &path)
}

/// 在当前默认数据源上移除已登记的工作区。
///
/// # Errors
///
/// 工作区不存在或读取状态失败时返回错误消息。
pub fn workspace_remove(id: String) -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    execute_workspace_remove(source.as_ref(), &id)
}

/// 在当前默认数据源上创建草稿会话。
///
/// # Errors
///
/// 工作区标识无效或状态保存失败时返回错误消息。
pub fn session_draft(workspace_id: String) -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    execute_session_draft(source.as_ref(), &workspace_id)
}

/// 在当前默认数据源上新建会话并返回真实标识。
///
/// # Errors
///
/// 服务端创建会话失败或状态保存失败时返回错误消息。
pub fn session_create(workspace_id: String) -> Result<SessionCreation, String> {
    let source = crate::session_source::default_source();
    execute_session_create(source.as_ref(), &workspace_id)
}

/// 在当前默认数据源上置顶或取消置顶车道。
///
/// # Errors
///
/// 网关更新失败或本地状态写入失败时返回错误消息。
pub fn session_set_pinned(session_id: String, pinned: bool) -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    execute_session_set_pinned(source.as_ref(), &session_id, pinned)
}

/// 在当前默认数据源上归档或取消归档车道。
///
/// # Errors
///
/// 网关更新失败或本地状态写入失败时返回错误消息。
pub fn session_set_archived(
    session_id: String,
    archived: bool,
) -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    execute_session_set_archived(source.as_ref(), &session_id, archived)
}

/// 在当前默认数据源上重命名车道。
///
/// # Errors
///
/// 标题为空或网关/本地状态写入失败时返回错误消息。
pub fn session_rename(session_id: String, title: String) -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    execute_session_rename(source.as_ref(), &session_id, &title)
}

/// 在当前默认数据源上保存车道手动排序。
///
/// # Errors
///
/// 排序列表为空或状态写入失败时返回错误消息。
pub fn session_reorder(
    workspace_id: String,
    ordered_ids: Vec<String>,
) -> Result<Vec<WorkspaceDto>, String> {
    let source = crate::session_source::default_source();
    execute_session_reorder(source.as_ref(), &workspace_id, ordered_ids)
}

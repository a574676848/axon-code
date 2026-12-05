//! 工作区与车道的写入路径：登记、移除与车道维护。
//!
//! 每一次写入都是「先动服务端、再落本地状态、最后重新投影」：本地状态里只保存
//! 用户自己的选择（登记项、置顶、归档、重命名、手动顺序），因此写入永远以
//! 运行态的真实结论为前提，不在本地造第二份事实。

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::session_source::{SessionEntry, SessionSource, WorkspaceEntry as RegistryWorkspace};
use crate::state::{
    DesktopState, PendingSession, RegisteredWorkspace, directory_label, load_state, save_state,
};

use super::model::{
    WorkspaceDto, draft_id, generate_uuid, is_draft_id, normalize, now_millis,
    strip_extended_prefix,
};
use super::projection::build_workspaces;

/// 待激活会话的有效期：超过这个时长服务端还看不见，就按废弃记录处理。
///
/// 一条草稿只要没提交过消息，服务端就永远不会有它；留着既不会被打开，也不该在
/// 状态文件里越积越多。
const PENDING_TTL_MS: u64 = 24 * 60 * 60 * 1_000;

/// 会话路由前缀（完整路径，`/api/v1` 已含）。
const SESSIONS_PATH: &str = "/api/v1/sessions";

/// 新建会话的落库结论：工作区快照与服务端刚给出的会话标识。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCreation {
    /// 刷新后的工作区与车道列表。
    pub sessions: Vec<WorkspaceDto>,
    /// 真实的会话标识；界面据此把目标切到这一条。
    pub session_id: String,
}

/// 移除范围：同一条登记项的两个身份。
///
/// 界面持有的是运行态工作区标识（`workspace-…`），而本地登记项以路径为身份。
/// 移除必须从任意一个身份都能定位到同一条登记项，否则「移除工作区」会在
/// 路径比较处静默失配，点了没有任何效果。
pub(super) struct RemovalScope {
    /// 运行态工作区标识。
    ids: Vec<String>,
    /// 归一化后的登记路径。
    paths: Vec<String>,
}

impl RemovalScope {
    /// 由运行态注册表与调用方给出的标识解析移除范围。
    ///
    /// 双向归一：按标识给的、按路径给的，都要落到同一组身份上，
    /// 并且只接受**完全相等**的匹配，路径相近的兄弟工作区绝不能被连带移除。
    pub(super) fn resolve(target: &str, records: &[RegistryWorkspace]) -> Self {
        let mut ids = vec![target.to_string()];
        let mut paths = vec![normalize(Path::new(target))];
        for record in records {
            let root = normalize(Path::new(&record.workspace_root));
            if record.workspace_id != target && !paths.contains(&root) {
                continue;
            }
            if !ids.contains(&record.workspace_id) {
                ids.push(record.workspace_id.clone());
            }
            if !paths.contains(&root) {
                paths.push(root);
            }
        }
        Self { ids, paths }
    }

    /// 从本地状态里摘除范围内的登记项及其派生记录；返回是否真的改动了什么。
    pub(super) fn apply(&self, desktop: &mut DesktopState) -> bool {
        let before = (
            desktop.workspaces.len(),
            desktop.pending_sessions.len(),
            desktop.session_order.len(),
        );
        desktop
            .workspaces
            .retain(|existing| !self.paths.contains(&normalize(Path::new(&existing.path))));
        // 待激活车道与手动顺序都属于被移除的工作区：留下它们会在重新添加同一
        // 目录时冒出一条谁也不认识的空会话。
        desktop
            .pending_sessions
            .retain(|session| !self.ids.contains(&session.workspace_id));
        desktop
            .session_order
            .retain(|workspace_id, _| !self.ids.contains(workspace_id));
        before
            != (
                desktop.workspaces.len(),
                desktop.pending_sessions.len(),
                desktop.session_order.len(),
            )
    }
}

/// 在给定数据源上登记一个工作区目录。
pub fn execute_workspace_add(
    source: &dyn SessionSource,
    path: &str,
) -> Result<Vec<WorkspaceDto>, String> {
    execute_workspace_add_with_mode(source, path, crate::connection::active_is_cloud())
}

pub(crate) fn resolve_workspace_add_root(
    source: &dyn SessionSource,
    trimmed: &str,
    remote: bool,
) -> Result<String, String> {
    if remote {
        // 远端/穿透主机目录在宿主机器上，客户端本地不得以 `is_dir()` 拦截，
        // 直接交由网关 `/api/v1/workspaces` 校验并返回规范根路径。
        let registered = source.ensure_workspace(trimmed)?;
        let root = if registered.workspace_root.trim().is_empty() {
            trimmed
        } else {
            registered.workspace_root.trim()
        };
        return Ok(strip_extended_prefix(root));
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_dir() {
        return Err(format!("目录不存在或不是文件夹：{trimmed}"));
    }
    let local = normalize(&candidate);
    // 先完成服务端注册；网关不可用或目录身份解析失败时不写入本地状态，
    // 避免留下后续刷新必然失败的无效登记项。
    source.ensure_workspace(&local)?;
    Ok(local)
}

pub(crate) fn execute_workspace_add_with_mode(
    source: &dyn SessionSource,
    path: &str,
    remote: bool,
) -> Result<Vec<WorkspaceDto>, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("工作区路径不能为空".to_string());
    }
    let canonical = resolve_workspace_add_root(source, trimmed, remote)?;

    let mut desktop = load_state();
    if !desktop
        .workspaces
        .iter()
        .any(|existing| normalize(Path::new(&existing.path)) == canonical)
    {
        desktop.workspaces.push(RegisteredWorkspace {
            name: directory_label(&canonical),
            path: canonical,
        });
        save_state(&desktop)?;
    }
    build_workspaces(source)
}

/// 在给定数据源上移除已登记的工作区。
pub fn execute_workspace_remove(
    source: &dyn SessionSource,
    id: &str,
) -> Result<Vec<WorkspaceDto>, String> {
    let target = id.trim();
    if target.is_empty() {
        return Err("工作区标识不能为空".to_string());
    }
    // 注册表是把界面标识解析成登记路径的唯一依据；读不到就如实报错，
    // 不做「猜一条登记项来删」的移除。
    let records = source.workspaces()?;
    let scope = RemovalScope::resolve(target, &records);
    let mut desktop = load_state();
    // 本机登记表命中时走真实移除；没命中说明这个标识不在本机注册表里。
    // 云档案的工作区由远端登记，本机本来就没有对应登记项：这种档案下「移除」的
    // 语义只是从客户端列表里拿掉，磁盘与远端会话都保留，因此改记一份隐藏清单，
    // 由 `build_workspaces` 在投影时过滤。重复移除同一标识时如实报错，不假装成功。
    if !scope.apply(&mut desktop) {
        if desktop.hidden_workspaces.iter().any(|item| item == target) {
            return Err(format!("工作区不在已登记清单中：{target}"));
        }
        desktop.hidden_workspaces.push(target.to_string());
    }
    save_state(&desktop)?;
    build_workspaces(source)
}

/// 新建一条本机草稿会话：只落本地占位，不向服务端登记任何东西。
///
/// 草稿的标识带 [`super::model::DRAFT_ID_PREFIX`] 前缀，服务端从未见过它；首条消息
/// 提交前必须先物化成真实会话（[`execute_session_create`]）。这样点一次「新建会话」
/// 不会在控制面留下一条永远没有内容、又删不掉的空间话。
///
/// **同一工作区同一时刻只需要一条草稿**：点两次不该留下两条空会话，因此已有草稿时
/// 直接复用。
pub fn execute_session_draft(
    source: &dyn SessionSource,
    workspace_id: &str,
) -> Result<Vec<WorkspaceDto>, String> {
    let workspace_id = workspace_id.trim();
    if workspace_id.is_empty() {
        return Err("工作区标识不能为空".to_string());
    }
    let mut desktop = load_state();
    let occupied = desktop
        .pending_sessions
        .iter()
        .any(|session| session.workspace_id == workspace_id && is_draft_id(&session.session_id));
    if !occupied {
        desktop.pending_sessions.push(PendingSession {
            session_id: draft_id(),
            workspace_id: workspace_id.to_string(),
            destination: format!("workbench-{}", generate_uuid()),
            created_at: now_millis(),
        });
        save_state(&desktop)?;
    }
    build_workspaces(source)
}

/// 物化一条会话：向服务端登记并返回真实标识。
///
/// 桌面新建的会话在本机先是草稿，首条消息提交前才来到这里：会话标识由
/// `POST /api/v1/sessions` 生成（客户端不派生），本机把那条草稿记录换成这个标识，
/// 回复目标与创建时间沿用草稿里的那一份，因此物化之后再提交仍然投得回去。
pub fn execute_session_create(
    source: &dyn SessionSource,
    workspace_id: &str,
) -> Result<SessionCreation, String> {
    let workspace_id = workspace_id.trim();
    if workspace_id.is_empty() {
        return Err("工作区标识不能为空".to_string());
    }
    // 只有「服务端还看不见」的待激活记录才值得处理；已经产生 Interaction 的会话
    // 早就是真实会话了，再拿它当新建目标会让「新会话」什么都不做。
    let observed: std::collections::HashSet<String> = source
        .sessions()?
        .into_iter()
        .map(|session| session.session_id)
        .collect();
    // 已登记、只是服务端还没来得及列出的那条连同目标直接复用；草稿留到下面物化，
    // 两种情况都不向服务端多建一条。
    let current = load_state();
    let reusable = current
        .pending_sessions
        .iter()
        .find(|session| {
            session.workspace_id == workspace_id && !observed.contains(&session.session_id)
        })
        .cloned();
    if let Some(record) = reusable
        && !is_draft_id(&record.session_id)
    {
        return Ok(SessionCreation {
            sessions: build_workspaces(source)?,
            session_id: record.session_id,
        });
    }
    // 会话标识由 `POST /api/v1/sessions` 生成，客户端不再本地派生。
    let session_id = source.create_session(workspace_id, None)?;

    /*
     * 写入前重新读取本地状态。
     *
     * 「读 → 网络 → 写」会留下一个丢失更新的窗口：窗口里来自别处的状态变更
     * （另一个窗口、命令行工具、用户直接编辑）都会被这次写入静默覆盖掉
     * （实测过：恢复桌面状态的同时新建会话，会把刚恢复的内容冲掉）。
     * 因此真正要写的那份状态必须在所有网络往返之后取。
     */
    let mut desktop = load_state();
    // 顺手清掉已落地为真实会话的本地待激活记录，避免越积越多。
    desktop
        .pending_sessions
        .retain(|session| !observed.contains(&session.session_id));

    let draft_at = desktop.pending_sessions.iter().position(|session| {
        session.workspace_id == workspace_id && is_draft_id(&session.session_id)
    });
    if let Some(index) = draft_at {
        // 就地换成真实标识：回复目标与创建时间都是用户刚才那一手的延续。
        let draft_id = desktop.pending_sessions[index].session_id.clone();
        desktop.pending_sessions[index].session_id = session_id.clone();
        // 用户在这条草稿上改过的名字与拖拽次序跟着标识一起搬过去：
        // 否则物化之后重命名与排序会静默失效。
        if let Some(title) = desktop.session_title.remove(&draft_id) {
            desktop.session_title.insert(session_id.clone(), title);
        }
        for order in desktop.session_order.values_mut() {
            for entry in order.iter_mut() {
                if *entry == draft_id {
                    *entry = session_id.clone();
                }
            }
        }
    } else {
        desktop
            .pending_sessions
            .retain(|session| session.session_id != session_id);
        desktop.pending_sessions.push(PendingSession {
            session_id: session_id.clone(),
            workspace_id: workspace_id.to_string(),
            destination: format!("workbench-{}", generate_uuid()),
            created_at: now_millis(),
        });
    }
    // 本地只保存用户重命名；未命名车道的占位文案在构建时回落。
    save_state(&desktop)?;

    Ok(SessionCreation {
        sessions: build_workspaces(source)?,
        session_id,
    })
}

/// 清理一条待激活记录是否已经失效。
///
/// 判据分两档：
/// - 服务端已经看得见、且已经有内容：会话表面的渠道、目标与标题都由服务端给出，
///   本地镜像不再承担任何职责；
/// - 服务端一直看不见、且超过有效期：那是一条废弃的草稿（或更早版本留下的孤儿
///   记录），留着既不会被打开，也只会在状态文件里越积越多。
fn pending_is_stale(pending: &PendingSession, sessions: &[SessionEntry], now_ms: u64) -> bool {
    match sessions
        .iter()
        .find(|session| session.session_id == pending.session_id)
    {
        Some(session) => session.interaction_count > 0,
        None => now_ms.saturating_sub(pending.created_at) >= PENDING_TTL_MS,
    }
}

/// 按运行态清单清理待激活记录；返回是否真的改动了状态。
pub(super) fn prune_pending(
    desktop: &mut DesktopState,
    sessions: &[SessionEntry],
    now_ms: u64,
) -> bool {
    let before = desktop.pending_sessions.len();
    desktop
        .pending_sessions
        .retain(|pending| !pending_is_stale(pending, sessions, now_ms));
    desktop.pending_sessions.len() != before
}

/// 读取运行态清单并落盘清理一次。
///
/// 清单读不到时原样返回、一条都不删：网关不可达不代表这些会话不存在，凭一次读失败
/// 丢掉本地记录等于让用户下次打开时凭空少一条会话。
pub(super) fn prune_pending_sessions(source: &dyn SessionSource) {
    let Ok(sessions) = source.sessions() else {
        return;
    };
    let mut desktop = load_state();
    if prune_pending(&mut desktop, &sessions, now_millis()) {
        let _ = save_state(&desktop);
    }
}

/// 在给定数据源上设置或取消车道置顶。
///
/// 先写运行态、再同步本地镜像：置顶是会话在 `sessions` 表里的状态，三端读的是同一份，
/// 因此失败必须原样上报（网关不可达、会话尚未登记），不能只在本地改一个标记让用户
/// 以为已经生效。本地镜像继续维护，是为了让「还没有产生回合、因而不在会话清单里」
/// 的新建会话保持住用户刚点下的选择。
pub fn execute_session_set_pinned(
    source: &dyn SessionSource,
    session_id: &str,
    pinned: bool,
) -> Result<Vec<WorkspaceDto>, String> {
    crate::session_menu::patch(session_id, Some(pinned), None)?;
    let mut desktop = load_state();
    desktop.session_pinned.retain(|id| id != session_id);
    if pinned {
        desktop.session_pinned.push(session_id.to_string());
    }
    save_state(&desktop)?;
    build_workspaces(source)
}

/// 在给定数据源上设置或取消车道归档。
///
/// 归档同样先写运行态：归档后从默认列表消失的依据是 `sessions.archived`，
/// 写不进去就必须让用户看见，否则「归档成功」只是本地假装。
pub fn execute_session_set_archived(
    source: &dyn SessionSource,
    session_id: &str,
    archived: bool,
) -> Result<Vec<WorkspaceDto>, String> {
    crate::session_menu::patch(session_id, None, Some(archived))?;
    let mut desktop = load_state();
    desktop.session_archived.retain(|id| id != session_id);
    if archived {
        desktop.session_archived.push(session_id.to_string());
    }
    save_state(&desktop)?;
    build_workspaces(source)
}

/// 在给定数据源上重命名车道。
///
/// 标题是 `sessions.title` 上的一份三端共用事实：先写网关，成功之后才更新本地镜像。
/// 反过来（先本地、再网关）会在网关失败时留下「桌面改名了、TUI 与命令行还是旧名」的
/// 分叉；本地镜像只负责在网关读不到时兜底展示用户的选择，它不是第二份事实。
///
/// 草稿例外：草稿只存在于本地状态里，服务端从未登记过它，发 PATCH 只会拿到 404，
/// 因此草稿的重命名仍然只写本地镜像。
pub fn execute_session_rename(
    source: &dyn SessionSource,
    session_id: &str,
    title: &str,
) -> Result<Vec<WorkspaceDto>, String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err("车道标题不能为空".to_string());
    }
    // 「读 → 网络 → 写」之间不能吞掉别人的本地变更，因此本地状态在网络往返之后才取。
    let previous = load_state().session_title.get(session_id).cloned();
    if !is_draft_id(session_id) {
        patch_session_title(session_id, trimmed)?;
    }
    let mut desktop = load_state();
    desktop
        .session_title
        .insert(session_id.to_string(), trimmed.to_string());
    if let Err(error) = save_state(&desktop) {
        return Err(rollback_gateway_title(
            previous.as_deref(),
            trimmed,
            error,
            |title| patch_session_title(session_id, title),
        ));
    }
    build_workspaces(source)
}

/// 把标题写进运行态 `sessions.title`。
///
/// 404 是「这条会话还不在运行态登记里」：它与路由缺失（后台版本过旧）修复动作不同，
/// 必须分开说。400 只会是空标题：网关不接受没有名字的车道。
fn patch_session_title(session_id: &str, title: &str) -> Result<(), String> {
    let path = format!(
        "{SESSIONS_PATH}/{}",
        crate::workspace_files_gateway::percent_encode(session_id)
    );
    let (status, response) =
        crate::gateway::patch_raw_at(&path, &serde_json::json!({ "title": title }))?;
    match status {
        200..=299 => Ok(()),
        404 => Err("会话尚未在运行态登记，重命名要等这条会话产生首条消息后才能保存".to_string()),
        400 => Err("网关拒绝了这次重命名请求：标题不能为空".to_string()),
        _ => Err(crate::gateway::gateway_status_message(status, &response)),
    }
}

/// 本地镜像落盘失败时的回滚：把网关标题写回改名前的值，并如实说明两端此刻的状态。
///
/// 从没在本机改过名（`previous` 为空）时无法原样写回：那一份标题来自首条入站消息。
/// 此时伪造一次「回滚」只会让两端各说一套，如实报告「网关已是新标题」更诚实。
pub(super) fn rollback_gateway_title(
    previous: Option<&str>,
    applied: &str,
    error: String,
    mut patch: impl FnMut(&str) -> Result<(), String>,
) -> String {
    let Some(previous) = previous else {
        return format!(
            "本地标题镜像写入失败：{error}（网关侧标题已是「{applied}」，重开界面以网关为准）"
        );
    };
    match patch(previous) {
        Ok(()) => format!("本地标题镜像写入失败：{error}；已把网关标题回滚为「{previous}」"),
        Err(rollback) => format!(
            "本地标题镜像写入失败：{error}；网关标题回滚失败：{rollback}（当前为「{applied}」）"
        ),
    }
}

/// 在给定数据源上保存某个工作区下车道的自定义顺序。
pub fn execute_session_reorder(
    source: &dyn SessionSource,
    workspace_id: &str,
    ordered_ids: Vec<String>,
) -> Result<Vec<WorkspaceDto>, String> {
    if ordered_ids.is_empty() {
        return Err("排序结果不能为空".to_string());
    }
    let mut desktop = load_state();
    desktop
        .session_order
        .insert(workspace_id.to_string(), ordered_ids);
    save_state(&desktop)?;
    build_workspaces(source)
}

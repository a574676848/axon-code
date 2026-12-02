//! 设置内的文档与目录管理：本机路径打开留在桌面宿主，网关 CRUD 转发至 `axon-client-core`。

use std::path::{Path, PathBuf};

use axon_config::ConfigLoader;
use serde::{Deserialize, Serialize};

pub use axon_client_core::documents::{DocumentTextDto, McpServerDto, McpServerInput, SkillDto};

/// 配置文件相对运行时根目录的名称。
const CONFIG_FILE: &str = "config.toml";
/// MCP 配置文件相对运行时根目录的路径。
const MCP_CONFIG_FILE: &str = ".mcp.json";
/// 技能目录相对运行时根目录的路径。
const SKILLS_DIR: &str = "skills";
/// 日志目录相对运行时根目录的路径。
const LOGS_DIR: &str = "data/logs";
/// 人设文件名。
const SOUL_FILE: &str = "SOUL.md";
/// 行为约束文件名。
const AGENTS_FILE: &str = "AGENTS.md";

/// 设置里可打开的目标。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentDto {
    /// 稳定标识。
    pub id: String,
    /// 显示名称。
    pub label: String,
    /// 绝对路径。
    pub path: String,
    /// 目标是目录还是文件。
    pub kind: String,
    /// 目标当前是否存在。
    pub exists: bool,
}

/// 解析运行时根目录。
fn axon_root() -> Result<PathBuf, String> {
    ConfigLoader::default_user_axon_root_path()
        .map_err(|error| format!("无法解析 Axon 运行时根目录：{error:?}"))
}

/// 设置内可打开的目标列表（仅本机路径存在性查询）。
fn catalog() -> Result<Vec<DocumentDto>, String> {
    let root = axon_root()?;
    let entries = [
        ("config", "打开配置文件", CONFIG_FILE, "file"),
        ("mcp", "打开 MCP 配置", MCP_CONFIG_FILE, "file"),
        ("skills", "打开技能目录", SKILLS_DIR, "dir"),
        ("soul", "打开人设文件", SOUL_FILE, "file"),
        ("agents", "打开行为文件", AGENTS_FILE, "file"),
        ("logs", "打开日志目录", LOGS_DIR, "dir"),
    ];
    Ok(entries
        .into_iter()
        .map(|(id, label, relative, kind)| {
            let path = root.join(relative);
            DocumentDto {
                id: id.to_string(),
                label: label.to_string(),
                exists: path.exists(),
                path: path.to_string_lossy().to_string(),
                kind: kind.to_string(),
            }
        })
        .collect())
}

/// Tauri IPC 命令：列出设置内可打开的目标及其存在状态。
///
/// # Errors
///
/// 无法解析运行时根目录时返回错误。
#[tauri::command(async)]
pub fn document_catalog() -> Result<Vec<DocumentDto>, String> {
    catalog()
}

/// 用系统默认方式打开文件所在位置或目录本身。
fn open_native(path: &Path, _is_dir: bool) -> Result<(), String> {
    crate::process::open_path(path).map_err(|error| format!("无法打开目标：{error}"))
}

/// Tauri IPC 命令：按标识打开对应的文件或其所在目录。
///
/// # Errors
///
/// 目标未知或系统打开失败时返回错误。
#[tauri::command(async)]
pub fn open_document(id: String) -> Result<(), String> {
    let entry = catalog()?
        .into_iter()
        .find(|candidate| candidate.id == id)
        .ok_or_else(|| format!("未知的打开目标：{id}"))?;
    open_native(Path::new(&entry.path), entry.kind == "dir")
}

/// Tauri IPC 命令：列出 MCP 服务器。
///
/// # Errors
///
/// 网关不可达、凭据不匹配或后台服务版本过旧。
#[tauri::command(async)]
pub fn mcp_list() -> Result<Vec<McpServerDto>, String> {
    axon_client_core::documents::mcp_list()
}

/// Tauri IPC 命令：新增或更新一台 MCP 服务器。
///
/// # Errors
///
/// 入参不合法、同名冲突、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn mcp_upsert(input: McpServerInput, original_name: Option<String>) -> Result<(), String> {
    axon_client_core::documents::mcp_upsert(input, original_name)
}

/// Tauri IPC 命令：移除一台 MCP 服务器。
///
/// # Errors
///
/// 服务器不存在、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn mcp_remove(name: String) -> Result<(), String> {
    axon_client_core::documents::mcp_remove(name)
}

/// Tauri IPC 命令：以完整 JSON 配置新增或更新一台 MCP 服务器。
///
/// # Errors
///
/// 入参不是合法 JSON 对象、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn mcp_upsert_raw(name: String, entry_json: String) -> Result<(), String> {
    axon_client_core::documents::mcp_upsert_raw(name, entry_json)
}

/// Tauri IPC 命令：列出已安装技能。
///
/// # Errors
///
/// 网关不可达、凭据不匹配或后台服务版本过旧。
#[tauri::command(async)]
pub fn skills_list() -> Result<Vec<SkillDto>, String> {
    axon_client_core::documents::skills_list()
}

/// Tauri IPC 命令：移除（删除）一个技能目录。
///
/// # Errors
///
/// 标识不合法、技能不存在、网关不可达或后台服务不含该路由。
#[tauri::command(async)]
pub fn skills_remove(id: String) -> Result<(), String> {
    axon_client_core::documents::skills_remove(id)
}

/// Tauri IPC 命令：读取人设或行为准则文档。
///
/// # Errors
///
/// 不支持的文档标识、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn document_read(id: String) -> Result<DocumentTextDto, String> {
    axon_client_core::documents::document_read(id)
}

/// Tauri IPC 命令：写入人设或行为准则文档。
///
/// # Errors
///
/// 不支持的文档标识、正文为空、网关不可达或后台服务版本过旧。
#[tauri::command(async)]
pub fn document_write(id: String, content: String) -> Result<(), String> {
    axon_client_core::documents::document_write(id, content)
}

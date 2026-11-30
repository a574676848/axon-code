//! 通用 Daemon 的 CLI 组合根与 IPC 客户端。

use crate::runtime_paths::resolve_daemon_endpoint;
use axon_daemon::infrastructure::ipc::JsonlIpcClient;
use axon_protocol::{DaemonCommand as ProtocolCommand, DaemonRequest};
use clap::{Args, Subcommand};
use serde_json::json;
use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[path = "daemon_host_runner.rs"]
pub(crate) mod daemon_host_runner;
/// 收口回投落点的装配实现：生产路径在模块内直接调用，跨模块用例经这里取同一份实现。
#[cfg(test)]
pub(crate) use daemon_host_runner::requeue::store_requeue_hook;
#[path = "daemon_service_manager.rs"]
mod daemon_service_manager;
#[path = "daemon_stop_request.rs"]
pub(crate) mod daemon_stop_request;
pub(crate) use daemon_service_manager::daemon_process_alive;

pub(crate) const DEFAULT_ENDPOINT: &str = crate::runtime_paths::DEFAULT_DAEMON_ENDPOINT;
pub(crate) const RUNTIME_DATA_DIR: &str = "data";
/// 管理面 IPC 请求的时限。
///
/// Daemon 卡在写锁或长请求时，管理命令（health/drain/status/cron 唤醒）必须失败返回而不是
/// 永久阻塞；超时是「结果未知」的安全失败，调用方按未确认重试。
pub(crate) const DAEMON_IPC_TIMEOUT: Duration = Duration::from_secs(10);

/// `axon daemon` 命令。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DaemonCommand {
    /// Daemon 动作。
    #[command(subcommand)]
    pub action: DaemonAction,
}

/// Daemon 动作集合。
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum DaemonAction {
    /// 将 Daemon 注册为当前用户的操作系统服务。
    Install,
    /// 删除当前用户的 Daemon 操作系统服务。
    Uninstall,
    /// 启动已注册的 Daemon 服务。
    Start,
    /// 停止 Daemon 服务。
    Stop,
    /// 查看 Daemon 服务是否已注册且正在运行。
    Status,
    /// 重启 Daemon 服务。
    Restart,
    /// 启动后台 Host 和跨平台 JSONL IPC。
    Run(DaemonRunCommand),
    /// attach Session 并 replay 事件。
    Attach(DaemonAttachCommand),
    /// 创建或更新持久 interval schedule。
    Schedule(DaemonScheduleCommand),
    /// 请求升级排空。
    Drain(DaemonDrainCommand),
    /// 查看 Daemon 内部健康指标。
    Health(DaemonHealthCommand),
}

/// Daemon 启动参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DaemonRunCommand {
    /// 用户 Axon 根目录；Daemon 会把 control.sqlite3 放到其 data 子目录。
    #[arg(long)]
    pub root: PathBuf,
    /// Provider 配置路径。
    #[arg(long = "config-path")]
    pub config_path: PathBuf,
    /// 本地 IPC endpoint。
    #[arg(long, default_value = DEFAULT_ENDPOINT)]
    pub endpoint: String,
}

/// attach 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DaemonAttachCommand {
    /// 本地 IPC endpoint。
    #[arg(long, default_value = DEFAULT_ENDPOINT)]
    pub endpoint: String,
    /// Session ID。
    pub session_id: String,
    /// 从指定事件序号继续。
    #[arg(long, default_value_t = 0)]
    pub sequence: u64,
    /// 上次 attach 返回的 Host generation。
    #[arg(long)]
    pub generation: Option<String>,
}

/// 持久 interval schedule 参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DaemonScheduleCommand {
    /// 本地 IPC endpoint。
    #[arg(long, default_value = DEFAULT_ENDPOINT)]
    pub endpoint: String,
    /// 稳定 schedule ID。
    pub schedule_id: String,
    /// 目标 Session；省略时按载荷的 workspaceId 新建（或沿用）一条定时任务会话。
    #[arg(long)]
    pub session_id: Option<String>,
    /// 调度 Action 类型。
    #[arg(long)]
    pub kind: String,
    /// 调度 Action 的 prompt。
    #[arg(long)]
    pub prompt: String,
    /// 调度归属的 Workspace ID。
    #[arg(long = "workspace-id")]
    pub workspace_id: String,
    /// interval 毫秒数。
    #[arg(long)]
    pub interval_ms: u64,
    /// 投递模式：follow_up 或 steer。
    #[arg(long, default_value = "follow_up")]
    pub delivery_mode: String,
}

/// Daemon 排空参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DaemonDrainCommand {
    /// 本地 IPC endpoint。
    #[arg(long, default_value = DEFAULT_ENDPOINT)]
    pub endpoint: String,
    /// 排空原因。
    #[arg(long, default_value = "cli_request")]
    pub reason: String,
}

/// Daemon 健康查询参数。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct DaemonHealthCommand {
    /// 本地 IPC endpoint。
    #[arg(long, default_value = DEFAULT_ENDPOINT)]
    pub endpoint: String,
}

/// 执行 Daemon CLI 命令。
pub fn run_daemon(command: &DaemonCommand) -> crate::CliRunResult {
    match &command.action {
        DaemonAction::Install => run_service_action(ServiceAction::Install),
        DaemonAction::Uninstall => run_service_action(ServiceAction::Uninstall),
        DaemonAction::Start => run_service_action(ServiceAction::Start),
        DaemonAction::Stop => run_service_action(ServiceAction::Stop),
        DaemonAction::Status => run_service_action(ServiceAction::Status),
        DaemonAction::Restart => run_service_action(ServiceAction::Restart),
        DaemonAction::Run(command) => daemon_host_runner::run_daemon_host(command),
        DaemonAction::Attach(command) => send_request(
            &command.endpoint,
            ProtocolCommand::Attach {
                session_id: command.session_id.clone(),
                resume_cursor: command.generation.as_ref().map(|generation| {
                    axon_domain::ConsumerCursor::new(generation, command.sequence)
                }),
                capabilities: Vec::new(),
            },
        ),
        DaemonAction::Schedule(command) => send_request(
            &command.endpoint,
            ProtocolCommand::UpsertSchedule {
                schedule_id: command.schedule_id.clone(),
                session_id: command.session_id.clone(),
                kind: command.kind.clone(),
                interval_ms: command.interval_ms,
                delivery_mode: command.delivery_mode.clone(),
                payload: json!({"prompt": command.prompt, "workspaceId": command.workspace_id}),
            },
        ),
        DaemonAction::Drain(command) => send_request(
            &command.endpoint,
            ProtocolCommand::Drain {
                reason: command.reason.clone(),
                target_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        ),
        DaemonAction::Health(command) => {
            send_request(&command.endpoint, ProtocolCommand::GetHealth)
        }
    }
}

#[derive(Clone, Copy)]
enum ServiceAction {
    Install,
    Uninstall,
    Start,
    Stop,
    Status,
    Restart,
}

fn run_service_action(action: ServiceAction) -> crate::CliRunResult {
    let config_path = match crate::resolved_config_path(None) {
        Ok(path) => path,
        Err(error) => return cli_error_result(error.to_owned()),
    };
    let root = match axon_config::runtime_axon_root_path(&config_path) {
        Ok(root) => root,
        Err(error) => return cli_error_result(format!("{error:?}")),
    };
    let runtime_dir = root.join(RUNTIME_DATA_DIR);
    let result = match action {
        ServiceAction::Install => daemon_service_manager::install(&config_path, &runtime_dir),
        ServiceAction::Uninstall => daemon_service_manager::uninstall(&runtime_dir),
        ServiceAction::Start => daemon_service_manager::start(&config_path, &runtime_dir),
        ServiceAction::Stop => daemon_service_manager::stop(&runtime_dir),
        ServiceAction::Status => {
            let running = daemon_service_manager::service_running(&runtime_dir);
            // 进程在但 IPC 不通是不可用状态：必须非零退出，否则运维会照着 exit 0 判断健康。
            let health = probe_health(DEFAULT_ENDPOINT);
            let ipc_ok = health.is_ok();
            let report = serde_json::json!({
                "installed": daemon_service_manager::installed(),
                "running": running,
                "ipcOk": ipc_ok,
                "runtimeSchemaVersion": runtime_schema_version(&runtime_dir),
                "healthError": health.err(),
            });
            return crate::CliRunResult {
                exit_code: u8::from(running && !ipc_ok),
                stdout: format!("{report}\n"),
                stderr: String::new(),
            };
        }
        ServiceAction::Restart => daemon_service_manager::restart(&config_path, &runtime_dir),
    };
    result.map_or_else(cli_error_result, |()| crate::CliRunResult {
        exit_code: 0,
        stdout: "Daemon 服务操作完成。\n".to_owned(),
        stderr: String::new(),
    })
}

fn cli_error_result(error: String) -> crate::CliRunResult {
    crate::CliRunResult {
        exit_code: 1,
        stdout: String::new(),
        stderr: error,
    }
}

fn send_request(endpoint: &str, command: ProtocolCommand) -> crate::CliRunResult {
    let request = DaemonRequest {
        message_type: "command".to_owned(),
        request_id: format!("cli-{}", now_ms()),
        protocol_version: axon_protocol::DAEMON_PROTOCOL_VERSION,
        client_id: "axon-cli".to_owned(),
        session_id: None,
        command,
    };
    let endpoint = match resolve_daemon_endpoint(endpoint, None) {
        Ok(endpoint) => endpoint,
        Err(error) => return cli_error_result(error),
    };
    match JsonlIpcClient::connect(&endpoint)
        .and_then(|mut client| client.send_with_timeout(&request, DAEMON_IPC_TIMEOUT))
    {
        Ok(response) => crate::CliRunResult {
            exit_code: u8::from(!response.ok),
            stdout: response.body.to_string(),
            stderr: String::new(),
        },
        Err(error) => cli_error_result(format!(
            "无法连接 Axon Daemon（IPC 端点 {endpoint}）：{error}\n"
        )),
    }
}

/// 探活：向 Daemon 发一次 `GetHealth`，返回其正文。
///
/// 「进程活着」不等于「服务可用」：IPC 未绑定、运行态库版本不兼容、进程僵死时进程仍在，
/// 但所有命令都不会成功。启动与状态判定都必须以这条探活为准。
pub(crate) fn probe_health(endpoint: &str) -> Result<serde_json::Value, String> {
    let request = DaemonRequest {
        message_type: "command".to_owned(),
        request_id: format!("cli-health-{}", now_ms()),
        protocol_version: axon_protocol::DAEMON_PROTOCOL_VERSION,
        client_id: "axon-cli".to_owned(),
        session_id: None,
        command: ProtocolCommand::GetHealth,
    };
    let endpoint = resolve_daemon_endpoint(endpoint, None)?;
    let mut client = JsonlIpcClient::connect(&endpoint)
        .map_err(|error| format!("连接 Daemon IPC 失败：{error}"))?;
    let response = client
        .send_with_timeout(&request, DAEMON_IPC_TIMEOUT)
        .map_err(|error| format!("Daemon 健康查询超时或失败：{error}"))?;
    if !response.ok {
        return Err(format!("Daemon 拒绝健康查询：{}", response.body));
    }
    Ok(response.body)
}

/// 读取运行态库记录的 schema 版本；库不存在或读不出来时为空。
///
/// 只读打开：诊断路径不得触发建库或迁移，否则「看状态」会顺手改掉现场。
pub(crate) fn runtime_schema_version(runtime_dir: &std::path::Path) -> Option<i64> {
    let path = runtime_dir.join("control.sqlite3");
    if !path.is_file() {
        return None;
    }
    let connection =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    connection
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .ok()
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

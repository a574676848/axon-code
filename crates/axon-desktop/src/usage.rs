//! 用量统计的桌面端 IPC 转发层。

use serde_json::Value;

/// 大盘概览：汇总指标、迷你走势、活动热力图与健康时间线。
#[tauri::command(async)]
pub fn usage_overview(
    period: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    source: Option<String>,
) -> Result<Value, String> {
    axon_client_core::usage::usage_overview(period, provider, model, source)
}

/// 用量分布与排行：按模型或供应商维度，附时间序列与占比。
#[tauri::command(async)]
pub fn usage_distribution(
    dimension: Option<String>,
    period: Option<String>,
) -> Result<Value, String> {
    axon_client_core::usage::usage_distribution(dimension, period)
}

/// 延迟与效率诊断：分位数、散点样本与模型单价效益。
#[tauri::command(async)]
pub fn usage_diagnostics(period: Option<String>) -> Result<Value, String> {
    axon_client_core::usage::usage_diagnostics(period)
}

/// 实时滑窗读数：进程内滑动窗口的每分钟吞吐与请求结果。
#[tauri::command(async)]
pub fn usage_realtime(window: Option<String>) -> Result<Value, String> {
    axon_client_core::usage::usage_realtime(window)
}

/// 请求事件日志：按模型、来源、状态过滤，游标分页。
#[tauri::command(async)]
pub fn usage_events(
    model: Option<String>,
    source: Option<String>,
    status: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
) -> Result<Value, String> {
    axon_client_core::usage::usage_events(model, source, status, cursor, limit)
}

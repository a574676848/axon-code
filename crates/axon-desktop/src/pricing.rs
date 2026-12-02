//! 模型定价的桌面端 IPC 转发层。

use serde_json::Value;

/// 列出全部价格规则，按服务端的四级全序返回。
#[tauri::command(async)]
pub fn pricing_rules() -> Result<Value, String> {
    axon_client_core::pricing::pricing_rules()
}

/// 新建一条价格规则；返回服务端生成的规则 ID。
#[tauri::command(async)]
pub fn pricing_save_rule(payload: Value) -> Result<Value, String> {
    axon_client_core::pricing::pricing_save_rule(payload)
}

/// 读取每日自动同步任务的状态。
#[tauri::command(async)]
pub fn pricing_auto_sync() -> Result<Value, String> {
    axon_client_core::pricing::pricing_auto_sync()
}

/// 打开或关闭每日自动同步；打开时由后端创建或启用系统 Cron 任务。
#[tauri::command(async)]
pub fn pricing_set_auto_sync(enabled: bool) -> Result<Value, String> {
    axon_client_core::pricing::pricing_set_auto_sync(enabled)
}

/// 按 ID 删除一条价格规则。
#[tauri::command(async)]
pub fn pricing_delete_rule(rule_id: String) -> Result<Value, String> {
    axon_client_core::pricing::pricing_delete_rule(rule_id)
}

/// 从 models.dev 同步费率；服务端有 60 秒手动同步防抖。
#[tauri::command(async)]
pub fn pricing_sync() -> Result<Value, String> {
    axon_client_core::pricing::pricing_sync()
}

/// 按当前规则重算已落库的历史成本。
#[tauri::command(async)]
pub fn pricing_recalculate() -> Result<Value, String> {
    axon_client_core::pricing::pricing_recalculate()
}

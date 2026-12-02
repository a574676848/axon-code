//! 输入历史的桌面端 IPC 转发层。

pub use axon_client_core::input_history::{append_input_history, list_input_history};

/// Tauri IPC 命令：读取输入历史（最早在前）。
#[tauri::command(async)]
pub fn input_history_list() -> Result<Vec<String>, String> {
    axon_client_core::input_history::input_history_list()
}

/// Tauri IPC 命令：记录一条输入历史。
#[tauri::command(async)]
pub fn input_history_append(text: String) -> Result<Vec<String>, String> {
    axon_client_core::input_history::input_history_append(text)
}

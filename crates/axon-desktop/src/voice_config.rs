//! 独立 `[voice]` 段的桌面端 IPC 转发层。

pub use axon_client_core::voice_config::{
    VoiceChannelDto, VoiceChannelInput, VoiceConfigDto, VoiceModelDto, VoiceModelInput,
    voice_channel_profile_remove_at, voice_channel_profile_upsert_at, voice_config_read_at,
};

use crate::ipc::ConfigWriteResponse;

/// Tauri IPC 命令：读取脱敏后的整段语音配置（凭据状态经网关真实探测）。
///
/// # Errors
///
/// 网关不可达、回执结构不符或后台配置无法解析。
#[tauri::command(async)]
pub fn voice_config_read() -> Result<VoiceConfigDto, String> {
    axon_client_core::voice_config::voice_config_read()
}

/// Tauri IPC 命令：整段替换语音配置并落盘，密钥明文按渠道名保留。
///
/// # Errors
///
/// 语音配置校验未通过、网关不可达或后台服务写入失败。
#[tauri::command(async)]
pub fn voice_config_apply(input: VoiceConfigDto) -> Result<ConfigWriteResponse, String> {
    axon_client_core::voice_config::voice_config_apply(input)
}

/// Tauri IPC 命令：整体保存一个语音供应商档案（渠道参数 + 该渠道名下全部模型）。
///
/// # Errors
///
/// 入参不合法、名称冲突、网关不可达或后台服务拒绝落盘。
#[tauri::command(async)]
pub fn voice_channel_profile_upsert(
    input: VoiceChannelInput,
    models: Vec<VoiceModelInput>,
    original_name: Option<String>,
) -> Result<ConfigWriteResponse, String> {
    axon_client_core::voice_config::voice_channel_profile_upsert(input, models, original_name)
}

/// Tauri IPC 命令：移除一个语音供应商及其名下全部模型。
///
/// # Errors
///
/// 渠道不存在、网关不可达或后台服务拒绝落盘。
#[tauri::command(async)]
pub fn voice_channel_profile_remove(name: String) -> Result<ConfigWriteResponse, String> {
    axon_client_core::voice_config::voice_channel_profile_remove(name)
}

//! 独立 `[voice]` 段：用户层语音供应商渠道与 ASR / TTS 语音产品配置。
//!
//! 公共字段同构复用 `ProviderConfig` / `ModelConfig` 的语义（渠道即供应商、
//! 音色与语速即语音产品参数），存储独立成段避免与文本模型目录混用；仅
//! `role`（`asr` / `tts`）、`voice` 与 `speech_rate` 为语音专属字段。

use std::collections::BTreeSet;

use axon_domain::{AxonError, AxonResult};
use serde::{Deserialize, Serialize};

use crate::{
    DEFAULT_CHANNEL_PRIORITY, DEFAULT_CHANNEL_WEIGHT, PROVIDER_PROTOCOL_DASHSCOPE,
    PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL, PROVIDER_WIRE_TRANSPORT_HTTP,
    PROVIDER_WIRE_TRANSPORT_WEBSOCKET,
};

/// 语音能力角色：语音识别（ASR）。
pub const VOICE_ROLE_ASR: &str = "asr";
/// 语音能力角色：语音合成（TTS）。
pub const VOICE_ROLE_TTS: &str = "tts";

/// 火山引擎默认语音根域名（运行时按 ASR / TTS 自动补齐默认流式端点）。
pub const DEFAULT_VOLC_VOICE_BASE_URL: &str = "wss://openspeech.bytedance.com";
/// 火山引擎默认流式合成端点路径。
pub const DEFAULT_VOLC_TTS_PATH: &str = "/api/v3/plan/tts/unidirectional/stream";
/// 火山引擎默认流式识别端点路径。
pub const DEFAULT_VOLC_ASR_PATH: &str = "/api/v3/plan/sauc/bigmodel_nostream";
/// 阿里百炼默认语音接入地址。
pub const DEFAULT_DASHSCOPE_VOICE_BASE_URL: &str =
    "wss://dashscope.aliyuncs.com/api-ws/v1/inference";

/// 语音渠道支持的供应商协议清单（一期：火山引擎与阿里百炼）。
pub const VOICE_CHANNEL_PROTOCOLS: [&str; 2] = [
    PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL,
    PROVIDER_PROTOCOL_DASHSCOPE,
];
/// 语音渠道支持的传输链路清单。
pub const VOICE_WIRE_TRANSPORTS: [&str; 2] = [
    PROVIDER_WIRE_TRANSPORT_WEBSOCKET,
    PROVIDER_WIRE_TRANSPORT_HTTP,
];
/// 语音模型支持的能力角色清单（识别与合成）。
pub const VOICE_ROLES: [&str; 2] = [VOICE_ROLE_ASR, VOICE_ROLE_TTS];

/// 默认语音渠道协议。
pub const DEFAULT_VOICE_PROTOCOL: &str = PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL;
/// 默认语音传输链路。
pub const DEFAULT_VOICE_WIRE_TRANSPORT: &str = PROVIDER_WIRE_TRANSPORT_WEBSOCKET;
/// 语速下限。
pub const VOICE_SPEECH_RATE_MIN: i32 = -50;
/// 语速上限。
pub const VOICE_SPEECH_RATE_MAX: i32 = 100;

/// 按供应商协议推导默认密钥环境变量名；未知协议返回 None。
#[must_use]
pub fn default_voice_api_key_env(protocol: &str) -> Option<&'static str> {
    match protocol {
        PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL => Some("ARK_KEY"),
        PROVIDER_PROTOCOL_DASHSCOPE => Some("DASHSCOPE_API_KEY"),
        _ => None,
    }
}

/// 按供应商协议推导默认接入地址；未知协议返回 None。
#[must_use]
pub fn default_voice_base_url(protocol: &str) -> Option<&'static str> {
    match protocol {
        PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL => Some(DEFAULT_VOLC_VOICE_BASE_URL),
        PROVIDER_PROTOCOL_DASHSCOPE => Some(DEFAULT_DASHSCOPE_VOICE_BASE_URL),
        _ => None,
    }
}

/// 判断地址是否仅包含协议与主机（不含具体业务路径）。
fn is_origin_only_url(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let trimmed = rest.trim_end_matches('/');
    !trimmed.is_empty() && !trimmed.contains('/') && !trimmed.contains('?')
}

/// 按供应商协议与角色解析实际运行端点。
///
/// 火山引擎填写根域名（如 `wss://openspeech.bytedance.com`）时，自动按 ASR / TTS 补齐
/// 默认流式端点，使单张供应商卡片可同时承载识别与合成；填写完整端点时原样保留。
#[must_use]
pub fn resolve_voice_endpoint(protocol: &str, raw_base_url: &str, role: &str) -> String {
    let trimmed = raw_base_url.trim();
    if protocol == PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL && is_origin_only_url(trimmed) {
        let host = trimmed.trim_end_matches('/');
        let suffix = match role {
            VOICE_ROLE_TTS => DEFAULT_VOLC_TTS_PATH,
            VOICE_ROLE_ASR => DEFAULT_VOLC_ASR_PATH,
            _ => "",
        };
        if !suffix.is_empty() {
            return format!("{host}{suffix}");
        }
    }
    trimmed.to_owned()
}

/// 将面向用户的语音产品型号归一为上游协议所需的 Resource-Id。
///
/// 火山引擎填写 `doubao-seed-tts-2.0` 自动映射为 `seed-tts-2.0`，
/// `doubao-seed-asr-2.0` 自动映射为 `volc.seedasr.sauc.duration`；其余取值原样透传。
#[must_use]
pub fn resolve_voice_resource_id(protocol: &str, model_id: &str) -> String {
    let trimmed = model_id.trim();
    if protocol == PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL {
        return match trimmed {
            "doubao-seed-tts-2.0" => "seed-tts-2.0".to_owned(),
            "doubao-seed-asr-2.0" => "volc.seedasr.sauc.duration".to_owned(),
            _ => trimmed.to_owned(),
        };
    }
    trimmed.to_owned()
}

fn voice_protocol_supported(protocol: &str) -> bool {
    VOICE_CHANNEL_PROTOCOLS.contains(&protocol)
}

fn voice_url_allowed(url: &str) -> bool {
    url.starts_with("ws://")
        || url.starts_with("wss://")
        || url.starts_with("http://")
        || url.starts_with("https://")
}

/// 语音渠道：公共字段与 `ProviderConfig` 同构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceChannelConfig {
    /// 渠道名称，段内唯一，供模型 `channel` 引用。
    pub name: String,
    /// 是否参与语音渠道路由。
    pub enabled: bool,
    /// 协议类型，复用 provider 协议族。
    pub protocol: String,
    /// API 基址。
    pub base_url: String,
    /// API key 环境变量名。
    pub api_key_env: Option<String>,
    /// 直接配置的 API key，优先级高于 `api_key_env`。
    pub api_key: Option<String>,
    /// 底层传输链路：http 或 websocket。
    pub wire_transport: String,
    /// WebSocket URL，为空时由 `base_url` 推导。
    pub websocket_url: Option<String>,
    /// 渠道优先级，数值越大越优先。
    pub priority: i32,
    /// 同优先级渠道权重。
    pub weight: u32,
}

impl Default for VoiceChannelConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            protocol: DEFAULT_VOICE_PROTOCOL.to_owned(),
            base_url: String::new(),
            api_key_env: None,
            api_key: None,
            wire_transport: DEFAULT_VOICE_WIRE_TRANSPORT.to_owned(),
            websocket_url: None,
            priority: DEFAULT_CHANNEL_PRIORITY,
            weight: DEFAULT_CHANNEL_WEIGHT,
        }
    }
}

/// 语音模型：公共字段与 `ModelConfig` 同构，另加语音专属字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceModelConfig {
    /// 模型路由名称，段内唯一。
    pub name: String,
    /// 引用的渠道名称，对应 `VoiceChannelConfig::name`。
    pub channel: String,
    /// 上游模型标识。
    pub id: String,
    /// 语音能力角色：asr 或 tts。
    pub role: String,
    /// 音色标识；tts 角色必填，asr 留空。
    pub voice: String,
    /// 语速，范围 -50..=100，0 为默认（仅 tts 使用）。
    pub speech_rate: i32,
    /// 模型优先级，数值越大越优先；与渠道优先级共同决定选择顺序。
    pub priority: i32,
    /// 同优先级模型的权重，权重越大越优先。
    pub weight: u32,
}

impl Default for VoiceModelConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            channel: String::new(),
            id: String::new(),
            role: VOICE_ROLE_ASR.to_owned(),
            voice: String::new(),
            speech_rate: 0,
            priority: DEFAULT_CHANNEL_PRIORITY,
            weight: DEFAULT_CHANNEL_WEIGHT,
        }
    }
}

/// 用户层语音配置（独立 `[voice]` 段）。
///
/// 没有总开关：有可用模型即可用。车道也不落配置，运行时按模型角色推导，
/// 避免让用户维护一个「应该由代码决定」的字段。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    /// 语音渠道目录。
    pub channels: Vec<VoiceChannelConfig>,
    /// 语音模型目录。
    pub models: Vec<VoiceModelConfig>,
}

/// 候选的合成权重：渠道权重 × 模型权重，用于同优先级内排序。
fn candidate_weight(candidate: &(&VoiceModelConfig, &VoiceChannelConfig)) -> u64 {
    u64::from(candidate.1.weight) * u64::from(candidate.0.weight)
}

impl VoiceConfig {
    /// 是否有可用于语音会话的配置。
    ///
    /// 替代原先的总开关：有模型即视为可用，调用方不再询问「开没开」。
    #[must_use]
    pub fn is_available(&self) -> bool {
        !self.models.is_empty()
    }

    /// 按角色列出候选（模型, 渠道），已排好尝试顺序。
    ///
    /// 排序与 LLM 渠道均衡同构：渠道优先级 → 模型优先级 → 双方权重之积 → 声明顺序。
    /// 渠道停用、或模型引用的渠道不存在时，该候选直接剔除。
    /// 调用方逐个尝试即可：前一个缺凭据就落到下一个，天然形成回退链。
    #[must_use]
    pub fn ranked_models(&self, role: &str) -> Vec<(&VoiceModelConfig, &VoiceChannelConfig)> {
        let mut candidates: Vec<(&VoiceModelConfig, &VoiceChannelConfig)> = self
            .models
            .iter()
            .filter(|model| model.role == role)
            .filter_map(|model| {
                self.channels
                    .iter()
                    .find(|channel| channel.name == model.channel && channel.enabled)
                    .map(|channel| (model, channel))
            })
            .collect();
        candidates.sort_by(|left, right| {
            right
                .1
                .priority
                .cmp(&left.1.priority)
                .then_with(|| right.0.priority.cmp(&left.0.priority))
                .then_with(|| candidate_weight(right).cmp(&candidate_weight(left)))
        });
        candidates
    }

    /// 校验语音段安全不变量。
    ///
    /// # Errors
    ///
    /// 渠道/模型名称缺失或重复、协议或链路非法、角色/轮次检测非法、音色缺失、
    /// 语速越界、渠道引用不存在时报错。
    pub fn validate(&self) -> AxonResult<()> {
        let mut channel_names = BTreeSet::new();
        for channel in &self.channels {
            if channel.name.trim().is_empty() {
                return Err(AxonError::config_invalid("voice.channels[].name 不能为空"));
            }
            if !channel_names.insert(channel.name.as_str()) {
                return Err(AxonError::config_invalid(format!(
                    "voice.channels[].name 重复：{}",
                    channel.name
                )));
            }
            if !voice_protocol_supported(channel.protocol.trim()) {
                return Err(AxonError::config_invalid(format!(
                    "voice.channels[{}].protocol 不受支持：{}",
                    channel.name, channel.protocol
                )));
            }
            if !matches!(
                channel.wire_transport.as_str(),
                PROVIDER_WIRE_TRANSPORT_HTTP | PROVIDER_WIRE_TRANSPORT_WEBSOCKET
            ) {
                return Err(AxonError::config_invalid(format!(
                    "voice.channels[{}].wire_transport 只能是 http 或 websocket",
                    channel.name
                )));
            }
            if let Some(websocket_url) = channel.websocket_url.as_deref()
                && !websocket_url.trim().is_empty()
                && !voice_url_allowed(websocket_url.trim())
            {
                return Err(AxonError::config_invalid(format!(
                    "voice.channels[{}].websocket_url 必须为 ws、wss、http 或 https URL",
                    channel.name
                )));
            }
        }

        let mut model_names = BTreeSet::new();
        for model in &self.models {
            if model.name.trim().is_empty() {
                return Err(AxonError::config_invalid("voice.models[].name 不能为空"));
            }
            if !model_names.insert(model.name.as_str()) {
                return Err(AxonError::config_invalid(format!(
                    "voice.models[].name 重复：{}",
                    model.name
                )));
            }
            if !channel_names.contains(model.channel.as_str()) {
                return Err(AxonError::config_invalid(format!(
                    "voice.models[{}].channel 未引用已配置渠道：{}",
                    model.name, model.channel
                )));
            }
            if !matches!(model.role.as_str(), VOICE_ROLE_ASR | VOICE_ROLE_TTS) {
                return Err(AxonError::config_invalid(format!(
                    "voice.models[{}].role 只能是 asr 或 tts",
                    model.name
                )));
            }
            if model.role == VOICE_ROLE_TTS && model.voice.trim().is_empty() {
                return Err(AxonError::config_invalid(format!(
                    "voice.models[{}].role 为 tts 时 voice 必填",
                    model.name
                )));
            }
            if !(VOICE_SPEECH_RATE_MIN..=VOICE_SPEECH_RATE_MAX).contains(&model.speech_rate) {
                return Err(AxonError::config_invalid(format!(
                    "voice.models[{}].speech_rate 超出 -50..=100",
                    model.name
                )));
            }
        }
        Ok(())
    }

    /// 原子新增或更新一个语音渠道及其名下模型清单。
    ///
    /// 任一字段不合法时原配置保持不变；渠道改名时自动同步模型归属并保留既有 `api_key`，
    /// 同名模型就地替换以保持声明顺序，不改动其他渠道的条目。
    ///
    /// # Errors
    ///
    /// 渠道名或模型名缺失/重复、参数非法或校验不通过时返回配置错误。
    pub fn upsert_channel_profile(
        &mut self,
        mut channel: VoiceChannelConfig,
        models: Vec<VoiceModelConfig>,
        original_name: Option<&str>,
    ) -> AxonResult<()> {
        let mut candidate = self.clone();
        channel.name = channel.name.trim().to_owned();
        if channel.name.is_empty() {
            return Err(AxonError::config_invalid("语音渠道名称不能为空"));
        }
        let final_name = channel.name.clone();
        let previous_name = original_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let target = previous_name.clone().unwrap_or_else(|| final_name.clone());

        match candidate
            .channels
            .iter()
            .position(|existing| existing.name == target)
        {
            Some(index) => {
                if candidate
                    .channels
                    .iter()
                    .enumerate()
                    .any(|(other, item)| other != index && item.name == final_name)
                {
                    return Err(AxonError::config_invalid(format!(
                        "语音渠道名称重复：{final_name}"
                    )));
                }
                if channel.api_key.is_none() {
                    channel.api_key = candidate.channels[index].api_key.clone();
                }
                candidate.channels[index] = channel;
            }
            None => {
                if candidate
                    .channels
                    .iter()
                    .any(|existing| existing.name == final_name)
                {
                    return Err(AxonError::config_invalid(format!(
                        "语音渠道名称重复：{final_name}"
                    )));
                }
                candidate.channels.push(channel);
            }
        }

        if let Some(previous) = previous_name.as_deref()
            && previous != final_name
        {
            for model in &mut candidate.models {
                if model.channel == previous {
                    model.channel = final_name.clone();
                }
            }
        }

        let mut incoming: Vec<VoiceModelConfig> = Vec::with_capacity(models.len());
        let mut seen_incoming = BTreeSet::new();
        for mut model in models {
            model.name = model.name.trim().to_owned();
            model.id = model.id.trim().to_owned();
            model.voice = model.voice.trim().to_owned();
            model.channel = final_name.clone();
            if model.name.is_empty() {
                return Err(AxonError::config_invalid("语音模型名称不能为空"));
            }
            if !seen_incoming.insert(model.name.clone()) {
                return Err(AxonError::config_invalid(format!(
                    "同一渠道下语音模型名称重复：{}",
                    model.name
                )));
            }
            incoming.push(model);
        }

        // 就地按名称替换本渠道旧模型以保住声明顺序，其余渠道模型保持原位。
        let mut reused = vec![false; incoming.len()];
        let mut merged = Vec::with_capacity(candidate.models.len() + incoming.len());
        for existing in candidate.models {
            if existing.channel != final_name {
                merged.push(existing);
                continue;
            }
            if let Some(position) = incoming
                .iter()
                .enumerate()
                .position(|(at, model)| !reused[at] && model.name == existing.name)
            {
                reused[position] = true;
                merged.push(incoming[position].clone());
            }
        }
        for (position, model) in incoming.into_iter().enumerate() {
            if !reused[position] {
                merged.push(model);
            }
        }
        candidate.models = merged;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }

    /// 原子移除指定语音渠道及其名下全部模型。
    ///
    /// # Errors
    ///
    /// 渠道不存在时返回配置错误。
    pub fn remove_channel_profile(&mut self, name: &str) -> AxonResult<usize> {
        let trimmed = name.trim();
        let before_channels = self.channels.len();
        self.channels.retain(|channel| channel.name != trimmed);
        if self.channels.len() == before_channels {
            return Err(AxonError::config_invalid(format!(
                "语音渠道不存在：{trimmed}"
            )));
        }
        let before_models = self.models.len();
        self.models.retain(|model| model.channel != trimmed);
        Ok(before_models - self.models.len())
    }

    /// 原子移除单条语音模型。
    ///
    /// # Errors
    ///
    /// 模型不存在时返回配置错误。
    pub fn remove_model(&mut self, name: &str) -> AxonResult<()> {
        let trimmed = name.trim();
        let before = self.models.len();
        self.models.retain(|model| model.name != trimmed);
        if self.models.len() == before {
            return Err(AxonError::config_invalid(format!(
                "语音模型不存在：{trimmed}"
            )));
        }
        Ok(())
    }
}

/// 供 `validators::validate_config` 调用的语音段校验入口。
pub(crate) fn validate_voice(voice: &VoiceConfig) -> AxonResult<()> {
    if voice.models.is_empty() && voice.channels.is_empty() {
        return Ok(());
    }
    voice.validate()
}

/// 将语音配置领域错误提取为面向界面的中文说明，避免调用方直接依赖 `axon-domain`。
#[must_use]
pub fn describe_voice_error(error: &AxonError) -> String {
    match error {
        AxonError::Config(axon_domain::ConfigError::InvalidConfiguration(message))
        | AxonError::Config(axon_domain::ConfigError::ParseError(message))
        | AxonError::Config(axon_domain::ConfigError::ConfigFileNotFound(message)) => {
            message.clone()
        }
        AxonError::Config(axon_domain::ConfigError::MissingRequired(field)) => {
            format!("缺少必填项：{field}")
        }
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
#[path = "voice_tests.rs"]
mod tests;

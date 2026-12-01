//! Provider 运行时能力位与关闭思考的线上写法声明。

use serde::{Deserialize, Serialize};

use crate::{PROVIDER_PROTOCOL_ANTHROPIC, PROVIDER_PROTOCOL_OPENAI};

/// 关闭思考时向 Provider 下发的线上写法。
///
/// 各家的关闭语义不在同一维度上：OpenAI 系用 effort 档位表达，DeepSeek 与火山方舟在
/// Chat Completions 与 Anthropic 端点上要求显式下发 `thinking` 开关。该声明只描述
/// 「本供应商怎么表达关闭思考」，不改变档位值域。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingOffWire {
    /// 按协议默认：OpenAI 协议下发 `none`，Anthropic 协议不下发思考参数。
    #[default]
    ProtocolDefault,
    /// 供应商用 `thinking` 开关表达关闭：Chat Completions 与 Anthropic 端点下发
    /// `thinking.type=disabled`，OpenAI Responses 端点按方舟口径下发 `reasoning.effort=minimal`。
    ThinkingType,
}

impl ThinkingOffWire {
    /// 配置、CLI 与桌面端共用的取值并集；顺序即选择菜单的顺序。
    pub const VALUES: &'static [&'static str] = &["protocol_default", "thinking_type"];

    /// 解析取值；未知取值返回 `None`。
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        match code.trim() {
            "protocol_default" => Some(Self::ProtocolDefault),
            "thinking_type" => Some(Self::ThinkingType),
            _ => None,
        }
    }

    /// 稳定取值，用于写回 TOML 与 CLI 参数。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProtocolDefault => "protocol_default",
            Self::ThinkingType => "thinking_type",
        }
    }

    /// 终端（CLI 参数说明与 setup TUI 页）使用的中文名。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ProtocolDefault => "按协议默认",
            Self::ThinkingType => "下发 thinking 关闭字段",
        }
    }
}

/// Provider 请求历史与缓存能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    /// 是否支持 provider prompt cache。
    pub supports_prompt_cache: bool,
    /// 是否支持显式 cache breakpoint。
    pub supports_explicit_cache_breakpoint: bool,
    /// 是否支持服务端会话状态引用。
    pub supports_server_conversation_state: bool,
    /// 是否要求每条历史 assistant 消息回传 `reasoning_content`。
    pub requires_reasoning_content_on_assistant_messages: bool,
    /// 关闭思考时下发的线上写法（由模型级声明投影而来）。
    pub thinking_off_wire: ThinkingOffWire,
}

impl ProviderCapabilities {
    /// 根据 provider wire 协议声明默认能力。
    #[must_use]
    pub fn for_protocol(protocol: &str) -> Self {
        match protocol {
            PROVIDER_PROTOCOL_OPENAI => Self {
                supports_prompt_cache: true,
                supports_explicit_cache_breakpoint: false,
                supports_server_conversation_state: true,
                requires_reasoning_content_on_assistant_messages: false,
                thinking_off_wire: ThinkingOffWire::ProtocolDefault,
            },
            PROVIDER_PROTOCOL_ANTHROPIC => Self {
                supports_prompt_cache: true,
                supports_explicit_cache_breakpoint: true,
                supports_server_conversation_state: false,
                requires_reasoning_content_on_assistant_messages: false,
                thinking_off_wire: ThinkingOffWire::ProtocolDefault,
            },
            _ => Self::stateless(),
        }
    }

    /// 无 provider 状态和缓存时的能力集合。
    #[must_use]
    pub const fn stateless() -> Self {
        Self {
            supports_prompt_cache: false,
            supports_explicit_cache_breakpoint: false,
            supports_server_conversation_state: false,
            requires_reasoning_content_on_assistant_messages: false,
            thinking_off_wire: ThinkingOffWire::ProtocolDefault,
        }
    }

    /// 应用模型级兼容声明：模型要求回传推理正文时打开对应能力位。
    #[must_use]
    pub fn with_model_reasoning_content_passback(mut self, required: bool) -> Self {
        self.requires_reasoning_content_on_assistant_messages = required;
        self
    }

    /// 应用模型声明的关闭思考写法。
    #[must_use]
    pub fn with_thinking_off_wire(mut self, wire: ThinkingOffWire) -> Self {
        self.thinking_off_wire = wire;
        self
    }
}

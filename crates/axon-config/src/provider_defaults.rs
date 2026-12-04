//! Provider 调用契约的协议族内置默认值。
//!
//! 这里只放「用户不需要配置」的那部分：等待上限、单请求字节上限、上下文预算预留与
//! 单个工具结果的 inline 字符预算。取值按 wire 协议族分档，未知协议一律回落到最保守
//! 的一档，避免新协议在未显式声明时拿到宽松上界。

/// OpenAI 兼容协议的单个请求体字节上限。
pub const OPENAI_MAX_REQUEST_BYTES: u64 = 4 * 1024 * 1024;
/// Anthropic Messages 与 OpenAI Responses 的单个请求体字节上限。
pub const LARGE_MAX_REQUEST_BYTES: u64 = 8 * 1024 * 1024;

/// OpenAI 兼容协议的首字节等待上限（毫秒）。
pub const OPENAI_TTFT_DEADLINE_MS: u64 = 90_000;
/// Anthropic Messages 的首字节等待上限（毫秒）。
pub const ANTHROPIC_TTFT_DEADLINE_MS: u64 = 120_000;
/// 未知协议的保守首字节等待上限（毫秒）。
pub const CONSERVATIVE_TTFT_DEADLINE_MS: u64 = 60_000;

/// OpenAI 兼容协议的响应流内空闲上限（毫秒）。
pub const OPENAI_STREAM_IDLE_DEADLINE_MS: u64 = 120_000;
/// Anthropic Messages 的响应流内空闲上限（毫秒）。
pub const ANTHROPIC_STREAM_IDLE_DEADLINE_MS: u64 = 180_000;
/// 未知协议的保守响应流内空闲上限（毫秒）。
pub const CONSERVATIVE_STREAM_IDLE_DEADLINE_MS: u64 = 90_000;

/// 常规协议的请求体上传上限（毫秒）。
pub const DEFAULT_UPLOAD_DEADLINE_MS: u64 = 60_000;
/// 未知协议的保守请求体上传上限（毫秒）。
pub const CONSERVATIVE_UPLOAD_DEADLINE_MS: u64 = 30_000;

/// 上下文预算预留（tokens）：用于把「模型最大输出」从可用输入里扣掉。
pub const DEFAULT_CONTEXT_HEADROOM_TOKENS: u64 = 65_536;

/// 单个工具结果进入上下文时的字符预算。
pub const DEFAULT_MAX_INLINE_CHARS: usize = 32_768;

/// 一组 provider 调用的内置默认契约。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCallDefaults {
    /// 从发出请求到收到首个流式分片的上限。
    pub ttft_deadline_ms: u64,
    /// 响应流建立后，相邻两次分片之间的空闲上限。
    pub stream_idle_deadline_ms: u64,
    /// 请求体上传完成的上限。
    pub upload_deadline_ms: u64,
    /// 单次请求体的字节上限。
    pub max_request_bytes: u64,
    /// 上下文预算预留的 tokens。
    pub headroom_tokens: u64,
    /// 单个工具结果进入上下文的字符预算。
    pub max_inline_chars: usize,
}

impl ProviderCallDefaults {
    /// 按 provider wire 协议声明默认调用契约。
    ///
    /// 未知协议回落到 [`Self::conservative`]，不沿用 OpenAI 的宽松上界。
    #[must_use]
    pub fn for_protocol(protocol: &str) -> Self {
        match protocol {
            crate::PROVIDER_PROTOCOL_OPENAI | crate::PROVIDER_PROTOCOL_OPENAI_CHAT => Self {
                ttft_deadline_ms: OPENAI_TTFT_DEADLINE_MS,
                stream_idle_deadline_ms: OPENAI_STREAM_IDLE_DEADLINE_MS,
                upload_deadline_ms: DEFAULT_UPLOAD_DEADLINE_MS,
                max_request_bytes: OPENAI_MAX_REQUEST_BYTES,
                ..Self::conservative()
            },
            crate::PROVIDER_PROTOCOL_ANTHROPIC => Self {
                ttft_deadline_ms: ANTHROPIC_TTFT_DEADLINE_MS,
                stream_idle_deadline_ms: ANTHROPIC_STREAM_IDLE_DEADLINE_MS,
                upload_deadline_ms: DEFAULT_UPLOAD_DEADLINE_MS,
                max_request_bytes: LARGE_MAX_REQUEST_BYTES,
                ..Self::conservative()
            },
            _ => Self::conservative(),
        }
    }

    /// 未知协议与本地内网调用的保守默认值。
    #[must_use]
    pub const fn conservative() -> Self {
        Self {
            ttft_deadline_ms: CONSERVATIVE_TTFT_DEADLINE_MS,
            stream_idle_deadline_ms: CONSERVATIVE_STREAM_IDLE_DEADLINE_MS,
            upload_deadline_ms: CONSERVATIVE_UPLOAD_DEADLINE_MS,
            max_request_bytes: OPENAI_MAX_REQUEST_BYTES,
            headroom_tokens: DEFAULT_CONTEXT_HEADROOM_TOKENS,
            max_inline_chars: DEFAULT_MAX_INLINE_CHARS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_protocols_share_the_chat_contract() {
        let chat = ProviderCallDefaults::for_protocol(crate::PROVIDER_PROTOCOL_OPENAI_CHAT);
        let responses = ProviderCallDefaults::for_protocol(crate::PROVIDER_PROTOCOL_OPENAI);
        assert_eq!(chat, responses);
        assert_eq!(chat.ttft_deadline_ms, OPENAI_TTFT_DEADLINE_MS);
        assert_eq!(chat.max_request_bytes, OPENAI_MAX_REQUEST_BYTES);
    }

    #[test]
    fn anthropic_gets_a_larger_byte_ceiling() {
        let anthropic = ProviderCallDefaults::for_protocol(crate::PROVIDER_PROTOCOL_ANTHROPIC);
        assert_eq!(anthropic.max_request_bytes, LARGE_MAX_REQUEST_BYTES);
        assert!(anthropic.max_request_bytes > OPENAI_MAX_REQUEST_BYTES);
    }

    #[test]
    fn unknown_protocol_falls_back_to_the_conservative_contract() {
        let unknown = ProviderCallDefaults::for_protocol("no-such-protocol");
        assert_eq!(unknown, ProviderCallDefaults::conservative());
        // 保守档必须比 OpenAI 档更严：首字节更短、空闲更短。
        let openai = ProviderCallDefaults::for_protocol(crate::PROVIDER_PROTOCOL_OPENAI_CHAT);
        assert!(unknown.ttft_deadline_ms < openai.ttft_deadline_ms);
        assert!(unknown.stream_idle_deadline_ms < openai.stream_idle_deadline_ms);
    }

    #[test]
    fn headroom_and_inline_budget_are_shared_across_protocols() {
        let openai = ProviderCallDefaults::for_protocol(crate::PROVIDER_PROTOCOL_OPENAI_CHAT);
        let anthropic = ProviderCallDefaults::for_protocol(crate::PROVIDER_PROTOCOL_ANTHROPIC);
        assert_eq!(openai.headroom_tokens, DEFAULT_CONTEXT_HEADROOM_TOKENS);
        assert_eq!(anthropic.headroom_tokens, DEFAULT_CONTEXT_HEADROOM_TOKENS);
        assert_eq!(openai.max_inline_chars, DEFAULT_MAX_INLINE_CHARS);
    }
}

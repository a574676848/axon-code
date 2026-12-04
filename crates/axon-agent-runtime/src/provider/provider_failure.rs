//! Provider 失败的统一分类与稳定错误码。
//!
//! 本模块是「按错误码决策」的唯一事实源：重试路由、熔断与审计文案都只看
//! [`ProviderFailureCode`]，不再解析 Provider 原文来决定要不要重试。
//!
//! [`ProviderStreamingTransportFailureKind`] 保留为对外兼容投影（CLI 与既有运行态字段
//! 仍在使用），它由错误码单向推导，本身不参与任何重试判断。

use super::ProviderStreamingTransportFailureKind;

/// 归因证据最多保留的字符数。
///
/// Provider 原文可能是数 MB 的请求回显，证据只需要能判读的头部，避免失败对象再复制一份大字符串。
const PROVIDER_FAILURE_EVIDENCE_MAX_CHARS: usize = 512;

/// 阶段化超时证据里阶段名的前缀。
const PROVIDER_FAILURE_PHASE_EVIDENCE_PREFIX: &str = "阶段=";

/// Provider 失败的稳定内部错误码。
///
/// 每个错误码同时决定「能不能在同渠道重试」与「对外投影成哪个兼容失败类别」，
/// 因此新增失败形态必须在这里落一个码，而不是靠额外解析 Provider 原文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderFailureCode {
    /// 输入超过模型上下文窗口。
    ContextWindowExceeded,
    /// 请求体本身过大或整体被判无效（真实报文：`code=400001 The request is invalid`）。
    RequestTooLarge,
    /// 阶段化 deadline 到期，或 Provider 自己宣告请求超时。
    Timeout,
    /// 连接建立、读写失败等底层传输问题。
    Transport,
    /// Provider 限流。
    RateLimited,
    /// 鉴权或配额不可用。
    Auth,
    /// Provider 协议事件或响应不符合合同。
    Protocol,
    /// 用户或上层主动取消。
    Cancelled,
    /// 当前 provider 不支持所选 transport。
    Capability,
    /// Provider 5xx 或过载。
    Upstream,
    /// Provider 明确返回 incomplete，或流在完成标记前结束。
    Incomplete,
    /// 请求参数不合法，但并非体积问题。
    RequestInvalid,
    /// 无法进一步归类；按 fail closed 处理，绝不盲目重试。
    Unclassified,
}

impl ProviderFailureCode {
    /// 返回稳定的错误码字面量，用于日志、审计与运行态投影。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContextWindowExceeded => "context_window_exceeded",
            Self::RequestTooLarge => "request_too_large",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::RateLimited => "rate_limited",
            Self::Auth => "auth",
            Self::Protocol => "protocol",
            Self::Cancelled => "cancelled",
            Self::Capability => "capability",
            Self::Upstream => "upstream",
            Self::Incomplete => "incomplete",
            Self::RequestInvalid => "request_invalid",
            Self::Unclassified => "unclassified",
        }
    }

    /// 是否允许在同一个 provider 渠道内重试。
    ///
    /// 未归因（[`Self::Unclassified`]）在旧体系里属于可重试集合，正是「拿同样的大请求
    /// 盲重试」的来源；现在一律 fail closed。
    #[must_use]
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Transport | Self::RateLimited | Self::Upstream | Self::Incomplete
        )
    }

    /// 投影为对外的兼容失败类别。
    pub(super) const fn legacy_kind(self) -> ProviderStreamingTransportFailureKind {
        match self {
            Self::ContextWindowExceeded => ProviderStreamingTransportFailureKind::ContextOverflow,
            Self::RequestTooLarge | Self::RequestInvalid => {
                ProviderStreamingTransportFailureKind::Request
            }
            Self::Timeout => ProviderStreamingTransportFailureKind::Timeout,
            Self::Transport => ProviderStreamingTransportFailureKind::Connection,
            Self::RateLimited => ProviderStreamingTransportFailureKind::RateLimited,
            Self::Auth => ProviderStreamingTransportFailureKind::Authentication,
            Self::Protocol => ProviderStreamingTransportFailureKind::Protocol,
            Self::Cancelled => ProviderStreamingTransportFailureKind::Cancelled,
            Self::Capability => ProviderStreamingTransportFailureKind::Capability,
            Self::Upstream => ProviderStreamingTransportFailureKind::Upstream,
            Self::Incomplete => ProviderStreamingTransportFailureKind::Incomplete,
            Self::Unclassified => ProviderStreamingTransportFailureKind::Unknown,
        }
    }

    /// 由外部显式指派的兼容类别反推错误码。
    pub(super) const fn from_legacy_kind(
        kind: ProviderStreamingTransportFailureKind,
    ) -> ProviderFailureCode {
        match kind {
            ProviderStreamingTransportFailureKind::Cancelled => Self::Cancelled,
            ProviderStreamingTransportFailureKind::Capability => Self::Capability,
            ProviderStreamingTransportFailureKind::Connection => Self::Transport,
            ProviderStreamingTransportFailureKind::Timeout => Self::Timeout,
            ProviderStreamingTransportFailureKind::RateLimited => Self::RateLimited,
            ProviderStreamingTransportFailureKind::Upstream => Self::Upstream,
            ProviderStreamingTransportFailureKind::Incomplete => Self::Incomplete,
            ProviderStreamingTransportFailureKind::Authentication => Self::Auth,
            ProviderStreamingTransportFailureKind::Request => Self::RequestInvalid,
            ProviderStreamingTransportFailureKind::ContextOverflow => Self::ContextWindowExceeded,
            ProviderStreamingTransportFailureKind::Protocol => Self::Protocol,
            ProviderStreamingTransportFailureKind::Unknown => Self::Unclassified,
        }
    }
}

/// 一次 Provider 失败的结构化归因。
///
/// `retryable` 只在构造时由 [`ProviderFailureCode::is_retryable`] 派生，保证「码决定重试」
/// 只有一个事实源；调用方不得按 Provider 原文改写它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderFailure {
    /// 稳定错误码。
    pub code: ProviderFailureCode,
    /// 是否允许在同渠道重试。
    pub retryable: bool,
    /// 归因证据：阶段名、上游原文头部等，供审计与文案使用。
    pub evidence: String,
}

impl ProviderFailure {
    /// 按错误码创建失败归因。
    #[must_use]
    pub fn new(code: ProviderFailureCode, evidence: impl Into<String>) -> Self {
        Self {
            code,
            retryable: code.is_retryable(),
            evidence: bounded_evidence(evidence.into()),
        }
    }

    /// 是否允许在同渠道重试。
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        self.retryable
    }

    /// 返回稳定错误码字面量。
    #[must_use]
    pub const fn code_label(&self) -> &'static str {
        self.code.as_str()
    }
}

/// 给阶段化 deadline 到期构造归因：码恒为 `Timeout`，证据里带阶段名与上限。
pub(super) fn phase_timeout_failure(phase_label: &str, budget_ms: u64) -> ProviderFailure {
    ProviderFailure::new(
        ProviderFailureCode::Timeout,
        format!("{PROVIDER_FAILURE_PHASE_EVIDENCE_PREFIX}{phase_label}；上限={budget_ms}ms"),
    )
}

/// 按 HTTP 状态与 Provider 原文给出稳定失败码。
///
/// 先看原文再看状态：Provider 普遍把上下文窗口溢出与请求过大包在 400 里，
/// 只按状态会全部塌缩成 `RequestInvalid`，失去可执行的归因。
pub(super) fn classify_provider_failure(
    http_status: Option<u16>,
    message: &str,
) -> ProviderFailure {
    let normalized = message.to_lowercase();
    ProviderFailure::new(provider_failure_code(http_status, &normalized), message)
}

fn provider_failure_code(
    http_status: Option<u16>,
    normalized_message: &str,
) -> ProviderFailureCode {
    if is_context_overflow_message(normalized_message) {
        return ProviderFailureCode::ContextWindowExceeded;
    }
    if is_request_too_large_message(normalized_message) {
        return ProviderFailureCode::RequestTooLarge;
    }
    if is_request_invalid_message(normalized_message) {
        return ProviderFailureCode::RequestInvalid;
    }
    if let Some(code) = code_for_http_status(http_status) {
        return code;
    }
    code_for_markers(normalized_message)
}

fn code_for_http_status(http_status: Option<u16>) -> Option<ProviderFailureCode> {
    match http_status? {
        426 => Some(ProviderFailureCode::Capability),
        408 => Some(ProviderFailureCode::Timeout),
        429 => Some(ProviderFailureCode::RateLimited),
        401 | 403 => Some(ProviderFailureCode::Auth),
        status if status >= 500 => Some(ProviderFailureCode::Upstream),
        status if (400..500).contains(&status) => Some(ProviderFailureCode::RequestInvalid),
        _ => None,
    }
}

fn code_for_markers(normalized_message: &str) -> ProviderFailureCode {
    if contains_any(normalized_message, PROVIDER_CANCELLED_MARKERS) {
        ProviderFailureCode::Cancelled
    } else if contains_any(normalized_message, PROVIDER_CAPABILITY_MARKERS) {
        ProviderFailureCode::Capability
    } else if contains_any(normalized_message, PROVIDER_TIMEOUT_MARKERS) {
        ProviderFailureCode::Timeout
    } else if contains_any(normalized_message, PROVIDER_INCOMPLETE_MARKERS) {
        ProviderFailureCode::Incomplete
    } else if contains_any(normalized_message, UPSTREAM_STREAM_ABORTED_MARKERS) {
        // 中继/网关自己宣告「无法继续转发上游流」：上游链路已断，与渠道能力无关。
        ProviderFailureCode::Upstream
    } else if contains_any(normalized_message, PROVIDER_TRANSPORT_MARKERS) {
        ProviderFailureCode::Transport
    } else if contains_any(normalized_message, PROVIDER_PROTOCOL_MARKERS) {
        ProviderFailureCode::Protocol
    } else {
        ProviderFailureCode::Unclassified
    }
}

fn contains_any(normalized_message: &str, markers: &[&str]) -> bool {
    markers
        .iter()
        .any(|marker| normalized_message.contains(marker))
}

/// 事实报文里 `400001` 这类数字错误码不能按子串直接匹配：
/// `1400001 tokens` 里同样含有 `400001`。这里要求两侧都不是数字。
fn contains_error_code(normalized_message: &str, code: &str) -> bool {
    let mut from = 0;
    while let Some(index) = normalized_message[from..].find(code) {
        let start = from + index;
        let end = start + code.len();
        let before_is_digit = normalized_message[..start]
            .chars()
            .next_back()
            .is_some_and(|value| value.is_ascii_digit());
        let after_is_digit = normalized_message[end..]
            .chars()
            .next()
            .is_some_and(|value| value.is_ascii_digit());
        if !before_is_digit && !after_is_digit {
            return true;
        }
        from = end;
    }
    false
}

fn bounded_evidence(evidence: String) -> String {
    if evidence.chars().count() <= PROVIDER_FAILURE_EVIDENCE_MAX_CHARS {
        return evidence;
    }
    let bounded = evidence
        .chars()
        .take(PROVIDER_FAILURE_EVIDENCE_MAX_CHARS)
        .collect::<String>();
    format!("{bounded}…（已截断）")
}

/// 判断 Provider 错误是否明确表示输入超过上下文窗口。
#[must_use]
pub(super) fn is_context_overflow_message(message: &str) -> bool {
    let normalized = message.to_lowercase();
    contains_any(&normalized, PROVIDER_CONTEXT_OVERFLOW_MARKERS)
}

fn is_request_too_large_message(normalized_message: &str) -> bool {
    contains_any(normalized_message, PROVIDER_REQUEST_TOO_LARGE_MARKERS)
        || contains_error_code(normalized_message, PROVIDER_REQUEST_TOO_LARGE_ERROR_CODE)
}

fn is_request_invalid_message(normalized_message: &str) -> bool {
    contains_any(normalized_message, PROVIDER_REQUEST_INVALID_MARKERS)
}

/// 上下文窗口溢出标记。
const PROVIDER_CONTEXT_OVERFLOW_MARKERS: &[&str] = &[
    "context_length_exceeded",
    "maximum context length",
    "context length",
    "context window",
    "input token count exceeds",
    "too many tokens",
    "prompt is too long",
    "input is too long",
];

/// 真实报文里「整个请求被判无效/过大」的错误码：`code=400001 The request is invalid`。
const PROVIDER_REQUEST_TOO_LARGE_ERROR_CODE: &str = "400001";

/// 请求过大 / 整体无效的原文标记（小写匹配）。
const PROVIDER_REQUEST_TOO_LARGE_MARKERS: &[&str] = &[
    "the request is invalid",
    "request too large",
    "request_too_large",
    "payload too large",
    "request entity too large",
    "content too large",
];

/// 请求参数不合法但不是体积问题的原文标记（小写匹配）。
const PROVIDER_REQUEST_INVALID_MARKERS: &[&str] = &["emptyinput", "empty input"];

/// 取消标记（小写匹配）。
const PROVIDER_CANCELLED_MARKERS: &[&str] = &["已取消", "cancelled", "canceled"];

/// transport 能力不支持标记（小写匹配）。
const PROVIDER_CAPABILITY_MARKERS: &[&str] = &["426", "upgrade required", "not supported"];

/// 超时标记（小写匹配）。
const PROVIDER_TIMEOUT_MARKERS: &[&str] = &["timeout", "timed out"];

/// 流不完整标记（小写匹配）。
const PROVIDER_INCOMPLETE_MARKERS: &[&str] = &["incomplete", "缺少完成标记"];

/// 上游流转发中断标记（小写匹配）。
const UPSTREAM_STREAM_ABORTED_MARKERS: &[&str] = &[
    "forward upstream",
    "upstream stream",
    "upstream connection",
    "stream aborted",
    "无法转发上游",
];

/// 连接层标记（小写匹配）。
const PROVIDER_TRANSPORT_MARKERS: &[&str] = &["connection", "connect", "closed", "握手失败"];

/// 协议层标记（小写匹配）。
const PROVIDER_PROTOCOL_MARKERS: &[&str] = &[
    "protocol",
    "response.completed",
    "previous_response",
    "响应读取失败",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_real_provider_messages_classify_into_stable_codes() {
        // 真实报文一：中继用 400001 拒绝整个请求体，旧分类器落进 Unknown 于是盲重试。
        let request_too_large = classify_provider_failure(
            Some(400),
            r#"{"code":400001,"message":"The request is invalid"}"#,
        );
        assert_eq!(request_too_large.code, ProviderFailureCode::RequestTooLarge);
        assert!(!request_too_large.is_retryable());
        // 同一报文换成「已归一化」的文本也必须命中。
        assert_eq!(
            classify_provider_failure(Some(400), "code=400001 The request is invalid").code,
            ProviderFailureCode::RequestTooLarge
        );

        // 真实报文二：上下文窗口溢出，Provider 包在 400 里。
        let context_overflow = classify_provider_failure(
            Some(400),
            r#"{"error":{"code":"context_length_exceeded","message":"This model's maximum context length is 128000 tokens."}}"#,
        );
        assert_eq!(
            context_overflow.code,
            ProviderFailureCode::ContextWindowExceeded
        );
        assert!(!context_overflow.is_retryable());

        // 真实报文三：限流，可重试。
        let rate_limited = classify_provider_failure(
            Some(429),
            r#"{"error":{"code":"rate_limit_exceeded","message":"Rate limit reached for requests per min"}}"#,
        );
        assert_eq!(rate_limited.code, ProviderFailureCode::RateLimited);
        assert!(rate_limited.is_retryable());

        // 真实报文四：鉴权失败，换渠道才有意义。
        let auth = classify_provider_failure(
            Some(401),
            r#"{"error":{"code":"invalid_api_key","message":"Incorrect API key provided"}}"#,
        );
        assert_eq!(auth.code, ProviderFailureCode::Auth);
        assert!(!auth.is_retryable());
    }

    #[test]
    fn unclassified_failures_fail_closed() {
        let failure = classify_provider_failure(Some(400), "provider 返回了一段谁也没见过的错误");

        assert_eq!(failure.code, ProviderFailureCode::RequestInvalid);
        assert!(!failure.is_retryable());
        // 既没有状态码也没有标记的本地错误仍按传输失败处理。
        let transport = classify_provider_failure(None, "provider 返回了一段谁也没见过的错误");
        assert_eq!(transport.code, ProviderFailureCode::Unclassified);
        assert!(!transport.is_retryable());
    }

    #[test]
    fn numeric_error_code_ignores_embedded_digits() {
        assert!(contains_error_code(
            "code=400001 the request is invalid",
            "400001"
        ));
        assert!(contains_error_code(r#"{"code":400001}"#, "400001"));
        assert!(!contains_error_code("maximum 1400001 tokens", "400001"));
        assert!(!contains_error_code("maximum 4000012 tokens", "400001"));
    }

    #[test]
    fn legacy_kind_projection_round_trips() {
        // 兼容类别是多对一的（请求过大与请求非法都投影成 Request），
        // 要求的是「投影再反推仍然落在同一个兼容类别」，不能反向丢失语义。
        for code in ALL_FAILURE_CODES {
            let kind = code.legacy_kind();
            let restored = ProviderFailureCode::from_legacy_kind(kind);
            assert_eq!(restored.legacy_kind(), kind, "码 {code:?} 的投影不闭环");
        }
    }

    #[test]
    fn retryability_follows_the_code_not_the_wording() {
        // 同一句原文配上不同错误码必须走出不同重试结论。
        let timeout = ProviderFailure::new(ProviderFailureCode::Timeout, "whatever");
        let not_an_error = ProviderFailure::new(ProviderFailureCode::RequestTooLarge, "timeout");
        assert!(timeout.is_retryable());
        assert!(!not_an_error.is_retryable());
    }

    #[test]
    fn phase_timeout_failure_carries_phase_and_budget() {
        let failure = phase_timeout_failure("ttft", 90_000);

        assert_eq!(failure.code, ProviderFailureCode::Timeout);
        assert!(failure.is_retryable());
        assert!(failure.evidence.contains("阶段=ttft"));
        assert!(failure.evidence.contains("90000ms"));
    }

    #[test]
    fn evidence_is_bounded_for_huge_provider_bodies() {
        let failure = classify_provider_failure(Some(503), &"x".repeat(4096));

        assert!(failure.evidence.starts_with(&"x".repeat(64)));
        assert!(failure.evidence.ends_with("（已截断）"));
        assert!(failure.evidence.chars().count() <= PROVIDER_FAILURE_EVIDENCE_MAX_CHARS + 8);
    }

    const ALL_FAILURE_CODES: &[ProviderFailureCode] = &[
        ProviderFailureCode::ContextWindowExceeded,
        ProviderFailureCode::RequestTooLarge,
        ProviderFailureCode::Timeout,
        ProviderFailureCode::Transport,
        ProviderFailureCode::RateLimited,
        ProviderFailureCode::Auth,
        ProviderFailureCode::Protocol,
        ProviderFailureCode::Cancelled,
        ProviderFailureCode::Capability,
        ProviderFailureCode::Upstream,
        ProviderFailureCode::Incomplete,
        ProviderFailureCode::RequestInvalid,
        ProviderFailureCode::Unclassified,
    ];
}

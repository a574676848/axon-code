//! 沿用 deepseek-harness（DSH）的内置默认值。
//!
//! 这些常量不是本仓库自行拍定，而是逐条对齐 DSH 的实现口径，取值来源写在各常量注释里。
//! 改造期内只允许照抄，不允许再引入本地自创的档位。

/// provider 流式读取的单次等待上限（毫秒）。
///
/// 对齐 DSH `packages/llm/llm-deepseek/src/defaults.ts` 的
/// `DEFAULT_STREAM_IDLE_TIMEOUT_MS = 300_000`。DSH 用同一个看门狗包住每一次
/// iterator 需求，因此这一段同时覆盖首字节之前与流内空闲，不再拆分出独立的
/// 首字节超时档位。
pub const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 300_000;

/// 自动压缩的触发比例。
///
/// 对齐 DSH `compaction-basic` 的 `thresholdRatio` 默认值 `0.8`。
pub const DEFAULT_COMPACTION_THRESHOLD_RATIO: f64 = 0.8;

/// 压缩预留的额外余量（tokens）。
///
/// 对齐 DSH `compaction-basic` 的 `headroomTokens` 默认值 `65536`。
pub const DEFAULT_COMPACTION_HEADROOM_TOKENS: u64 = 65_536;

/// 压缩后保留的最近历史比例（相对可用窗口）。
///
/// 对齐 DSH `compaction-basic` 的 `retainRatio` 默认值 `0.16`。
pub const DEFAULT_COMPACTION_RETAIN_RATIO: f64 = 0.16;

/// 压力触发后仍高于阈值时的额外压缩次数。
///
/// 对齐 DSH `compaction-basic` 的 `compactionRetries` 默认值 `1`。
pub const DEFAULT_COMPACTION_RETRIES: u32 = 1;

/// 上下文超出错误之后允许的恢复重试次数。
///
/// 对齐 DSH `compaction-basic` 的 `maxOverflowRetries` 默认值 `1`。
pub const DEFAULT_MAX_OVERFLOW_RETRIES: u32 = 1;

/// 工具结果触发裁剪的字符阈值。
///
/// 对齐 DSH `compaction-tool-result-pruner` 的 `thresholdChars` 默认值 `8192`。
pub const DEFAULT_TOOL_RESULT_PRUNE_THRESHOLD_CHARS: usize = 8_192;

/// 工具结果裁剪后保留的头部字符数。
///
/// 对齐 DSH `compaction-tool-result-pruner` 的 `headChars` 默认值 `4096`。
pub const DEFAULT_TOOL_RESULT_PRUNE_HEAD_CHARS: usize = 4_096;

/// 工具结果裁剪后保留的尾部字符数。
///
/// 对齐 DSH `compaction-tool-result-pruner` 的 `tailChars` 默认值 `1024`。
pub const DEFAULT_TOOL_RESULT_PRUNE_TAIL_CHARS: usize = 1_024;

/// 工具结果中段被裁剪时插入的标记文本。
///
/// 对齐 DSH `compaction-tool-result-pruner` 的 `PRUNE_MARKER`。
pub const TOOL_RESULT_PRUNE_MARKER: &str = "\n\n[... tool result middle pruned ...]\n\n";


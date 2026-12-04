//! 工具结果内联体积预算。
//!
//! 会话历史里的工具结果此前只清空空元数据，正文不设体积上限：一条 2 MB 的
//! 命令输出在之后每一轮都会原样重新进入请求。本模块把「单条工具结果能占多少
//! inline 字符」固定为与会话年龄无关的常量，超出部分写入内容归档，上下文只
//! 保留头/中/尾若干行、归档定位与一句读取提示。
//!
//! 两个入口共用同一套常量与纯函数：
//! - 入账：`ToolRegistry::materialize_output*` 生成 `ToolResult` 时裁剪；
//! - 历史投影：`agent_model_tool_history` 在发送 Provider 前再兜一层。
//!
//! 裁剪是纯函数：同一输入、同一预算必然得到逐字节一致的输出，因此会话重放与
//! prompt 缓存前缀不会因裁剪本身漂移。

use std::{io, path::Path};

use axon_domain::OutputRef;
use serde_json::{Map, Value};

use super::ContentArchiveRuntime;
use crate::AgentModelMessage;

/// 单条工具结果允许进入上下文的 inline 字符上限。
pub(crate) const TOOL_RESULT_MAX_INLINE_CHARS: usize = 32_768;
/// 头部保留行数。
pub(crate) const TOOL_RESULT_INLINE_HEAD_LINES: usize = 120;
/// 尾部保留行数。
pub(crate) const TOOL_RESULT_INLINE_TAIL_LINES: usize = 40;
/// 历史投影额外保留的中段样例行数；入账只保留头尾。
pub(crate) const TOOL_RESULT_INLINE_MIDDLE_LINES: usize = 24;
/// 归档读取提示。
pub(crate) const TOOL_RESULT_ARCHIVE_READ_HINT: &str = "可用 axon sessions output 读取全文";
/// 头部字符份额（百分比）。
const INLINE_HEAD_SHARE_PERCENT: usize = 60;
/// 中段字符份额（仅历史投影，百分比）。
const INLINE_MIDDLE_SHARE_PERCENT: usize = 20;
/// 中段与尾部之间的固定省略符。
const INLINE_MIDDLE_SEPARATOR: &str = "\n\n[...]\n\n";
/// JSON 载荷收缩摘要字符预算的最多尝试次数。
const INLINE_PAYLOAD_FIT_ATTEMPTS: usize = 8;
/// JSON 载荷收缩时优先保留的字段。
const INLINE_PAYLOAD_RETAINED_FIELDS: [&str; 9] = [
    "tool",
    "status",
    "error_type",
    "remote_trigger_allowed",
    "filesystem_write_performed",
    "session_id",
    "output_ref",
    "archive_read_hint",
    "inline_clip",
];

/// 内联预算参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ToolResultInlineBudget {
    /// inline 字符上限。
    max_inline_chars: usize,
    /// 头部保留行数。
    head_lines: usize,
    /// 中段保留行数。
    middle_lines: usize,
    /// 尾部保留行数。
    tail_lines: usize,
}

impl ToolResultInlineBudget {
    /// 入账预算：头 + 尾。
    #[must_use]
    pub(crate) const fn ingest() -> Self {
        Self {
            max_inline_chars: TOOL_RESULT_MAX_INLINE_CHARS,
            head_lines: TOOL_RESULT_INLINE_HEAD_LINES,
            middle_lines: 0,
            tail_lines: TOOL_RESULT_INLINE_TAIL_LINES,
        }
    }

    /// 历史投影预算：头 + 中段 + 尾。
    #[must_use]
    pub(crate) const fn history() -> Self {
        Self {
            max_inline_chars: TOOL_RESULT_MAX_INLINE_CHARS,
            head_lines: TOOL_RESULT_INLINE_HEAD_LINES,
            middle_lines: TOOL_RESULT_INLINE_MIDDLE_LINES,
            tail_lines: TOOL_RESULT_INLINE_TAIL_LINES,
        }
    }

    /// inline 字符上限。
    #[must_use]
    pub(crate) const fn max_inline_chars(self) -> usize {
        self.max_inline_chars
    }

    /// 判断正文是否超出预算。
    ///
    /// 字节数不超过预算时字符数必然也不超过，先做常数级短路。
    #[must_use]
    pub(crate) fn exceeds(self, text: &str) -> bool {
        text.len() > self.max_inline_chars && text.chars().count() > self.max_inline_chars
    }

    /// 按预算裁剪正文；未超预算时返回 `None`。
    #[must_use]
    pub(crate) fn clip(self, text: &str, locator: Option<&str>) -> Option<ToolResultInlineClip> {
        self.exceeds(text)
            .then(|| self.clip_required(text, locator))
    }

    /// 已知超预算时的裁剪入口。
    fn clip_required(self, text: &str, locator: Option<&str>) -> ToolResultInlineClip {
        self.clip_at(text, self.max_inline_chars, locator)
    }

    /// 把正文裁剪到 `cap` 字符以内，并给出省略计数。
    fn clip_at(self, text: &str, cap: usize, locator: Option<&str>) -> ToolResultInlineClip {
        let original_chars = text.chars().count();
        if original_chars <= cap {
            return ToolResultInlineClip {
                text: text.to_owned(),
                original_chars,
                retained_chars: original_chars,
                omitted_chars: 0,
            };
        }

        // 提示按最大可能省略量估算位数：真实省略量必然不大于原文长度，
        // 因此最终长度不会超过 cap。
        let reserve = Self::omission_notice(original_chars, locator);
        let reserve_chars = reserve.chars().count();
        if cap <= reserve_chars {
            let text = take_chars(&reserve, cap);
            return ToolResultInlineClip {
                original_chars,
                retained_chars: 0,
                omitted_chars: original_chars,
                text,
            };
        }

        let has_middle = self.middle_lines > 0;
        let fixed_chars = reserve_chars
            + if has_middle {
                INLINE_MIDDLE_SEPARATOR.chars().count()
            } else {
                0
            };
        let budget = cap - fixed_chars;
        let head_cap = budget * INLINE_HEAD_SHARE_PERCENT / 100;
        let middle_cap = if has_middle {
            budget * INLINE_MIDDLE_SHARE_PERCENT / 100
        } else {
            0
        };
        let tail_cap = budget - head_cap - middle_cap;

        let head = bounded_head(text, self.head_lines, head_cap);
        let middle = if has_middle {
            bounded_middle(text, self.middle_lines, middle_cap)
        } else {
            String::new()
        };
        let tail = bounded_tail(text, self.tail_lines, tail_cap);
        let retained_chars = head.chars().count() + middle.chars().count() + tail.chars().count();
        let omitted_chars = original_chars.saturating_sub(retained_chars);

        let mut output = String::new();
        output.push_str(&head);
        output.push_str(&Self::omission_notice(omitted_chars, locator));
        if !middle.is_empty() {
            output.push_str(&middle);
            output.push_str(INLINE_MIDDLE_SEPARATOR);
        }
        output.push_str(&tail);
        ToolResultInlineClip {
            text: output,
            original_chars,
            retained_chars,
            omitted_chars,
        }
    }

    /// 省略提示：说明略过多少字符、原文归档在哪，以及如何读回全文。
    fn omission_notice(omitted_chars: usize, locator: Option<&str>) -> String {
        match locator {
            Some(locator) => format!(
                "\n\n[... 已省略 {omitted_chars} 字符；归档定位 {locator}；\
                 {TOOL_RESULT_ARCHIVE_READ_HINT} ...]\n\n"
            ),
            None => format!("\n\n[... 已省略 {omitted_chars} 字符；该结果没有归档定位 ...]\n\n"),
        }
    }
}

/// 一次裁剪的产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolResultInlineClip {
    /// 进入上下文的正文。
    pub(crate) text: String,
    /// 原始字符数。
    pub(crate) original_chars: usize,
    /// 保留字符数。
    pub(crate) retained_chars: usize,
    /// 省略字符数。
    pub(crate) omitted_chars: usize,
}

/// 入账裁剪的产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolResultInlineIngest {
    /// 进入上下文的正文。
    pub(crate) summary: String,
    /// 全文归档引用；没有归档根时为 `None`。
    pub(crate) output_ref: Option<OutputRef>,
    /// 原始字符数。
    pub(crate) original_chars: usize,
}

/// 入账即裁剪：超出 inline 预算时归档全文，只保留头尾与归档定位。
///
/// 没有归档根时仍执行裁剪（单条结果的 inline 上界与会话年龄无关），但提示里
/// 不会给出并不存在的归档定位。
pub(crate) fn clip_tool_output_for_ingest(
    archive_root: Option<&Path>,
    stream: &str,
    source_trace: &str,
    text: &str,
) -> io::Result<Option<ToolResultInlineIngest>> {
    let budget = ToolResultInlineBudget::ingest();
    if !budget.exceeds(text) {
        return Ok(None);
    }
    let Some(archive_root) = archive_root else {
        let clip = budget.clip_required(text, None);
        return Ok(Some(ToolResultInlineIngest {
            summary: clip.text,
            output_ref: None,
            original_chars: clip.original_chars,
        }));
    };

    let archived = ContentArchiveRuntime::default().archive_text_with_preview(
        archive_root,
        stream,
        text,
        source_trace,
        "",
        true,
    )?;
    let mut output_ref = archived.output_ref.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "工具输出归档未生成 OutputRef")
    })?;
    let locator = archive_locator(archive_root, &output_ref);
    let clip = budget.clip_required(text, Some(&locator));
    // 归档预览与进入上下文的正文明细保持同一份，避免两套截断口径。
    output_ref.preview = clip.text.clone();
    Ok(Some(ToolResultInlineIngest {
        summary: clip.text,
        output_ref: Some(output_ref),
        original_chars: clip.original_chars,
    }))
}

/// 历史投影：判断工具结果是否超出 inline 预算。
#[must_use]
pub(crate) fn history_tool_result_requires_clip(message: &AgentModelMessage) -> bool {
    message
        .provider_metadata
        .as_ref()
        .and_then(|metadata| metadata.tool_result.as_ref())
        .is_some_and(|result| ToolResultInlineBudget::history().exceeds(&result.output))
}

/// 历史投影：把超预算工具结果裁剪为头/中/尾，只改进入上下文的副本。
///
/// 裁剪落 `inline_clip` 结构（可重放的 shadow 记录），并保留 `output_ref`，
/// 因此裁剪后的工具结果仍能经既有归档通道读回原文。返回是否发生裁剪。
pub(crate) fn clip_history_tool_result_inline(message: &mut AgentModelMessage) -> bool {
    let Some(result) = message
        .provider_metadata
        .as_mut()
        .and_then(|metadata| metadata.tool_result.as_mut())
    else {
        return false;
    };
    if !ToolResultInlineBudget::history().exceeds(&result.output) {
        return false;
    }
    result.output = clip_history_output(&result.output);
    true
}

/// 裁剪历史工具结果正文：结构化载荷保结构，纯文本走通用头/中/尾。
fn clip_history_output(output: &str) -> String {
    if let Some(clipped) = clip_json_tool_result(output) {
        return clipped;
    }
    ToolResultInlineBudget::history()
        .clip(output, None)
        .map_or_else(|| output.to_owned(), |clip| clip.text)
}

/// 结构化工具结果载荷：只裁剪 `summary`，保留 `output_ref` 与状态字段。
fn clip_json_tool_result(output: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(output).ok()?;
    let object = payload.as_object()?;
    let summary = object.get("summary")?.as_str()?;
    let locator = payload_archive_locator(object);
    let budget = ToolResultInlineBudget::history();
    let max_chars = budget.max_inline_chars();
    let mut compacted = false;
    let mut summary_cap = max_chars;
    for _ in 0..INLINE_PAYLOAD_FIT_ATTEMPTS {
        let rendered = render_inline_payload(
            object,
            summary,
            summary_cap.min(max_chars),
            locator.as_deref(),
            compacted,
        );
        let rendered_chars = rendered.chars().count();
        if rendered_chars <= max_chars {
            return Some(rendered);
        }
        if !compacted {
            compacted = true;
            continue;
        }
        let over = rendered_chars - max_chars;
        if summary_cap <= over {
            summary_cap = 0;
        } else {
            summary_cap -= over;
        }
    }
    // 最后兜底：摘要只留省略提示，必要字段必然落在预算内。
    let rendered = render_inline_payload(object, summary, 0, locator.as_deref(), true);
    (rendered.chars().count() <= max_chars).then_some(rendered)
}

/// 渲染一份带裁剪摘要的工具结果载荷。
fn render_inline_payload(
    object: &Map<String, Value>,
    summary: &str,
    summary_cap: usize,
    locator: Option<&str>,
    compact: bool,
) -> String {
    let budget = ToolResultInlineBudget::history();
    let clip = budget.clip_at(summary, summary_cap, locator);
    let mut rendered = if compact {
        let mut map = Map::new();
        for key in INLINE_PAYLOAD_RETAINED_FIELDS {
            if let Some(value) = object.get(key) {
                map.insert(key.to_owned(), value.clone());
            }
        }
        map
    } else {
        object.clone()
    };
    let mut output_ref = rendered.get("output_ref").cloned();
    if compact
        && let Some(value) = output_ref.as_mut()
        && let Some(ref_object) = value.as_object_mut()
    {
        // 预览与归档正文重复；紧口径下只保留可回读的远引，结构字段保持完整。
        ref_object.insert("preview".to_owned(), Value::String(String::new()));
    }
    if let Some(value) = output_ref {
        rendered.insert("output_ref".to_owned(), value);
    }
    rendered.insert("summary".to_owned(), Value::String(clip.text.clone()));
    rendered.insert("inline_clip".to_owned(), inline_clip_value(&clip, locator));
    Value::Object(rendered).to_string()
}

/// 裁剪 shadow 记录：写入载荷，供会话重放与审计读取。
fn inline_clip_value(clip: &ToolResultInlineClip, locator: Option<&str>) -> Value {
    serde_json::json!({
        "omitted_chars": clip.omitted_chars,
        "original_chars": clip.original_chars,
        "retained_chars": clip.retained_chars,
        "locator": locator,
        "hint": TOOL_RESULT_ARCHIVE_READ_HINT,
    })
}

/// 从载荷里取归档定位：优先用绝对归档路径，其次用相对引用加内容哈希。
fn payload_archive_locator(object: &Map<String, Value>) -> Option<String> {
    let output_ref = object.get("output_ref");
    if let Some(path) = output_ref
        .and_then(|value| value.get("readPath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
    {
        return Some(path.to_owned());
    }
    if let Some(path) = object
        .get("metadata")
        .and_then(|metadata| metadata.get("archivePath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
    {
        return Some(path.to_owned());
    }
    let relative_path = output_ref?
        .get("archiveRef")
        .and_then(|archive_ref| archive_ref.get("relativePath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())?;
    let sha256 = output_ref
        .and_then(|value| value.get("sha256"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some(format!("{relative_path}（sha256 {sha256}）"))
}

/// 归档定位：绝对路径 + 内容哈希，模型与界面读同一份定位。
fn archive_locator(archive_root: &Path, output_ref: &OutputRef) -> String {
    match output_ref.archive_ref.as_ref() {
        Some(archive_ref) => format!(
            "{}（sha256 {}）",
            archive_root.join(&archive_ref.relative_path).display(),
            output_ref.sha256
        ),
        None => format!("sha256 {}", output_ref.sha256),
    }
}

/// 保留前面的若干行，再按字符上限收口。
fn bounded_head(text: &str, lines: usize, cap: usize) -> String {
    if lines == 0 || cap == 0 {
        return String::new();
    }
    let mut head = String::new();
    for (index, line) in text.lines().take(lines).enumerate() {
        if index > 0 {
            head.push('\n');
        }
        head.push_str(line);
    }
    take_chars(&head, cap)
}

/// 保留末尾的若干行，再按字符上限收口（保留的是后缀）。
fn bounded_tail(text: &str, lines: usize, cap: usize) -> String {
    if lines == 0 || cap == 0 {
        return String::new();
    }
    let total_lines = text.lines().count();
    let start = total_lines.saturating_sub(lines);
    let mut tail = String::new();
    for (index, line) in text.lines().skip(start).enumerate() {
        if index > 0 {
            tail.push('\n');
        }
        tail.push_str(line);
    }
    take_chars_suffix(&tail, cap)
}

/// 取正文中部的一段样例行，再按字符上限收口。
fn bounded_middle(text: &str, lines: usize, cap: usize) -> String {
    if lines == 0 || cap == 0 {
        return String::new();
    }
    let total_lines = text.lines().count();
    if total_lines <= lines {
        return String::new();
    }
    let start = (total_lines - lines) / 2;
    let mut middle = String::new();
    for (index, line) in text.lines().skip(start).take(lines).enumerate() {
        if index > 0 {
            middle.push('\n');
        }
        middle.push_str(line);
    }
    take_chars(&middle, cap)
}

/// 取前 `limit` 个字符。
fn take_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// 取末尾 `limit` 个字符。
fn take_chars_suffix(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    text.chars().skip(total.saturating_sub(limit)).collect()
}

#[cfg(test)]
#[path = "tool_result_inline_budget_tests.rs"]
mod tests;

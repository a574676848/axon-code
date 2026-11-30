//! 语音前脑（Front Brain）端口契约、工具定义、系统提示与有界对话历史。
//!
//! 本模块位于网关基础设施层，不依赖任何具体 Provider SDK 或 Agent 运行时实现，
//! 具体模型调用与会话控制由上层（CLI 组合根）注入 [`VoiceFrontBrain`] 与
//! [`VoiceSessionControl`] 实现。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// 委派后台任务工具名。
pub const TOOL_HANDOFF_TASK: &str = "handoff_task";
/// 查询后台任务状态工具名。
pub const TOOL_QUERY_TASK: &str = "query_task";
/// 明确取消后台任务工具名。
pub const TOOL_CANCEL_TASK: &str = "cancel_task";
/// 口头作答后台提问工具名。
pub const TOOL_ANSWER_QUESTION: &str = "answer_question";

/// 前脑有界历史保留的最大问答轮数（每轮含一条用户消息与一条助手消息）。
const MAX_HISTORY_PAIRS: usize = 10;
/// 前脑有界历史允许的最大字符预算（按 Unicode 标量计，避免上下文膨胀影响首字延迟）。
const MAX_HISTORY_CHARS: usize = 6_000;

/// 前脑对话消息角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontBrainRole {
    /// 用户语音识别定稿消息。
    User,
    /// 前脑语音回复或工具调用消息。
    Assistant,
    /// 工具执行结果回执消息。
    Tool,
}

/// 前脑发起的工具调用请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainToolCall {
    /// Provider 分配的调用 ID。
    pub id: String,
    /// 工具名称（如 `handoff_task` / `query_task` / `cancel_task` / `answer_question`）。
    pub name: String,
    /// JSON 对象格式的工具参数。
    pub arguments: serde_json::Value,
}

/// 前脑可见的单条历史消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainMessage {
    /// 消息角色。
    pub role: FrontBrainRole,
    /// 消息正文文本。
    pub content: String,
    /// Assistant 角色发起的工具调用列表（仅当本条为 tool-call 消息时非空）。
    pub tool_calls: Vec<FrontBrainToolCall>,
    /// Tool 角色对应的前置 tool call ID。
    pub tool_call_id: Option<String>,
}

impl FrontBrainMessage {
    /// 构造一条用户语音消息。
    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: FrontBrainRole::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 构造一条助手文本回复消息。
    #[must_use]
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: FrontBrainRole::Assistant,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 构造一条工具结果消息。
    #[must_use]
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: FrontBrainRole::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
        }
    }

    fn char_len(&self) -> usize {
        self.content.chars().count()
    }
}

/// 后台任务等待用户作答的摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainPendingQuestion {
    /// 提问工具调用 ID。
    pub call_id: String,
    /// 问题摘要文本。
    pub summary: String,
}

/// 注入到前脑系统提示中的后台任务状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainTaskSnapshot {
    /// 前脑侧可读短任务标识（如 `task-1`）。
    pub task_id: String,
    /// 对应的后台 Interaction ID。
    pub interaction_id: String,
    /// 任务目标简述。
    pub goal: String,
    /// 当前状态标签（如 `running` / `waiting_question` / `completed` / `failed` / `cancelled`）。
    pub status: String,
    /// 若正在等待用户口头作答，给出提问 ID 与摘要。
    pub pending_question: Option<FrontBrainPendingQuestion>,
}

/// 前脑单轮流式请求。
#[derive(Debug, Clone)]
pub struct FrontBrainRequest {
    /// 绑定的主会话 ID。
    pub session_id: String,
    /// 从 `SOUL.md` 抽茧得到的人格提示。
    pub persona_instructions: String,
    /// 有界近期语音对话历史。
    pub history: Vec<FrontBrainMessage>,
    /// 当前会话中已委派的后台任务快照。
    pub active_tasks: Vec<FrontBrainTaskSnapshot>,
    /// 本轮用户语音识别定稿（或系统事件播报请求）。
    pub user_utterance: String,
    /// 本轮取消标志：置 `true` 后应尽快中止流式生成（仅取消当前前脑与朗读，不影响后台任务）。
    pub cancel: Arc<AtomicBool>,
}

/// 前脑单轮流式输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainTurnOutput {
    /// 聚合后的可朗读回复全文。
    pub spoken_text: String,
    /// 本轮触发的调度工具调用（最多一组 4 个固定工具）。
    pub tool_calls: Vec<FrontBrainToolCall>,
    /// 实际使用的模型标识。
    pub model_used: String,
    /// 首字延迟（毫秒）；未观测到增量文本时为 `None`。
    pub ttft_ms: Option<u64>,
}

/// 前脑调度工具定义（轻量 JSON Schema 契约）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontBrainToolSpec {
    /// 工具唯一名称。
    pub name: &'static str,
    /// 工具职责说明。
    pub description: &'static str,
    /// JSON Schema 参数定义。
    pub parameters: serde_json::Value,
}

/// 语音前脑端口：负责超低延迟流式响应与轻量任务调度决策。
pub trait VoiceFrontBrain: Send + Sync {
    /// 当前是否具备可用的前台模型（`[voice].front_model` 或回退默认模型）与有效凭据。
    fn is_available(&self) -> bool;

    /// 流式执行单轮前脑推理，通过 `on_delta` 增量回调可朗读文本片段。
    fn stream_turn(
        &self,
        request: FrontBrainRequest,
        on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String>;
}

/// 语音前脑对主会话的受控干预端口（中止运行中后台任务 / 投递口头问答）。
pub trait VoiceSessionControl: Send + Sync {
    /// 仅在用户明确要求停止后台任务时调用，中止指定会话中正在运行的后台 Agent Run。
    fn cancel_active_turn(&self, session_id: &str) -> Result<bool, String>;

    /// 将用户的口头回答提交给指定会话中等待作答的 `ask_user_question` 工具。
    fn answer_question(
        &self,
        session_id: &str,
        call_id: Option<&str>,
        answer_text: &str,
    ) -> Result<String, String>;
}

/// 返回语音前脑固定的 4 个轻量调度工具契约。
#[must_use]
pub fn front_brain_tools() -> Vec<FrontBrainToolSpec> {
    vec![
        FrontBrainToolSpec {
            name: TOOL_HANDOFF_TASK,
            description: "将需要读写文件、执行命令、检索代码、浏览网页或耗时推理的任务委派给后台 Agent 异步执行。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "goal": {
                        "type": "string",
                        "description": "清晰、完整的后台任务目标描述。"
                    },
                    "urgency": {
                        "type": "string",
                        "enum": ["normal", "high"],
                        "description": "任务紧急程度，默认 normal。"
                    }
                },
                "required": ["goal"],
                "additionalProperties": false
            }),
        },
        FrontBrainToolSpec {
            name: TOOL_QUERY_TASK,
            description: "查询当前会话后台任务的最新执行状态或等待中的提问。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "要查询的后台任务 ID；省略时返回所有最近任务状态。"
                    }
                },
                "additionalProperties": false
            }),
        },
        FrontBrainToolSpec {
            name: TOOL_CANCEL_TASK,
            description: "仅当用户明确要求取消、停掉或中止后台正在执行的任务时调用，停止对应后台 Agent Run。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "要取消的后台任务 ID；省略时针对当前运行中的后台任务。"
                    },
                    "reason": {
                        "type": "string",
                        "description": "用户的取消原因简述。"
                    }
                },
                "additionalProperties": false
            }),
        },
        FrontBrainToolSpec {
            name: TOOL_ANSWER_QUESTION,
            description: "当后台任务正在等待用户回答提问时，将用户的口头回答提交给等待中的提问工具。",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "call_id": {
                        "type": "string",
                        "description": "待回答的提问 callId；省略时自动匹配当前会话最近一条待作答提问。"
                    },
                    "answer": {
                        "type": "string",
                        "description": "用户的清晰回答内容或所选选项。"
                    }
                },
                "required": ["answer"],
                "additionalProperties": false
            }),
        },
    ]
}

/// 组装轻量语音前脑系统提示：同源 `SOUL.md` 人格 + 口语短句规则 + 后台任务实时快照。
#[must_use]
pub fn build_front_brain_system_prompt(
    persona_instructions: &str,
    active_tasks: &[FrontBrainTaskSnapshot],
) -> String {
    let persona = persona_instructions.trim();
    let mut prompt = String::new();
    if !persona.is_empty() {
        prompt.push_str(persona);
        prompt.push_str("\n\n");
    }
    prompt.push_str(
        "你是处于实时语音对话模式的前台语音助手。请严格遵守以下交互规则：\n\
         1. 全程使用自然口语化的简短中文句子（通常 1 到 3 句，适合直接语音播报），禁止输出 Markdown 表格、代码块、复杂符号或冗长 URL 列表。\n\
         2. 普通寒暄、常识问答、思路确认和状态沟通请直接口头回答，不要小题大做。\n\
         3. 只要涉及读写文件、修改代码、运行命令、检索资料、深入分析或需要多步工具协作的请求，请调用 handoff_task 交给后台执行，同时用一句简短自然的话告诉用户已接手并正在后台处理。\n\
         4. 只有用户明确说出要取消或停掉某个后台任务时，才调用 cancel_task；单纯打断你说话时不会也不应取消后台任务。\n\
         5. 当后台任务有待用户回答的问题、且用户刚刚口头给出了答案时，调用 answer_question 提交作答；用户询问进度时可先结合下方任务快照，必要时调用 query_task。",
    );
    if !active_tasks.is_empty() {
        prompt.push_str("\n\n当前后台任务状态快照：\n");
        for task in active_tasks {
            prompt.push_str(&format!(
                "- [{}] 状态={} 目标={}",
                task.task_id, task.status, task.goal
            ));
            if let Some(question) = task.pending_question.as_ref() {
                prompt.push_str(&format!(
                    "（待作答 callId={} 问题={}）",
                    question.call_id, question.summary
                ));
            }
            prompt.push('\n');
        }
    }
    prompt
}

/// 语音会话内的有界前脑历史窗口，防止长对话拖慢首字响应。
#[derive(Debug, Clone, Default)]
pub struct FrontBrainHistory {
    pairs: VecDeque<(FrontBrainMessage, FrontBrainMessage)>,
}

impl FrontBrainHistory {
    /// 创建空历史窗口。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一轮已完成的「用户发言 + 助手回复」并在超限时按整轮淘汰最早记录。
    pub fn push_turn(&mut self, user_utterance: &str, assistant_reply: &str) {
        let user_text = user_utterance.trim();
        let assistant_text = assistant_reply.trim();
        if user_text.is_empty() && assistant_text.is_empty() {
            return;
        }
        let user_msg = FrontBrainMessage::user(user_text);
        let assistant_msg = FrontBrainMessage::assistant(assistant_text);
        self.pairs.push_back((user_msg, assistant_msg));
        self.trim_to_budget();
    }

    /// 导出按时间顺序排列的扁平消息列表，供前脑请求使用。
    #[must_use]
    pub fn messages(&self) -> Vec<FrontBrainMessage> {
        let mut out = Vec::with_capacity(self.pairs.len() * 2);
        for (user_msg, assistant_msg) in &self.pairs {
            out.push(user_msg.clone());
            out.push(assistant_msg.clone());
        }
        out
    }

    fn trim_to_budget(&mut self) {
        while self.pairs.len() > MAX_HISTORY_PAIRS {
            self.pairs.pop_front();
        }
        while self.pairs.len() > 1 && self.total_chars() > MAX_HISTORY_CHARS {
            self.pairs.pop_front();
        }
    }

    fn total_chars(&self) -> usize {
        self.pairs
            .iter()
            .map(|(user_msg, assistant_msg)| user_msg.char_len() + assistant_msg.char_len())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_brain_tools_contains_exact_four_scheduler_tools() {
        let tools = front_brain_tools();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name).collect();
        assert_eq!(
            names,
            vec![
                TOOL_HANDOFF_TASK,
                TOOL_QUERY_TASK,
                TOOL_CANCEL_TASK,
                TOOL_ANSWER_QUESTION
            ]
        );
        for tool in tools {
            assert_eq!(tool.parameters["type"], "object");
        }
    }

    #[test]
    fn build_system_prompt_includes_persona_and_active_task_snapshot() {
        let tasks = vec![FrontBrainTaskSnapshot {
            task_id: "task-1".to_owned(),
            interaction_id: "int-1".to_owned(),
            goal: "修复编译错误".to_owned(),
            status: "waiting_question".to_owned(),
            pending_question: Some(FrontBrainPendingQuestion {
                call_id: "call-9".to_owned(),
                summary: "是否覆盖旧配置".to_owned(),
            }),
        }];
        let prompt = build_front_brain_system_prompt("我是精简干练的技术搭档。", &tasks);
        assert!(prompt.contains("我是精简干练的技术搭档。"));
        assert!(prompt.contains("handoff_task"));
        assert!(prompt.contains("cancel_task"));
        assert!(prompt.contains("[task-1]"));
        assert!(prompt.contains("callId=call-9"));
    }

    #[test]
    fn front_brain_history_enforces_pair_and_char_bounds() {
        let mut history = FrontBrainHistory::new();
        for index in 0..15 {
            history.push_turn(&format!("问题 {index}"), &format!("回答 {index}"));
        }
        let messages = history.messages();
        assert_eq!(messages.len(), MAX_HISTORY_PAIRS * 2);
        assert_eq!(messages[0].content, "问题 5");

        let huge = "字".repeat(4_000);
        history.push_turn(&huge, &huge);
        assert_eq!(history.messages().len(), 2);
        assert_eq!(history.messages()[0].content, huge);
    }
}

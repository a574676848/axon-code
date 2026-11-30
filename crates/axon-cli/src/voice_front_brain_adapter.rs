//! CLI 侧语音前脑与会话控制适配器：实现 `axon_daemon` 定义的 [`VoiceFrontBrain`] 与 [`VoiceSessionControl`]。
//!
//! 模型解析遵循：优先 `[voice].front_model`，未配置时自动回退到 `agent.default_model`
//! （并注入轻量系统提示与无/低思考强度，不加载完整 Coding 工具链），仍不可用时由网关回退 M3 直投。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axon_agent_runtime::{
    AgentModelMessage, AgentModelToolCallMetadata, AgentRunProviderTransportInput,
    ModelToolDefinition, ProviderStreamProtocol, ProviderStreamingTransportRuntime,
    ProviderToolCall, RunCancelToken, agent_run_provider_streaming_transport_input,
    model_routing_key, select_default_run_model_from_config,
};
use axon_client_identity::ClientChannel;
use axon_config::{AxonConfig, ConfigLoader, REASONING_EFFORT_NONE, ThinkingOffWire};
use axon_daemon::{
    FrontBrainMessage, FrontBrainRequest, FrontBrainRole, FrontBrainToolCall, FrontBrainToolSpec,
    FrontBrainTurnOutput, VoiceFrontBrain, VoiceSessionControl, build_front_brain_system_prompt,
    front_brain_tools,
};
use axon_domain::{
    ToolCallInput, ToolInputFormat, UserAnswerItem, UserQuestionItem, UserQuestionRecord,
    UserQuestionState,
};
use axon_provider_transport::{
    AgentRunProviderRequestInput, AgentRunProviderTransportSession, agent_run_send_provider_request,
};
use axon_session::UserQuestionStore;
use sha2::{Digest, Sha256};

use crate::run_commands::run_model_routing::{
    ChannelBalancedModel, select_channel_balanced_model_by_name,
    select_channel_balanced_model_for_selection,
};
use crate::run_commands::run_steer::ActivePrimaryTurnRegistry;
use crate::user_question::UserQuestionAnswerService;

/// 前脑流式推理超时（仅处理轻对话与 4 个调度工具）。
const FRONT_BRAIN_TIMEOUT: Duration = Duration::from_secs(60);
/// 取消令牌桥接轮询间隔。
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// 基于 Axon 多协议 Provider 运行时的语音前脑实现。
pub(crate) struct CliVoiceFrontBrain {
    config_path: PathBuf,
    config: RwLock<AxonConfig>,
}

impl CliVoiceFrontBrain {
    /// 使用初始配置与配置文件路径创建前脑实例。
    #[must_use]
    pub(crate) fn new(config_path: PathBuf, initial_config: AxonConfig) -> Self {
        Self {
            config_path,
            config: RwLock::new(initial_config),
        }
    }

    /// 配置或凭据变更后重新加载内存配置快照。
    pub(crate) fn reload(&self) {
        if let Ok(loaded) = ConfigLoader::load_from_path(&self.config_path) {
            *self
                .config
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = loaded.config;
        }
    }

    fn current_config(&self) -> AxonConfig {
        self.config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl VoiceFrontBrain for CliVoiceFrontBrain {
    fn is_available(&self) -> bool {
        let config = self.current_config();
        resolve_front_model(&config, "voice-probe", unix_now_ms()).is_ok()
    }

    fn stream_turn(
        &self,
        request: FrontBrainRequest,
        mut on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String> {
        if request.cancel.load(Ordering::Acquire) {
            return Err("语音前脑轮次已取消".to_owned());
        }
        let config = self.current_config();
        let now_ms = unix_now_ms();
        let balanced = resolve_front_model(&config, &request.session_id, now_ms)?;
        let model_used = model_routing_key(&balanced.model).to_owned();
        let protocol = ProviderStreamProtocol::from_code(&balanced.provider.protocol)
            .map_err(|error| format!("前脑模型协议不受支持：{error:?}"))?;

        let system_prompt =
            build_front_brain_system_prompt(&request.persona_instructions, &request.active_tasks);
        let messages =
            build_model_messages(&system_prompt, &request.history, &request.user_utterance);
        let model_tools = build_model_tools(&front_brain_tools());
        let reasoning_effort =
            front_brain_reasoning_effort(protocol, balanced.provider.thinking_off_wire);

        let mut transport_input =
            agent_run_provider_streaming_transport_input::<()>(AgentRunProviderTransportInput {
                client_channel: ClientChannel::Desktop,
                model: &balanced.model,
                provider: &balanced.provider,
                messages,
                model_tools,
                context_section_count: 1,
                reasoning_effort,
                structured_output: None,
            })
            .map_err(|error| format!("构建前脑传输输入失败：{}", error.message))?;
        transport_input.reasoning_summary = None;

        let endpoint = transport_input.base_url.clone();
        let wire_transport = transport_input.wire_transport;
        let websocket_url = transport_input.websocket_url.clone();
        let enable_request_compression = transport_input.enable_request_compression;
        let provider_name = balanced.provider.name.clone();
        let logical_session = format!("voice-front:{}", request.session_id);
        let transport_session = AgentRunProviderTransportSession::new(
            &provider_name,
            &logical_session,
            &endpoint,
            wire_transport,
        );

        let cancel_token = RunCancelToken::default();
        let _cancel_guard =
            CancelBridgeGuard::spawn(Arc::clone(&request.cancel), cancel_token.clone());

        let started_at = Instant::now();
        let mut ttft_ms: Option<u64> = None;
        let mut aggregated = String::new();

        let result = ProviderStreamingTransportRuntime
            .run_with_transport(&transport_input, |transport_request| {
                let mut projection = |frame: axon_provider_transport::AgentRunStreamFrame<'_>| {
                    for delta in frame.content_deltas {
                        if delta.content_delta.is_empty() {
                            continue;
                        }
                        if ttft_ms.is_none() {
                            ttft_ms = Some(
                                u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                            );
                        }
                        aggregated.push_str(&delta.content_delta);
                        on_delta(&delta.content_delta);
                    }
                };
                agent_run_send_provider_request(AgentRunProviderRequestInput {
                    wire_transport,
                    logical_session: &logical_session,
                    session: &transport_session,
                    websocket_url: websocket_url.as_deref(),
                    enable_request_compression,
                    transport_request,
                    timeout: FRONT_BRAIN_TIMEOUT,
                    stream_frame_callback: None,
                    stream_progress_callback: None,
                    stream_projection_callback: Some(&mut projection),
                    cancel_token: Some(&cancel_token),
                })
                .outcome
            })
            .map_err(|error| format!("前脑模型请求失败：{error:?}"))?;

        if request.cancel.load(Ordering::Acquire) {
            return Err("语音前脑轮次已取消".to_owned());
        }

        let report = result.report.runner_report;
        let spoken_text = if aggregated.is_empty() {
            report.content
        } else {
            aggregated
        };
        let tool_calls = report
            .tool_calls
            .into_iter()
            .map(convert_tool_call)
            .collect();

        Ok(FrontBrainTurnOutput {
            spoken_text,
            tool_calls,
            model_used,
            ttft_ms,
        })
    }
}

/// CLI 侧语音会话控制实现：衔接主 turn 取消注册表与用户问答服务。
pub(crate) struct CliVoiceSessionControl {
    active_primary_turns: ActivePrimaryTurnRegistry,
    question_store: Arc<dyn UserQuestionStore>,
    answer_service: UserQuestionAnswerService,
}

impl CliVoiceSessionControl {
    /// 使用共享注册表与问答服务构建控制器。
    #[must_use]
    pub(crate) fn new(
        active_primary_turns: ActivePrimaryTurnRegistry,
        question_store: Arc<dyn UserQuestionStore>,
        answer_service: UserQuestionAnswerService,
    ) -> Self {
        Self {
            active_primary_turns,
            question_store,
            answer_service,
        }
    }
}

impl VoiceSessionControl for CliVoiceSessionControl {
    fn cancel_active_turn(&self, session_id: &str) -> Result<bool, String> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err("会话标识不能为空".to_owned());
        }
        let affinity_key = ActivePrimaryTurnRegistry::affinity_key(session_id);
        let interrupted = self
            .active_primary_turns
            .interrupt_for_user(&affinity_key)?;
        Ok(interrupted.is_some())
    }

    fn answer_question(
        &self,
        session_id: &str,
        call_id: Option<&str>,
        answer_text: &str,
    ) -> Result<String, String> {
        let session_id = session_id.trim();
        let answer_text = answer_text.trim();
        if session_id.is_empty() {
            return Err("会话标识不能为空".to_owned());
        }
        if answer_text.is_empty() {
            return Err("口头作答内容不能为空".to_owned());
        }
        let record = resolve_target_question(&*self.question_store, session_id, call_id)?;
        let questions: Vec<UserQuestionItem> = serde_json::from_str(&record.questions_json)
            .map_err(|error| format!("解析待作答问题失败：{error}"))?;
        let answers = map_spoken_answer_to_items(&questions, answer_text)?;
        let settled = self
            .answer_service
            .submit_answer(session_id, &record.tool_call_id, answers, "voice")
            .map_err(|error| error.to_string())?;
        Ok(settled.tool_call_id)
    }
}

/// 解析前脑模型：`[voice].front_model` 优先，未配置时回退到 `agent.default_model`。
pub(crate) fn resolve_front_model(
    config: &AxonConfig,
    session_id: &str,
    now_ms: u64,
) -> Result<ChannelBalancedModel, String> {
    if let Some(front) = config.voice.normalized_front_model() {
        return select_channel_balanced_model_by_name(config, front, session_id, 0, now_ms);
    }
    let default_name = config.agent.default_model.trim();
    if !default_name.is_empty() {
        return select_channel_balanced_model_by_name(config, default_name, session_id, 0, now_ms);
    }
    let selection = select_default_run_model_from_config(config)?;
    let selected = config
        .models
        .get(selection.config_index)
        .filter(|model| !model.supports_embedding)
        .ok_or_else(|| "默认模型不可用于语音前脑".to_owned())?;
    select_channel_balanced_model_for_selection(config, selected, session_id, 0, now_ms)
}

/// 按协议与关闭思考写法给出前脑思考强度：`thinking_type` 或 OpenAI 家族统一请求 `"none"`。
pub(crate) fn front_brain_reasoning_effort(
    protocol: ProviderStreamProtocol,
    thinking_off: ThinkingOffWire,
) -> Option<String> {
    if thinking_off == ThinkingOffWire::ThinkingType {
        return Some(REASONING_EFFORT_NONE.to_owned());
    }
    match protocol {
        ProviderStreamProtocol::OpenAiResponses | ProviderStreamProtocol::OpenAiCompatible => {
            Some(REASONING_EFFORT_NONE.to_owned())
        }
        ProviderStreamProtocol::AnthropicMessages => None,
    }
}

fn build_model_messages(
    system_prompt: &str,
    history: &[FrontBrainMessage],
    user_utterance: &str,
) -> Vec<AgentModelMessage> {
    let mut messages = Vec::with_capacity(history.len() + 2);
    messages.push(AgentModelMessage::context("system", system_prompt));
    for item in history {
        match item.role {
            FrontBrainRole::User => messages.push(AgentModelMessage::text("user", &item.content)),
            FrontBrainRole::Assistant => {
                let mut msg = AgentModelMessage::text("assistant", &item.content);
                if !item.tool_calls.is_empty() {
                    let calls = item
                        .tool_calls
                        .iter()
                        .map(|call| AgentModelToolCallMetadata {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            input: ToolCallInput::Json(call.arguments.clone()),
                        })
                        .collect();
                    msg = msg.with_tool_calls(calls);
                }
                messages.push(msg);
            }
            FrontBrainRole::Tool => {
                let call_id = item.tool_call_id.as_deref().unwrap_or("call-unknown");
                messages.push(AgentModelMessage::tool_result(call_id, &item.content, true));
            }
        }
    }
    messages.push(AgentModelMessage::text("user", user_utterance));
    messages
}

fn build_model_tools(specs: &[FrontBrainToolSpec]) -> Vec<ModelToolDefinition> {
    specs
        .iter()
        .map(|spec| {
            let mut hasher = Sha256::new();
            hasher.update(spec.name.as_bytes());
            hasher.update(spec.parameters.to_string().as_bytes());
            let schema_hash = hex::encode(hasher.finalize());
            ModelToolDefinition {
                qualified_name: spec.name.to_owned(),
                description: spec.description.to_owned(),
                schema_hash,
                input_schema: spec.parameters.clone(),
                input_format: ToolInputFormat::JsonSchema,
            }
        })
        .collect()
}

fn convert_tool_call(call: ProviderToolCall) -> FrontBrainToolCall {
    let arguments = match call.input {
        ToolCallInput::Json(value) => value,
        ToolCallInput::Text(raw) => {
            serde_json::from_str(&raw).unwrap_or_else(|_| serde_json::json!({ "raw": raw }))
        }
    };
    FrontBrainToolCall {
        id: call.id,
        name: call.name,
        arguments,
    }
}

fn resolve_target_question(
    store: &dyn UserQuestionStore,
    session_id: &str,
    call_id: Option<&str>,
) -> Result<UserQuestionRecord, String> {
    if let Some(cid) = call_id.map(str::trim).filter(|value| !value.is_empty()) {
        if let Some(record) = store
            .get_question_by_call_id(cid)
            .map_err(|error| format!("查询待作答问题失败：{error}"))?
        {
            return Ok(record);
        }
        return Err(format!("未找到 callId={cid} 对应的提问记录"));
    }
    let list = store
        .list_questions_by_session(session_id, None, 20)
        .map_err(|error| format!("读取会话提问列表失败：{error}"))?;
    list.into_iter()
        .find(|record| {
            matches!(
                record.state,
                UserQuestionState::Pending | UserQuestionState::Suspended
            )
        })
        .ok_or_else(|| "当前会话没有等待作答的后台提问".to_owned())
}

fn map_spoken_answer_to_items(
    questions: &[UserQuestionItem],
    answer_text: &str,
) -> Result<Vec<UserAnswerItem>, String> {
    if questions.is_empty() {
        return Err("提问记录缺少问题条目".to_owned());
    }
    let normalized = answer_text.trim().to_ascii_lowercase();
    let answers = questions
        .iter()
        .map(|question| {
            let matched = question.options.iter().find(|option| {
                let label = option.label.trim().to_ascii_lowercase();
                label == normalized || (!label.is_empty() && normalized.contains(&label))
            });
            if let Some(option) = matched {
                UserAnswerItem {
                    id: question.id.clone(),
                    selected: vec![option.label.clone()],
                    custom: (normalized != option.label.trim().to_ascii_lowercase())
                        .then(|| answer_text.to_owned()),
                }
            } else {
                UserAnswerItem {
                    id: question.id.clone(),
                    selected: Vec::new(),
                    custom: Some(answer_text.to_owned()),
                }
            }
        })
        .collect();
    Ok(answers)
}

/// 把协作取消原子布尔桥接到 `RunCancelToken`，随作用域退出自动回收监视线程。
struct CancelBridgeGuard {
    finished: Arc<AtomicBool>,
}

impl CancelBridgeGuard {
    fn spawn(cancel_flag: Arc<AtomicBool>, token: RunCancelToken) -> Self {
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        std::thread::spawn(move || {
            while !worker_finished.load(Ordering::Acquire) {
                if cancel_flag.load(Ordering::Acquire) {
                    token.cancel();
                    break;
                }
                std::thread::sleep(CANCEL_POLL_INTERVAL);
            }
        });
        Self { finished }
    }
}

impl Drop for CancelBridgeGuard {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
    }
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_config::{AxonConfig, ModelConfig, ProviderConfig};
    use axon_domain::UserQuestionOption;

    fn sample_config() -> AxonConfig {
        let mut config = AxonConfig {
            providers: vec![ProviderConfig {
                name: "openai-main".to_owned(),
                protocol: "openai-responses".to_owned(),
                base_url: "https://api.example.com".to_owned(),
                api_key: Some("test-key".to_owned()),
                enabled: true,
                ..ProviderConfig::default()
            }],
            models: vec![
                ModelConfig {
                    name: "smart".to_owned(),
                    id: "gpt-5.4".to_owned(),
                    provider: "openai-main".to_owned(),
                    ..ModelConfig::default()
                },
                ModelConfig {
                    name: "fast-voice".to_owned(),
                    id: "gpt-5.4-mini".to_owned(),
                    provider: "openai-main".to_owned(),
                    ..ModelConfig::default()
                },
            ],
            ..AxonConfig::default()
        };
        config.agent.default_model = "smart".to_owned();
        config
    }

    #[test]
    fn resolve_front_model_prefers_voice_front_model_and_falls_back_to_default() {
        let mut config = sample_config();
        let fallback = resolve_front_model(&config, "sess-1", 100).expect("fallback to default");
        assert_eq!(fallback.model.id, "gpt-5.4");

        config.voice.front_model = Some("fast-voice".to_owned());
        let preferred = resolve_front_model(&config, "sess-1", 100).expect("explicit front model");
        assert_eq!(preferred.model.id, "gpt-5.4-mini");

        config.providers[0].enabled = false;
        assert!(resolve_front_model(&config, "sess-1", 100).is_err());
    }

    #[test]
    fn reasoning_effort_uses_none_for_openai_and_default_for_anthropic() {
        assert_eq!(
            front_brain_reasoning_effort(
                ProviderStreamProtocol::OpenAiResponses,
                ThinkingOffWire::ProtocolDefault,
            )
            .as_deref(),
            Some("none")
        );
        assert_eq!(
            front_brain_reasoning_effort(
                ProviderStreamProtocol::OpenAiCompatible,
                ThinkingOffWire::ProtocolDefault,
            )
            .as_deref(),
            Some("none")
        );
        assert_eq!(
            front_brain_reasoning_effort(
                ProviderStreamProtocol::AnthropicMessages,
                ThinkingOffWire::ProtocolDefault,
            ),
            None
        );
        assert_eq!(
            front_brain_reasoning_effort(
                ProviderStreamProtocol::AnthropicMessages,
                ThinkingOffWire::ThinkingType,
            )
            .as_deref(),
            Some("none")
        );
    }

    #[test]
    fn spoken_answer_maps_matching_option_or_custom_text() {
        let questions = vec![UserQuestionItem {
            id: "q1".to_owned(),
            question: "是否继续?".to_owned(),
            header: None,
            detail: None,
            options: vec![
                UserQuestionOption {
                    label: "确认覆盖".to_owned(),
                    description: None,
                },
                UserQuestionOption {
                    label: "取消".to_owned(),
                    description: None,
                },
            ],
            multi_select: false,
        }];
        let matched = map_spoken_answer_to_items(&questions, "确认覆盖").expect("matched");
        assert_eq!(matched[0].selected, vec!["确认覆盖".to_owned()]);
        assert_eq!(matched[0].custom, None);

        let custom = map_spoken_answer_to_items(&questions, "先保留备份再继续").expect("custom");
        assert!(custom[0].selected.is_empty());
        assert_eq!(custom[0].custom.as_deref(), Some("先保留备份再继续"));
    }
}

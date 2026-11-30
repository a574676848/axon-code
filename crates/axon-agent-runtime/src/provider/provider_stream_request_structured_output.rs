//! Provider structured output（JSON Schema 严格模式与 prompt-only 降级）请求体拼装。

use crate::{
    AgentModelHistorySnapshot, AgentModelMessage, ProviderStreamProtocol,
    ProviderStreamingHttpRequestInput, ProviderStructuredOutputMode,
};

const STRUCTURED_OUTPUT_NAME: &str = "axon_output";
const JSON_SCHEMA_FORMAT_TYPE: &str = "json_schema";

/// 严格模式：按协议把 JSON Schema 写进各自的字段。
pub(super) fn apply_structured_output(
    input: &ProviderStreamingHttpRequestInput,
    body: &mut serde_json::Value,
) {
    let Some(contract) = input
        .structured_output
        .as_ref()
        .filter(|contract| contract.mode == ProviderStructuredOutputMode::JsonSchema)
    else {
        return;
    };
    let schema = &contract.schema;
    match input.protocol {
        ProviderStreamProtocol::OpenAiResponses => {
            body["text"]["format"] = serde_json::json!({
                "type": JSON_SCHEMA_FORMAT_TYPE,
                "name": STRUCTURED_OUTPUT_NAME,
                "schema": schema,
                "strict": true,
            });
        }
        ProviderStreamProtocol::OpenAiCompatible => {
            body["response_format"] = serde_json::json!({
                "type": JSON_SCHEMA_FORMAT_TYPE,
                "json_schema": {
                    "name": STRUCTURED_OUTPUT_NAME,
                    "schema": schema,
                    "strict": true,
                },
            });
        }
        ProviderStreamProtocol::AnthropicMessages => {
            body["output_config"]["format"] = serde_json::json!({
                "type": JSON_SCHEMA_FORMAT_TYPE,
                "schema": schema,
            });
        }
    }
}

/// Prompt-only 降级时把 JSON Schema 契约并入 system prompt。
pub(super) fn structured_output_messages(
    input: &ProviderStreamingHttpRequestInput,
) -> AgentModelHistorySnapshot {
    let mut messages = input.messages.clone();
    let Some(contract) = input
        .structured_output
        .as_ref()
        .filter(|contract| contract.mode == ProviderStructuredOutputMode::PromptOnly)
    else {
        return messages;
    };
    let contract_text = structured_output_prompt_contract(&contract.schema);
    match messages.iter().position(|message| message.role == "system") {
        Some(index) => messages[index].content.push_str(&contract_text),
        None => messages.insert(
            0,
            AgentModelMessage::text("system", contract_text.trim_start().to_owned()),
        ),
    }
    messages
}

fn structured_output_prompt_contract(schema: &serde_json::Value) -> String {
    format!(
        "\n\n当前 Provider 不支持 JSON Schema 严格模式。你必须直接输出一个 JSON 对象，\
         不得输出 Markdown 代码块、前后缀说明或额外文本；该对象必须严格符合以下 JSON Schema：\n{schema}"
    )
}

//! 语音合成与运行态观测：`/api/v1/voice/tts`、`/cue`、`/status`。
//!
//! 合成由云端提供方（火山引擎与阿里百炼双向流式 WebSocket 通道）承担，音色直接由
//! `[voice.models[].voice]` 指定官方音色标识，并在收到配置或密钥变更时热生效；
//! 桌面端的 `accept: audio/wav` 与 `read_to_vec` 保持既定契约。
//!
//! 没有合成渠道时如实回 `409 provider_unavailable`，不假装就绪、也不产出静音占位；
//! 运行态读数由当前生效的 `[voice]` 配置实时投影。

use super::GatewayHttpState;
use super::gateway_http_response::bearer;
use super::gateway_voice_provider::{TtsModelLookup, VoiceTtsConfig};
use super::gateway_voice_ready::{provider_ready, tts_ready};
use super::voice_tts_dashscope;
use super::voice_tts_volc;
use crate::infrastructure::gateway_auth::query_token;
use axon_voice::VoiceFailure;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::Response;
use std::sync::Arc;
use std::time::Instant;

/// 一次合成请求的上限。
const TTS_MAX_CHARS: usize = 4_000;

/// `POST /api/v1/voice/tts`：用默认或指定语音合成模型合成一段朗读音频。
pub(super) async fn voice_tts(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if !authorize(&state, &headers, &uri) {
        return unauthorized_json();
    }
    let request = match parse_tts_body(&body) {
        Ok(parsed) => parsed,
        Err((status, error)) => {
            return json_response(status, serde_json::json!({"error": error}));
        }
    };
    synth_response(&state, request.model.as_deref(), &request.text).await
}

/// 统一短提示语文案。
fn cue_text(kind: &str) -> Option<&'static str> {
    match kind {
        "ack" => Some("嗯，我在听"),
        "thinking" => Some("稍等，我处理一下"),
        "interrupted_ack" => Some("好，你说"),
        "reunion" => Some("好久不见"),
        "done" => Some("好了"),
        "error_ack" => Some("出了点问题，我再看一下"),
        _ => None,
    }
}

/// `POST /api/v1/voice/cue`：合成一条短反馈提示音。
pub(super) async fn voice_cue(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if !authorize(&state, &headers, &uri) {
        return unauthorized_json();
    }
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error":"invalid_json"}),
            );
        }
    };
    let kind = value
        .get("kind")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let Some(text) = cue_text(kind) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error":"unknown_cue"}),
        );
    };
    let model = value.get("model").and_then(|value| value.as_str());
    synth_response(&state, model, text).await
}

fn authorize(state: &GatewayHttpState, headers: &HeaderMap, uri: &Uri) -> bool {
    state.context.authorize_request(
        bearer(headers),
        query_token(
            uri.path_and_query()
                .map(|value| value.as_str())
                .unwrap_or("/"),
        ),
    )
}

fn unauthorized_json() -> Response {
    json_response(
        StatusCode::UNAUTHORIZED,
        serde_json::json!({"error":"unauthorized"}),
    )
}

fn json_response(status: StatusCode, value: serde_json::Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(value.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// 按当前运行态与可选模型路由名分派到对应供应商双向流式 TTS 并按 WAV 下发。
async fn synth_response(state: &GatewayHttpState, model: Option<&str>, text: &str) -> Response {
    let runtime = state.voice_runtime.snapshot();
    let config = match runtime.tts_for_model(model) {
        TtsModelLookup::Found(config) => config,
        TtsModelLookup::Unavailable => return provider_unavailable_response(),
        TtsModelLookup::Unknown => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error":"unknown_tts_model"}),
            );
        }
    };
    let started = Instant::now();
    let result = match config {
        VoiceTtsConfig::Volc(volc) => voice_tts_volc::synth_wav(volc, text).await,
        VoiceTtsConfig::Dashscope(dashscope) => {
            voice_tts_dashscope::synth_wav(dashscope, text).await
        }
    };
    match result {
        Ok(wav) => {
            let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
            state.voice_metrics.record_first_audio(elapsed_us);
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "audio/wav")
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::from(wav))
                .unwrap_or_else(|_| Response::new(Body::empty()))
        }
        Err(error) => json_response(
            StatusCode::BAD_GATEWAY,
            serde_json::json!({
                "error": error.code(),
                "message": VoiceFailure::TtsFailed.user_message(),
            }),
        ),
    }
}

/// 合成提供方未接入：合成接口的统一回执，文案只有一处来源。
fn provider_unavailable_response() -> Response {
    json_response(
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": "provider_unavailable",
            "message": VoiceFailure::ProviderUnavailable.user_message(),
        }),
    )
}

struct TtsRequest {
    /// 待合成文本；已做非空与长度校验。
    text: String,
    /// 可选目标 TTS 模型路由名；空表示用排序第一的默认 TTS 条目。
    model: Option<String>,
}

fn parse_tts_body(body: &Bytes) -> Result<TtsRequest, (StatusCode, &'static str)> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| (StatusCode::BAD_REQUEST, "invalid_json"))?;
    let text = value
        .get("text")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or((StatusCode::BAD_REQUEST, "missing_text"))?;
    if text.chars().count() > TTS_MAX_CHARS {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "text_too_long"));
    }
    let model = value
        .get("model")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    Ok(TtsRequest {
        text: text.to_owned(),
        model,
    })
}

/// `GET /api/v1/voice/status`：运行时可观测面。
pub(super) async fn voice_status(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if !authorize(&state, &headers, &uri) {
        return unauthorized_json();
    }
    let runtime = state.voice_runtime.snapshot();
    // 与 `ready` 帧共用同一判据，不允许「建连说可用、status 说不可用」。
    let available = provider_ready(&runtime);
    let speakable = tts_ready(&runtime);
    let metrics = state.voice_metrics.snapshot();
    let degraded = (!available).then_some("voice_provider_unavailable");
    let tts_models: Vec<serde_json::Value> = runtime
        .tts_catalog()
        .iter()
        .map(|entry| {
            serde_json::json!({
                "id": entry.id,
                "voice": entry.speaker,
                "provider": entry.provider,
                "default": entry.is_default,
            })
        })
        .collect();
    json_response(
        StatusCode::OK,
        serde_json::json!({
            "runtimeAvailable": available,
            "ttsAvailable": speakable,
            "buildVersion": env!("CARGO_PKG_VERSION"),
            "ttsModels": tts_models,
            "defaultTtsModel": runtime.default_tts_id(),
            "defaultVoice": runtime.default_voice(),
            "idleTimeoutSec": state.voice_timeouts.idle.as_secs(),
            "sessionTimeoutSec": state.voice_timeouts.session.as_secs(),
            "warmupTimeoutSec": state.voice_timeouts.warmup.as_secs(),
            "metrics": metrics,
            "degraded": degraded,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tts_body_requires_text() {
        assert!(parse_tts_body(&Bytes::from_static(b"{}")).is_err());
        assert!(parse_tts_body(&Bytes::from_static(b"{\"text\":\"   \"}")).is_err());
    }

    #[test]
    fn tts_body_reads_text_and_optional_model() {
        let request = parse_tts_body(&Bytes::from_static(
            b"{\"text\":\"\xe4\xbd\xa0\xe5\xa5\xbd\",\"model\":\"doubao-tts\"}",
        ))
        .expect("合法请求");
        assert_eq!(request.model.as_deref(), Some("doubao-tts"));
        assert_eq!(request.text, "你好");
    }

    #[test]
    fn tts_body_accepts_plain_text() {
        let request = parse_tts_body(&Bytes::from_static(
            b"{\"text\":\"\xe4\xbd\xa0\xe5\xa5\xbd\"}",
        ))
        .expect("合法请求");
        assert!(request.model.is_none());
    }

    #[test]
    fn tts_body_rejects_oversize() {
        let long = "好".repeat(4_001);
        let body = format!("{{\"text\":\"{long}\"}}");
        assert!(parse_tts_body(&Bytes::from(body)).is_err());
    }

    #[test]
    fn cue_text_handles_known_and_unknown_kinds() {
        assert_eq!(cue_text("ack"), Some("嗯，我在听"));
        assert_eq!(cue_text("thinking"), Some("稍等，我处理一下"));
        assert!(cue_text("nope").is_none());
    }

    #[test]
    fn provider_unavailable_message_comes_from_the_failure_table() {
        let failure = VoiceFailure::ProviderUnavailable;
        assert_eq!(failure.code(), "provider_unavailable");
        assert!(!failure.user_message().is_ascii());
    }

    #[test]
    fn synthesis_failure_maps_to_a_stable_code() {
        let failure = VoiceFailure::TtsFailed;
        assert_eq!(failure.code(), "tts_failed");
        assert!(!failure.user_message().is_ascii());
    }
}

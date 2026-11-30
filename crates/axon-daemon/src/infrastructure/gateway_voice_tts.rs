//! 朗读合成与音色查询：`/api/v1/voice/tts`、`/cue`、`/preview`、`/presets`、`/status`。
//!
//! 合成由云端提供方（火山引擎与阿里百炼双向流式 WebSocket 通道）承担，按 `[voice]` 配置
//! 动态调度并在收到配置或密钥变更时热生效；桌面端的 `accept: audio/wav` 与 `read_to_vec`
//! 保持既定契约。
//!
//! 没有合成渠道时如实回 `409 provider_unavailable`，不假装就绪、也不产出静音占位；
//! 音色清单与运行态读数均由当前生效的 `[voice]` 配置实时投影。

use super::GatewayHttpState;
use super::gateway_http_response::bearer;
use super::gateway_voice_provider::{PresetLookup, VoiceTtsConfig};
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
/// 试听句：中性短句，方便判断音色与语速效果。
const PREVIEW_TEXT: &str = "你好，这是当前配置的语音合成试听效果。";

/// `POST /api/v1/voice/tts`：用默认或指定语音产品合成一段朗读音频。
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
    synth_response(&state, request.preset_id.as_deref(), &request.text).await
}

/// 统一短提示语文案。
fn cue_text(kind: &str) -> Option<&'static str> {
    match kind {
        "ack" => Some("嗯，我在听"),
        "thinking" => Some("稍等，我想一下"),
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
    let preset_id = value.get("presetId").and_then(|value| value.as_str());
    synth_response(&state, preset_id, text).await
}

/// `GET /api/v1/voice/presets`：列出当前 `[voice]` 段里凭据齐全的 TTS 音色清单。
pub(super) async fn voice_presets(
    State(state): State<Arc<GatewayHttpState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if !authorize(&state, &headers, &uri) {
        return unauthorized_json();
    }
    let runtime = state.voice_runtime.snapshot();
    let items: Vec<serde_json::Value> = runtime
        .tts_catalog()
        .iter()
        .map(|entry| {
            serde_json::json!({
                "id": entry.id,
                "name": entry.name,
                "speaker": entry.speaker,
                "provider": entry.provider,
                "available": true,
                "default": entry.is_default,
            })
        })
        .collect();
    json_response(StatusCode::OK, serde_json::json!({ "presets": items }))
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

/// 按当前运行态与可选 `presetId` 分派到对应供应商双向流式 TTS 并按 WAV 下发。
async fn synth_response(state: &GatewayHttpState, preset_id: Option<&str>, text: &str) -> Response {
    let runtime = state.voice_runtime.snapshot();
    let config = match runtime.tts_for_preset(preset_id) {
        PresetLookup::Found(config) => config,
        PresetLookup::Unavailable => return provider_unavailable_response(),
        PresetLookup::Unknown => {
            return json_response(
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error":"unknown_preset"}),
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

/// 合成提供方未接入：三个合成接口的统一回执，文案只有一处来源。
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
    /// 可选目标产品名或音色标识；空表示用排序第一的默认 TTS。
    preset_id: Option<String>,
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
    let preset = value
        .get("presetId")
        .and_then(|value| value.as_str())
        .map(str::to_owned);
    Ok(TtsRequest {
        text: text.to_owned(),
        preset_id: preset,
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
    let preset_ids: Vec<&str> = runtime
        .tts_catalog()
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    json_response(
        StatusCode::OK,
        serde_json::json!({
            "runtimeAvailable": available,
            "ttsAvailable": speakable,
            "buildVersion": env!("CARGO_PKG_VERSION"),
            "presetIds": preset_ids,
            "defaultPreset": runtime.default_tts_id(),
            "presets": preset_ids.len(),
            "idleTimeoutSec": state.voice_timeouts.idle.as_secs(),
            "sessionTimeoutSec": state.voice_timeouts.session.as_secs(),
            "warmupTimeoutSec": state.voice_timeouts.warmup.as_secs(),
            "metrics": metrics,
            "degraded": degraded,
        }),
    )
}

/// `POST /api/v1/voice/preview`：用默认或指定语音产品合成一句试听。
pub(super) async fn voice_preview(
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
    let preset_id = value.get("presetId").and_then(|value| value.as_str());
    synth_response(&state, preset_id, PREVIEW_TEXT).await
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
    fn tts_body_reads_text_and_preset() {
        let request = parse_tts_body(&Bytes::from_static(
            b"{\"text\":\"\xe4\xbd\xa0\xe5\xa5\xbd\",\"presetId\":\"doubao-tts\"}",
        ))
        .expect("合法请求");
        assert_eq!(request.preset_id.as_deref(), Some("doubao-tts"));
        assert_eq!(request.text, "你好");
    }

    #[test]
    fn tts_body_accepts_plain_text() {
        let request = parse_tts_body(&Bytes::from_static(
            b"{\"text\":\"\xe4\xbd\xa0\xe5\xa5\xbd\"}",
        ))
        .expect("合法请求");
        assert!(request.preset_id.is_none());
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
        assert_eq!(cue_text("thinking"), Some("稍等，我想一下"));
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

//! 用户层 `[voice]` 段 → daemon 语音运行参数的映射。
//!
//! 只做字段搬运、火山端点/Resource-Id 归一与凭据解析，不做隐式兜底：
//! 缺凭据的能力一律留空，由 daemon 如实报 `provider_unavailable`。

use axon_config::voice::{
    VOICE_ROLE_ASR, VOICE_ROLE_TTS, VoiceChannelConfig, VoiceConfig, resolve_voice_endpoint,
    resolve_voice_resource_id,
};
use axon_daemon::{VoiceRuntime, VolcAsrConfig, VolcTtsConfig};
use std::path::Path;

/// 默认转写语言：与协议缺省一致。
const DEFAULT_LANGUAGE: &str = "zh";

/// 把 `[voice]` 段映射成运行参数。
///
/// `axon_root` 只用于定位 `SOUL.md`：语音人格从那份文件抽茧，`[voice]` 段
/// 不承载人格文本，避免出现第二份可漂移的真源。
#[must_use]
pub fn voice_runtime_from_config(voice: &VoiceConfig, axon_root: &Path) -> VoiceRuntime {
    VoiceRuntime::new(None, tts_config(voice), asr_config(voice))
        .with_soul(axon_root.join("SOUL.md"))
}

/// 解析渠道凭据：直填优先，其次按环境变量名取，最后读凭据库。
fn credential(channel: &VoiceChannelConfig) -> Option<String> {
    channel.api_key.clone().or_else(|| {
        channel
            .api_key_env
            .as_deref()
            .and_then(|name| {
                axon_config::provider_credential(name).or_else(|| std::env::var(name).ok())
            })
            .filter(|value| !value.trim().is_empty())
    })
}

/// 渠道的完整 WS 地址：显式 `websocket_url` 优先，否则用 `base_url`；
/// 火山引擎只填根域名时按角色自动补齐默认流式端点，填完整路径时原样保留。
fn endpoint_of(channel: &VoiceChannelConfig, role: &str) -> Option<String> {
    let base = channel
        .websocket_url
        .clone()
        .unwrap_or_else(|| channel.base_url.clone());
    if base.trim().is_empty() {
        return None;
    }
    Some(resolve_voice_endpoint(&channel.protocol, &base, role))
}

/// 合成渠道：`tts` 角色，按渠道/模型的优先级与权重取第一个凭据齐全的候选。
///
/// `id` 同时接受产品名（如 `doubao-seed-tts-2.0`）与上游资源标识（如 `seed-tts-2.0`），
/// 在此处归一为上游协议所需的 Resource-Id。
fn tts_config(voice: &VoiceConfig) -> Option<VolcTtsConfig> {
    voice
        .ranked_models(VOICE_ROLE_TTS)
        .into_iter()
        .find_map(|(model, channel)| {
            let api_key = credential(channel)?;
            let endpoint = endpoint_of(channel, VOICE_ROLE_TTS)?;
            let resource_id = resolve_voice_resource_id(&channel.protocol, &model.id);
            Some(VolcTtsConfig {
                endpoint,
                api_key,
                resource_id,
                speaker: model.voice.clone(),
                speech_rate: model.speech_rate,
            })
        })
}

/// 识别渠道：`asr` 角色，按渠道/模型的优先级与权重取第一个凭据齐全的候选。
///
/// `id` 同时接受产品名（如 `doubao-seed-asr-2.0`）与上游资源标识（如 `volc.seedasr.sauc.duration`），
/// 在此处归一为上游协议所需的 Resource-Id。
fn asr_config(voice: &VoiceConfig) -> Option<VolcAsrConfig> {
    voice
        .ranked_models(VOICE_ROLE_ASR)
        .into_iter()
        .find_map(|(model, channel)| {
            let api_key = credential(channel)?;
            let endpoint = endpoint_of(channel, VOICE_ROLE_ASR)?;
            let resource_id = resolve_voice_resource_id(&channel.protocol, &model.id);
            let display_model = if resource_id != model.id.trim() {
                model.id.trim()
            } else {
                ""
            };
            Some(VolcAsrConfig::new(
                endpoint,
                api_key,
                resource_id,
                display_model,
                DEFAULT_LANGUAGE,
            ))
        })
}

#[cfg(test)]
mod tests {
    use axon_config::voice::{
        VOICE_ROLE_ASR, VOICE_ROLE_TTS, VoiceChannelConfig, VoiceConfig, VoiceModelConfig,
    };
    use axon_daemon::VoiceRuntime;

    fn voice_runtime_from_config(voice: &VoiceConfig) -> VoiceRuntime {
        super::voice_runtime_from_config(voice, std::path::Path::new("."))
    }

    fn channel(name: &str) -> VoiceChannelConfig {
        VoiceChannelConfig {
            name: name.to_owned(),
            api_key: Some("key".to_owned()),
            base_url: "wss://example.invalid/voice".to_owned(),
            ..VoiceChannelConfig::default()
        }
    }

    #[test]
    fn empty_config_yields_no_capability() {
        let runtime = voice_runtime_from_config(&VoiceConfig::default());
        assert!(runtime.realtime().is_none());
        assert!(runtime.tts().is_none());
        assert!(runtime.asr().is_none());
    }

    #[test]
    fn tts_role_maps_into_tts_config() {
        let voice = VoiceConfig {
            channels: vec![channel("volc-tts")],
            models: vec![VoiceModelConfig {
                name: "volc-tts-seed20".to_owned(),
                channel: "volc-tts".to_owned(),
                id: "seed-tts-2.0".to_owned(),
                role: VOICE_ROLE_TTS.to_owned(),
                voice: "zh_female_shuangkuaisisi_uranus_bigtts".to_owned(),
                speech_rate: 20,
                ..VoiceModelConfig::default()
            }],
        };
        let runtime = voice_runtime_from_config(&voice);
        let tts = runtime.tts().expect("合成渠道必须装配出来");
        assert_eq!(tts.resource_id, "seed-tts-2.0");
        assert_eq!(tts.speech_rate, 20);
        assert_eq!(tts.endpoint, "wss://example.invalid/voice");
        assert!(runtime.realtime().is_none());
    }

    #[test]
    fn missing_credential_leaves_the_capability_empty() {
        let mut plain = channel("no-key");
        plain.api_key = None;
        let voice = VoiceConfig {
            channels: vec![plain],
            models: vec![VoiceModelConfig {
                name: "volc-tts".to_owned(),
                channel: "no-key".to_owned(),
                id: "seed-tts-2.0".to_owned(),
                role: VOICE_ROLE_TTS.to_owned(),
                voice: "speaker".to_owned(),
                ..VoiceModelConfig::default()
            }],
        };
        assert!(
            voice_runtime_from_config(&voice).tts().is_none(),
            "没有凭据就不能装配，交给 daemon 报不可用"
        );
    }

    #[test]
    fn asr_role_maps_into_asr_config() {
        let voice = VoiceConfig {
            channels: vec![channel("volc-asr")],
            models: vec![VoiceModelConfig {
                name: "volc-asr-seed20".to_owned(),
                channel: "volc-asr".to_owned(),
                id: "volc.seedasr.sauc.duration".to_owned(),
                role: VOICE_ROLE_ASR.to_owned(),
                ..VoiceModelConfig::default()
            }],
        };
        let runtime = voice_runtime_from_config(&voice);
        let asr = runtime.asr().expect("识别渠道必须装配出来");
        assert_eq!(asr.resource_id, "volc.seedasr.sauc.duration");
        assert_eq!(asr.endpoint, "wss://example.invalid/voice");
        assert_eq!(asr.language, "zh");
        assert!(runtime.realtime().is_none());
    }

    #[test]
    fn single_volc_channel_with_origin_url_serves_both_tts_and_asr() {
        let voice = VoiceConfig {
            channels: vec![VoiceChannelConfig {
                name: "volcengine".to_owned(),
                protocol: axon_config::PROVIDER_PROTOCOL_VOLCENGINE_ARK_MULTIMODAL.to_owned(),
                base_url: "wss://openspeech.bytedance.com".to_owned(),
                api_key: Some("ark-secret".to_owned()),
                ..VoiceChannelConfig::default()
            }],
            models: vec![
                VoiceModelConfig {
                    name: "doubao-seed-tts-2.0".to_owned(),
                    channel: "volcengine".to_owned(),
                    id: "doubao-seed-tts-2.0".to_owned(),
                    role: VOICE_ROLE_TTS.to_owned(),
                    voice: "zh_female_shuangkuaisisi_uranus_bigtts".to_owned(),
                    speech_rate: 10,
                    ..VoiceModelConfig::default()
                },
                VoiceModelConfig {
                    name: "doubao-seed-asr-2.0".to_owned(),
                    channel: "volcengine".to_owned(),
                    id: "doubao-seed-asr-2.0".to_owned(),
                    role: VOICE_ROLE_ASR.to_owned(),
                    ..VoiceModelConfig::default()
                },
            ],
        };
        let runtime = voice_runtime_from_config(&voice);
        let tts = runtime.tts().expect("单渠道应同时装配 TTS");
        assert_eq!(
            tts.endpoint,
            "wss://openspeech.bytedance.com/api/v3/plan/tts/unidirectional/stream"
        );
        assert_eq!(tts.resource_id, "seed-tts-2.0");
        assert_eq!(tts.speaker, "zh_female_shuangkuaisisi_uranus_bigtts");

        let asr = runtime.asr().expect("单渠道应同时装配 ASR");
        assert_eq!(
            asr.endpoint,
            "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_nostream"
        );
        assert_eq!(asr.resource_id, "volc.seedasr.sauc.duration");
        assert_eq!(asr.model, "doubao-seed-asr-2.0");
    }
}

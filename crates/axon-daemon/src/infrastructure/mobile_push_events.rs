//! 移动端推送事件提取、深度链接生成与隐私文案格式化。

use axon_session::SessionEventRecord;
use serde_json::Value;
use url::Url;

use crate::infrastructure::mobile_push_store::PushPrivacyMode;

const SUMMARY_MAX_CHARS: usize = 96;

#[derive(Debug, Clone)]
pub(super) struct PushNoticeCandidate {
    pub(super) notice_id: String,
    pub(super) kind: &'static str,
    pub(super) session_id: String,
    pub(super) turn_id: String,
    pub(super) interaction_id: String,
    pub(super) deep_link: String,
    pub(super) title: String,
    pub(super) redacted_body: &'static str,
    pub(super) summary_raw: String,
}

pub(super) fn format_notice_body(
    privacy: PushPrivacyMode,
    candidate: &PushNoticeCandidate,
) -> String {
    match privacy {
        PushPrivacyMode::Redacted => candidate.redacted_body.to_owned(),
        PushPrivacyMode::Summary => {
            let compact = compact_summary(&candidate.summary_raw);
            if compact.is_empty() {
                candidate.redacted_body.to_owned()
            } else {
                compact
            }
        }
    }
}

fn compact_summary(raw: &str) -> String {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let head: String = chars.by_ref().take(SUMMARY_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

pub(super) fn extract_push_candidate(event: &SessionEventRecord) -> Option<PushNoticeCandidate> {
    let payload: Value = serde_json::from_str(&event.payload_json).ok()?;
    let session_id = event.session_id.as_str().to_owned();
    if event.event_type == "turn_completed" {
        let status = payload
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("completed");
        if !matches!(status, "completed" | "failed" | "interrupted") {
            return None;
        }
        let interaction_id = payload
            .get("interactionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let turn_id = payload
            .get("turnId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let response = payload
            .get("response")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        return Some(build_turn_candidate(
            &session_id,
            &interaction_id,
            &turn_id,
            event.sequence,
            status,
            response,
        ));
    }

    if event.event_type != "wire_event" {
        return None;
    }
    let kind = payload.get("kind")?;
    let kind_type = kind.get("type").and_then(Value::as_str)?;
    // 不在此处监听 `turnLifecycle`：多工具回合会在每段流结束时产出
    // `StreamingCompleted`（regularTurn + completed），误触发或占位去重会吞掉
    // 真正携带完整摘要的 `turn_completed`。
    if kind_type == "userQuestion" {
        let inner = kind.get("payload")?;
        let status = inner.get("status").and_then(Value::as_str)?;
        if !matches!(status, "pending" | "suspended") {
            return None;
        }
        let call_id = inner
            .get("callId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())?
            .to_owned();
        let interaction_id = payload
            .get("interactionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let question_text = inner
            .get("questions")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("question"))
            .and_then(Value::as_str)
            .or_else(|| inner.get("handoff").and_then(Value::as_str))
            .unwrap_or_default()
            .to_owned();
        let deep_link = build_deep_link(&session_id, &interaction_id, "", &call_id);
        let (kind_tag, title, redacted_body) = if status == "suspended" {
            (
                "question_suspended",
                "Axon 任务已挂起，等待回复",
                "任务已挂起并等待你的回复，点击回到会话处理。",
            )
        } else {
            (
                "question_pending",
                "Axon 需要你的回复",
                "当前回合等待确认后继续，点击回到会话回答。",
            )
        };
        return Some(PushNoticeCandidate {
            notice_id: format!("question:{session_id}:{call_id}:{status}"),
            kind: kind_tag,
            session_id,
            turn_id: String::new(),
            interaction_id,
            deep_link,
            title: title.to_owned(),
            redacted_body,
            summary_raw: question_text,
        });
    }

    None
}

fn build_turn_candidate(
    session_id: &str,
    interaction_id: &str,
    turn_id: &str,
    sequence: u64,
    status: &str,
    response: String,
) -> PushNoticeCandidate {
    let key_part = if !interaction_id.is_empty() {
        interaction_id.to_owned()
    } else if !turn_id.is_empty() {
        turn_id.to_owned()
    } else {
        sequence.to_string()
    };
    let (kind, title, redacted_body) = match status {
        "failed" => (
            "turn_failed",
            "Axon 任务执行失败",
            "本轮执行失败，请回到会话查看详情。",
        ),
        "interrupted" => (
            "turn_interrupted",
            "Axon 任务已中断",
            "本轮已中断，请回到会话查看状态。",
        ),
        _ => (
            "turn_completed",
            "Axon 任务完成",
            "本轮任务已有结果，点击回到会话查看。",
        ),
    };
    PushNoticeCandidate {
        notice_id: format!("turn:{session_id}:{key_part}:{status}"),
        kind,
        session_id: session_id.to_owned(),
        turn_id: turn_id.to_owned(),
        interaction_id: interaction_id.to_owned(),
        deep_link: build_deep_link(session_id, interaction_id, turn_id, ""),
        title: title.to_owned(),
        redacted_body,
        summary_raw: response,
    }
}

fn build_deep_link(session_id: &str, interaction_id: &str, turn_id: &str, call_id: &str) -> String {
    let mut url = Url::parse("axon://session").expect("valid static base scheme");
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.push(session_id);
    }
    {
        let mut query = url.query_pairs_mut();
        if !interaction_id.is_empty() {
            query.append_pair("interactionId", interaction_id);
        }
        if !turn_id.is_empty() {
            query.append_pair("turnId", turn_id);
        }
        if !call_id.is_empty() {
            query.append_pair("callId", call_id);
        }
    }
    if url.query().is_some_and(str::is_empty) {
        url.set_query(None);
    }
    url.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_domain::DaemonSessionId;
    use serde_json::json;

    #[test]
    fn privacy_mode_redacted_hides_response_and_summary_truncates() {
        let candidate = extract_push_candidate(&SessionEventRecord {
            session_id: DaemonSessionId::new("sess-1").unwrap(),
            sequence: 10,
            generation: "gen-1".to_owned(),
            event_type: "turn_completed".to_owned(),
            payload_json: json!({
                "interactionId": "int-9",
                "status": "completed",
                "response": "机密代码分析结果：已经完成了全量迁移与检查。"
            })
            .to_string(),
            emitted_at_ms: 1,
        })
        .unwrap();

        assert_eq!(candidate.notice_id, "turn:sess-1:int-9:completed");
        assert_eq!(
            candidate.deep_link,
            "axon://session/sess-1?interactionId=int-9"
        );

        let redacted = format_notice_body(PushPrivacyMode::Redacted, &candidate);
        assert!(!redacted.contains("机密"));
        let summary = format_notice_body(PushPrivacyMode::Summary, &candidate);
        assert!(summary.contains("机密代码分析结果"));
    }

    #[test]
    fn ignores_mid_turn_streaming_completed_lifecycle_events() {
        let lifecycle = SessionEventRecord {
            session_id: DaemonSessionId::new("sess-1").unwrap(),
            sequence: 11,
            generation: "gen-1".to_owned(),
            event_type: "wire_event".to_owned(),
            payload_json: json!({
                "interactionId": "int-10",
                "kind": {
                    "type": "turnLifecycle",
                    "payload": {
                        "phase": "regularTurn",
                        "kind": "StreamingCompleted",
                        "status": "completed",
                        "turnId": "turn-10"
                    }
                }
            })
            .to_string(),
            emitted_at_ms: 2,
        };
        assert!(extract_push_candidate(&lifecycle).is_none());
    }
}

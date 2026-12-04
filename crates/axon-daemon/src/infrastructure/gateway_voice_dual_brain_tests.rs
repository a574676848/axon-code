//! 语音双脑闭环测试：前脑快答与轻量气泡、handoff 后台派单与安全插话、
//! 打断与显式取消隔离、口头问答作答、工作区单会话互斥锁、M3 回退。

use super::VoiceTimeouts;
use super::gateway_voice_worker::{BoxedTransport, HostLauncher};
use super::test_support::{RecordingIngress, TEST_AUTH_TOKEN, TestServer};
use super::voice_front_brain::{
    FrontBrainRequest, FrontBrainToolCall, FrontBrainTurnOutput, TOOL_ANSWER_QUESTION,
    TOOL_CANCEL_HANDOFF, TOOL_HANDOFF_TO_AGENT, VoiceFrontBrain, VoiceSessionControl,
};
use crate::infrastructure::gateway_kernel::GatewayEvent;
use axon_voice_bridge::axon_voice_protocol::{
    AudioEnd, Control, Final, Frame, Heartbeat, Warm, decode_frame,
};
use axon_voice_bridge::{HostTransport, TransportError};
use futures_util::{SinkExt, StreamExt};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct ScriptedHost {
    next_seq: AtomicU32,
    reply_tx: std::sync::mpsc::Sender<Frame>,
    replies: std::sync::mpsc::Receiver<Frame>,
}

impl ScriptedHost {
    fn reply(&self, frame: Frame) {
        let _ = self.reply_tx.send(frame);
    }
}

impl HostTransport for ScriptedHost {
    fn send_control(&mut self, control: &Control) -> Result<(), TransportError> {
        match control {
            Control::Warmup(_) => self.reply(Frame::Control(Control::Warm(Warm {
                family: "asr".to_owned(),
                model: "demo".to_owned(),
                rtf_p50: 0.2,
                rss_kb: 0,
            }))),
            Control::SessionStart(_) => self.reply(Frame::Control(Control::Heartbeat(Heartbeat {
                pid: 1,
                rss_kb: 0,
                model_state: "warm".to_owned(),
                queue_in: 0,
                queue_out: 0,
            }))),
            Control::Speak(speak) => self.reply(Frame::AudioOut {
                epoch: speak.epoch,
                seq: speak.seq,
                audio: vec![0x11, u8::try_from(speak.seq).unwrap_or(0), 0x22, 0x33],
            }),
            Control::SpeakFinish(finish) => {
                self.reply(Frame::Control(Control::AudioEnd(AudioEnd {
                    epoch: finish.epoch,
                })));
            }
            Control::Close => self.reply(Frame::Control(Control::Closed)),
            _ => {}
        }
        Ok(())
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        let frame =
            decode_frame(bytes).map_err(|error| TransportError::Write(error.to_string()))?;
        if matches!(frame, Frame::AudioIn(_)) {
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            self.reply(Frame::Control(Control::Final(Final {
                utterance_seq: seq,
                text: format!("语音句-{seq}"),
                start_ms: 0,
                end_ms: 10,
                finalize_ms: 20,
            })));
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Frame, TransportError> {
        self.replies
            .recv_timeout(timeout)
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => TransportError::Timeout,
                std::sync::mpsc::RecvTimeoutError::Disconnected => TransportError::Closed,
            })
    }

    fn heartbeat_ok(&self, _now: Instant) -> bool {
        true
    }

    fn alive(&mut self) -> bool {
        true
    }

    fn terminate(&mut self) -> Option<i32> {
        None
    }

    fn shutdown(&mut self) {
        self.reply(Frame::Control(Control::Closed));
    }
}

fn scripted_host() -> HostLauncher {
    Arc::new(|| {
        let (reply_tx, replies) = std::sync::mpsc::channel();
        Ok(Box::new(ScriptedHost {
            next_seq: AtomicU32::new(1),
            reply_tx,
            replies,
        }) as BoxedTransport)
    })
}

enum ScriptedAction {
    Reply {
        deltas: Vec<&'static str>,
        tool_calls: Vec<FrontBrainToolCall>,
    },
    WaitCancel,
}

struct ScriptedFrontBrain {
    available: AtomicBool,
    actions: Mutex<VecDeque<ScriptedAction>>,
    requests: Mutex<Vec<String>>,
}

impl ScriptedFrontBrain {
    fn new(available: bool, actions: Vec<ScriptedAction>) -> Arc<Self> {
        Arc::new(Self {
            available: AtomicBool::new(available),
            actions: Mutex::new(VecDeque::from(actions)),
            requests: Mutex::new(Vec::new()),
        })
    }
}

impl VoiceFrontBrain for ScriptedFrontBrain {
    fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    fn stream_turn(
        &self,
        request: FrontBrainRequest,
        mut on_delta: Box<dyn FnMut(&str) + Send>,
    ) -> Result<FrontBrainTurnOutput, String> {
        self.requests
            .lock()
            .unwrap()
            .push(request.user_utterance.clone());
        let action = self
            .actions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ScriptedAction::Reply {
                deltas: vec!["明白。"],
                tool_calls: Vec::new(),
            });
        match action {
            ScriptedAction::Reply { deltas, tool_calls } => {
                let mut spoken = String::new();
                for delta in deltas {
                    spoken.push_str(delta);
                    on_delta(delta);
                }
                Ok(FrontBrainTurnOutput {
                    spoken_text: spoken,
                    tool_calls,
                    model_used: "front-mini".to_owned(),
                    ttft_ms: Some(15),
                })
            }
            ScriptedAction::WaitCancel => {
                let start = Instant::now();
                while !request.cancel.load(Ordering::Acquire)
                    && start.elapsed() < Duration::from_secs(5)
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err("已取消".to_owned())
            }
        }
    }
}

#[derive(Default)]
struct RecordingSessionControl {
    cancelled_sessions: Mutex<Vec<String>>,
    answered: Mutex<Vec<(String, Option<String>, String)>>,
}

impl VoiceSessionControl for RecordingSessionControl {
    fn cancel_active_turn(&self, session_id: &str) -> Result<bool, String> {
        self.cancelled_sessions
            .lock()
            .unwrap()
            .push(session_id.to_owned());
        Ok(true)
    }

    fn answer_question(
        &self,
        session_id: &str,
        call_id: Option<&str>,
        answer_text: &str,
    ) -> Result<String, String> {
        let cid = call_id.unwrap_or("call-auto").to_owned();
        self.answered.lock().unwrap().push((
            session_id.to_owned(),
            call_id.map(str::to_owned),
            answer_text.to_owned(),
        ));
        Ok(cid)
    }
}

fn test_timeouts() -> VoiceTimeouts {
    VoiceTimeouts {
        idle: Duration::from_secs(30),
        session: Duration::from_secs(30),
        warmup: Duration::from_secs(5),
        drained: Duration::from_millis(400),
    }
}

fn session_id() -> &'static str {
    "01J8XQ7K3M4N5P6Q7R8S9T0V1W"
}

async fn next_message(socket: &mut Socket) -> Message {
    tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .expect("等待帧超时")
        .expect("连接不应提前结束")
        .expect("帧应可读")
}

async fn next_json_matching<F>(socket: &mut Socket, mut pred: F) -> serde_json::Value
where
    F: FnMut(&serde_json::Value) -> bool,
{
    for _ in 0..80 {
        if let Message::Text(text) = next_message(socket).await {
            let value: serde_json::Value = serde_json::from_str(&text).expect("合法 JSON");
            if pred(&value) {
                return value;
            }
        }
    }
    panic!("未等到匹配的控制帧");
}

async fn connect_start(
    server: &TestServer,
    workspace_id: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> (Socket, serde_json::Value) {
    let url = format!(
        "ws://{}/api/v1/voice?api_token={TEST_AUTH_TOKEN}",
        server.address
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("WS 握手成功");
    let _ready = next_json_matching(&mut socket, |v| v["type"] == "ready").await;
    let mut start = serde_json::json!({
        "type": "start",
        "protocolVersion": 1,
        "clientSessionId": "c-dual",
        "workspaceId": workspace_id,
        "replyDestination": "desktop",
        "sessionId": session_id(),
        "mode": "full_duplex",
        "lang": "zh",
        "tts": true,
    });
    if let Some(m) = model {
        start["model"] = serde_json::Value::String(m.to_owned());
    }
    if let Some(e) = effort {
        start["reasoningEffort"] = serde_json::Value::String(e.to_owned());
    }
    socket
        .send(Message::Text(start.to_string().into()))
        .await
        .expect("发送 start");
    let first = next_json_matching(&mut socket, |v| {
        v["type"] == "state" || v["type"] == "error"
    })
    .await;
    (socket, first)
}

async fn send_audio_frame(socket: &mut Socket) {
    socket
        .send(Message::Binary(vec![0x01, 0, 0, 0, 0].into()))
        .await
        .expect("发送音频");
}

async fn drain_epoch(socket: &mut Socket, epoch: u64) {
    let _stop = next_json_matching(socket, |v| v["type"] == "stopAudio").await;
    let drained = serde_json::json!({ "type": "playbackDrained", "epoch": epoch });
    socket
        .send(Message::Text(drained.to_string().into()))
        .await
        .expect("发送 playbackDrained");
    let state = next_json_matching(socket, |v| {
        v["type"] == "state" && v["phase"] == "listening"
    })
    .await;
    assert_eq!(state["phase"], "listening");
}

#[tokio::test]
async fn direct_front_brain_reply_streams_deltas_without_backend_dispatch() {
    let ingress = RecordingIngress::idle();
    let front_brain = ScriptedFrontBrain::new(
        true,
        vec![ScriptedAction::Reply {
            deltas: vec!["你好，", "直接为你回答。"],
            tool_calls: Vec::new(),
        }],
    );
    let (server, _egress) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        test_timeouts(),
        scripted_host(),
        Some(front_brain),
        None,
    );
    let (mut socket, first) = connect_start(&server, "ws-direct", None, None).await;
    assert_eq!(first["phase"], "listening");

    send_audio_frame(&mut socket).await;
    let turn = next_json_matching(&mut socket, |v| v["type"] == "turn").await;
    assert!(turn.get("background").is_none());
    let epoch = turn["epoch"].as_u64().expect("epoch");
    drain_epoch(&mut socket, epoch).await;

    assert_eq!(ingress.submitted_count(), 0, "普通对话不得下发后台 Agent");
    assert_eq!(ingress.front_opened().len(), 1);
    assert_eq!(ingress.front_deltas().len(), 2);
    assert_eq!(ingress.front_completed().len(), 1);
}

#[tokio::test]
async fn handoff_dispatches_backend_with_voice_flag_and_announces_completion() {
    let ingress = RecordingIngress::idle();
    let front_brain = ScriptedFrontBrain::new(
        true,
        vec![
            ScriptedAction::Reply {
                deltas: vec!["好的，我转交主会话处理。"],
                tool_calls: vec![FrontBrainToolCall {
                    id: "call-h1".to_owned(),
                    name: TOOL_HANDOFF_TO_AGENT.to_owned(),
                    arguments: serde_json::json!({ "instruction": "运行全部单测" }),
                }],
            },
            ScriptedAction::Reply {
                deltas: vec!["主会话单测已经跑完了，全部通过。"],
                tool_calls: Vec::new(),
            },
        ],
    );
    let (server, egress) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        test_timeouts(),
        scripted_host(),
        Some(front_brain),
        None,
    );
    let (mut socket, _) =
        connect_start(&server, "ws-handoff", Some("gpt-5.4"), Some("medium")).await;

    send_audio_frame(&mut socket).await;
    let front_turn = next_json_matching(&mut socket, |v| {
        v["type"] == "turn" && v.get("background").is_none()
    })
    .await;
    let bg_turn = next_json_matching(&mut socket, |v| {
        v["type"] == "turn" && v["background"] == true
    })
    .await;
    assert_eq!(bg_turn["text"], "运行全部单测");

    let submitted = ingress.submitted();
    assert_eq!(submitted.len(), 1);
    assert!(submitted[0].voice);
    assert_eq!(submitted[0].client.as_deref(), Some("voice"));
    assert_eq!(submitted[0].model.as_deref(), Some("gpt-5.4"));
    assert_eq!(submitted[0].reasoning_effort.as_deref(), Some("medium"));

    drain_epoch(&mut socket, front_turn["epoch"].as_u64().expect("epoch")).await;

    // 等主会话事件订阅注册完毕再推进完成帧，触发 SafeAnnouncer 安全插话。
    tokio::time::sleep(Duration::from_millis(60)).await;
    egress.push(GatewayEvent {
        event_type: "turn_completed".to_owned(),
        payload_json: serde_json::json!({
            "interactionId": "interaction-1",
            "response": "120 passed",
        })
        .to_string(),
        cursor: None,
        replay: false,
    });

    let announce_turn = next_json_matching(&mut socket, |v| {
        v["type"] == "turn" && v.get("background").is_none()
    })
    .await;
    drain_epoch(&mut socket, announce_turn["epoch"].as_u64().expect("epoch")).await;
    assert_eq!(ingress.front_completed().len(), 2);
}

/// 等待会话取消真正落到 `cancelled_sessions`。
///
/// 取消由网关异步派发，用固定 sleep 当同步在整仓并发跑测试时不够用（机器被占满时
/// 60ms 窗口里事件还没派发到控制面），断言会随机拿到空列表。这里改成轮询到条件成立
/// 或超时；超时后仍由调用方的断言给出真实差异。
async fn wait_until_cancelled(control: &RecordingSessionControl, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if control.cancelled_sessions.lock().unwrap().as_slice() == [expected.to_owned()] {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn user_cancel_stops_only_front_brain_while_cancel_handoff_cancels_agent_run() {
    let ingress = RecordingIngress::idle();
    let control = Arc::new(RecordingSessionControl::default());
    let front_brain = ScriptedFrontBrain::new(
        true,
        vec![
            ScriptedAction::WaitCancel,
            ScriptedAction::Reply {
                deltas: vec!["已取消主会话委派。"],
                tool_calls: vec![FrontBrainToolCall {
                    id: "call-c1".to_owned(),
                    name: TOOL_CANCEL_HANDOFF.to_owned(),
                    arguments: serde_json::json!({}),
                }],
            },
        ],
    );
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        test_timeouts(),
        scripted_host(),
        Some(front_brain),
        Some(Arc::clone(&control) as Arc<dyn VoiceSessionControl>),
    );
    let (mut socket, _) = connect_start(&server, "ws-cancel", None, None).await;

    send_audio_frame(&mut socket).await;
    let first_turn = next_json_matching(&mut socket, |v| v["type"] == "turn").await;
    assert!(first_turn["epoch"].as_u64().is_some(), "首轮应分配 epoch");

    socket
        .send(Message::Text(
            serde_json::json!({ "type": "cancel", "reason": "user_cancel" })
                .to_string()
                .into(),
        ))
        .await
        .expect("发送 user_cancel");
    // 思考阶段尚无任何音频下发：打断直接回到聆听，没有需要回执的播放，因此不会有 stopAudio。
    let listening = next_json_matching(&mut socket, |v| {
        v["type"] == "state" && v["phase"] == "listening"
    })
    .await;
    assert_eq!(listening["phase"], "listening");
    assert!(
        control.cancelled_sessions.lock().unwrap().is_empty(),
        "普通打断绝不能调用 cancel_active_turn 中止主会话委派"
    );

    send_audio_frame(&mut socket).await;
    let second_turn = next_json_matching(&mut socket, |v| v["type"] == "turn").await;
    drain_epoch(&mut socket, second_turn["epoch"].as_u64().expect("epoch")).await;
    wait_until_cancelled(&control, session_id()).await;
    assert_eq!(
        control.cancelled_sessions.lock().unwrap().as_slice(),
        &[session_id().to_owned()]
    );
}

#[tokio::test]
async fn user_question_announces_then_spoken_answer_submits_tool() {
    let ingress = RecordingIngress::idle();
    let control = Arc::new(RecordingSessionControl::default());
    let front_brain = ScriptedFrontBrain::new(
        true,
        vec![
            ScriptedAction::Reply {
                deltas: vec!["正在处理。"],
                tool_calls: vec![FrontBrainToolCall {
                    id: "call-h".to_owned(),
                    name: TOOL_HANDOFF_TO_AGENT.to_owned(),
                    arguments: serde_json::json!({ "instruction": "清理目录" }),
                }],
            },
            ScriptedAction::Reply {
                deltas: vec!["后台想确认是否保留旧文件？"],
                tool_calls: Vec::new(),
            },
            ScriptedAction::Reply {
                deltas: vec!["好的，这就转达。"],
                tool_calls: vec![FrontBrainToolCall {
                    id: "call-a".to_owned(),
                    name: TOOL_ANSWER_QUESTION.to_owned(),
                    arguments: serde_json::json!({
                        "call_id": "call-42",
                        "answer": "保留旧文件",
                    }),
                }],
            },
        ],
    );
    let (server, egress) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        test_timeouts(),
        scripted_host(),
        Some(front_brain),
        Some(Arc::clone(&control) as Arc<dyn VoiceSessionControl>),
    );
    let (mut socket, _) = connect_start(&server, "ws-question", None, None).await;

    send_audio_frame(&mut socket).await;
    let first_turn = next_json_matching(&mut socket, |v| {
        v["type"] == "turn" && v.get("background").is_none()
    })
    .await;
    drain_epoch(&mut socket, first_turn["epoch"].as_u64().expect("epoch")).await;

    tokio::time::sleep(Duration::from_millis(60)).await;
    egress.push(GatewayEvent {
        event_type: "wire_event".to_owned(),
        payload_json: serde_json::json!({
            "kind": {
                "type": "userQuestion",
                "payload": {
                    "callId": "call-42",
                    "status": "pending",
                    "questions": [{ "id": "q1", "question": "是否保留旧文件？" }]
                }
            }
        })
        .to_string(),
        cursor: None,
        replay: false,
    });
    let question_turn = next_json_matching(&mut socket, |v| v["type"] == "turn").await;
    drain_epoch(&mut socket, question_turn["epoch"].as_u64().expect("epoch")).await;

    send_audio_frame(&mut socket).await;
    let answer_turn = next_json_matching(&mut socket, |v| v["type"] == "turn").await;
    drain_epoch(&mut socket, answer_turn["epoch"].as_u64().expect("epoch")).await;

    let answered = control.answered.lock().unwrap().clone();
    assert_eq!(answered.len(), 1);
    assert_eq!(answered[0].0, session_id());
    assert_eq!(answered[0].1.as_deref(), Some("call-42"));
    assert_eq!(answered[0].2, "保留旧文件");
}

#[tokio::test]
async fn workspace_lock_rejects_second_concurrent_session_until_first_closes() {
    let ingress = RecordingIngress::idle();
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        test_timeouts(),
        scripted_host(),
        None,
        None,
    );
    let (mut ws1, first1) = connect_start(&server, "ws-exclusive", None, None).await;
    assert_eq!(first1["phase"], "listening");

    let (mut ws2, first2) = connect_start(&server, "ws-exclusive", None, None).await;
    assert_eq!(first2["type"], "error");
    assert_eq!(first2["code"], "voice_busy");
    let _ = ws2.close(None).await;

    let _ = ws1.close(None).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    let (mut ws3, first3) = connect_start(&server, "ws-exclusive", None, None).await;
    assert_eq!(first3["phase"], "listening");
    let _ = ws3.close(None).await;
}

#[tokio::test]
async fn unavailable_front_brain_falls_back_to_m3_direct_submission() {
    let ingress = RecordingIngress::idle();
    let front_brain = ScriptedFrontBrain::new(false, Vec::new());
    let (server, _) = TestServer::start_dual_brain(
        Arc::clone(&ingress),
        test_timeouts(),
        scripted_host(),
        Some(front_brain),
        None,
    );
    let (mut socket, first) = connect_start(&server, "ws-fallback", None, None).await;
    assert_eq!(first["phase"], "listening");

    send_audio_frame(&mut socket).await;
    let turn = next_json_matching(&mut socket, |v| v["type"] == "turn").await;
    assert_eq!(turn["interactionId"], "interaction-1");
    assert_eq!(ingress.submitted_count(), 1);
    assert!(ingress.submitted()[0].voice);
    assert!(ingress.front_opened().is_empty());
}

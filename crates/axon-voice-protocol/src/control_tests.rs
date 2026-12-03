//! 控制消息编解码、未知字段拒绝与合法值校验单测。

use super::{
    AudioEnd, Cancel, Control, ErrorDetail, ErrorMsg, Final, Heartbeat, Hello, Partial, Ready,
    SessionEnd, SessionStart, Speak, SpeakFinish,
};
use crate::frame::FrameError;

fn hello() -> Control {
    Control::Hello(Hello {
        protocol: 1,
        build_commit: "abc".to_owned(),
        role: "daemon".to_owned(),
        pid: 42,
    })
}

#[test]
fn control_roundtrip_keeps_fields() {
    let frame = hello().encode().expect("编码应成功");
    assert_eq!(frame[0], crate::KIND_CONTROL);
    assert_eq!(
        crate::decode_frame(&frame).expect("解码应成功"),
        crate::Frame::Control(hello())
    );
}

#[test]
fn decode_rejects_unknown_field() {
    let payload = br#"{"type":"cancel","reason":"barge","extra":1}"#;
    assert!(matches!(
        Control::decode(payload),
        Err(FrameError::InvalidJson(_))
    ));
}

#[test]
fn decode_rejects_unknown_type() {
    assert!(matches!(
        Control::decode(br#"{"type":"nope"}"#),
        Err(FrameError::UnknownType(_))
    ));
}

#[test]
fn validation_rejects_bad_timestamps_text_and_zero_epoch() {
    let bad_order = Control::Final(Final {
        utterance_seq: 1,
        text: "好".to_owned(),
        start_ms: 20,
        end_ms: 10,
        finalize_ms: 30,
    });
    assert!(matches!(
        bad_order.validate(),
        Err(FrameError::InvalidValue {
            field: "timestamps"
        })
    ));

    let huge = Control::Partial(Partial {
        utterance_seq: 1,
        text: "好".repeat(4 * 1024 + 1),
    });
    assert!(matches!(
        huge.validate(),
        Err(FrameError::InvalidValue { field: "text" })
    ));

    let zero_finish = Control::SpeakFinish(SpeakFinish { epoch: 0 });
    assert!(matches!(
        zero_finish.validate(),
        Err(FrameError::InvalidValue { field: "epoch" })
    ));

    let zero_end = Control::AudioEnd(AudioEnd { epoch: 0 });
    assert!(matches!(
        zero_end.validate(),
        Err(FrameError::InvalidValue { field: "epoch" })
    ));
}

#[test]
fn fieldless_messages_reject_unknown_fields() {
    assert!(matches!(
        Control::decode(br#"{"type":"close","extra":1}"#),
        Err(FrameError::UnknownField(_))
    ));
    assert!(matches!(
        Control::decode(br#"{"type":"closed","extra":1}"#),
        Err(FrameError::UnknownField(_))
    ));
}

#[test]
fn oversized_payload_is_rejected() {
    let payload = vec![b' '; crate::MAX_FRAME_BYTES + 1];
    assert!(matches!(
        Control::decode(&payload),
        Err(FrameError::TooLarge { .. })
    ));
}

#[test]
fn every_control_variant_roundtrips() {
    let variants = vec![
        hello(),
        Control::Ready(Ready {
            protocol: 1,
            build_commit: "abc".to_owned(),
            host_version: "0.1.0".to_owned(),
        }),
        Control::SessionStart(SessionStart {
            session_id: "s".to_owned(),
            mode: "full_duplex".to_owned(),
            lang: "zh".to_owned(),
            hot_words: vec!["车道".to_owned()],
            sample_rate: 16_000,
        }),
        Control::SessionEnd(SessionEnd {
            session_id: "s".to_owned(),
            reason: "client_close".to_owned(),
        }),
        Control::Partial(Partial {
            utterance_seq: 1,
            text: "嗯".to_owned(),
        }),
        Control::Final(Final {
            utterance_seq: 1,
            text: "嗯".to_owned(),
            start_ms: 5,
            end_ms: 10,
            finalize_ms: 20,
        }),
        Control::Speak(Speak {
            turn_id: "t-1:1".to_owned(),
            epoch: 1,
            seq: 1,
            text: "你好。".to_owned(),
            style: None,
        }),
        Control::Speak(Speak {
            turn_id: "t-1:2".to_owned(),
            epoch: 2,
            seq: 1,
            text: "太好了！".to_owned(),
            style: Some("请用轻快愉悦的口吻回答".to_owned()),
        }),
        Control::SpeakFinish(SpeakFinish { epoch: 1 }),
        Control::AudioEnd(AudioEnd { epoch: 1 }),
        Control::Cancel(Cancel {
            reason: "barge".to_owned(),
        }),
        Control::Heartbeat(Heartbeat {
            pid: 1,
            rss_kb: 2,
            model_state: "warm".to_owned(),
            queue_in: 0,
            queue_out: 0,
        }),
        Control::Error(ErrorMsg {
            code: "model_missing".to_owned(),
            stage: "arming".to_owned(),
            retryable: true,
            detail: Some(ErrorDetail {
                family: Some("asr".to_owned()),
                ..ErrorDetail::default()
            }),
        }),
        Control::Close,
        Control::Closed,
    ];
    for control in variants {
        let frame = control.encode().expect("编码应成功");
        assert_eq!(
            crate::decode_frame(&frame).expect("解码应成功"),
            crate::Frame::Control(control.clone()),
            "{} 往返失败",
            control.type_name()
        );
    }
}

#[test]
fn speak_omits_absent_style_on_wire_and_keeps_present_style() {
    let plain = Control::Speak(Speak {
        turn_id: "t-1:1".to_owned(),
        epoch: 1,
        seq: 1,
        text: "你好。".to_owned(),
        style: None,
    })
    .encode()
    .expect("编码应成功");
    let plain_text = std::str::from_utf8(&plain).expect("UTF-8");
    assert!(
        !plain_text.contains("\"style\""),
        "无 style 时不得写入 JSON"
    );

    let styled = Control::Speak(Speak {
        turn_id: "t-1:2".to_owned(),
        epoch: 2,
        seq: 1,
        text: "收到！".to_owned(),
        style: Some("请用轻快口吻".to_owned()),
    })
    .encode()
    .expect("编码应成功");
    let styled_text = std::str::from_utf8(&styled).expect("UTF-8");
    assert!(styled_text.contains("\"style\":\"请用轻快口吻\""));
}

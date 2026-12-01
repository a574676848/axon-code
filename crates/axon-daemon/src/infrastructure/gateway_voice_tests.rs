//! `/api/v1/voice` 会话超时判定无 IO 单测。

use std::time::Duration;

use super::{VoiceTimeouts, timeout_stage};

#[test]
fn timeout_stage_covers_idle_and_session() {
    let timeouts = VoiceTimeouts::production();
    assert_eq!(
        timeout_stage(Duration::from_secs(30), true, None, &timeouts),
        Some("connect")
    );
    assert_eq!(
        timeout_stage(Duration::from_secs(45), false, None, &timeouts),
        None,
        "思考/播报阶段禁用 idle 超时，长思考与长播报不得被误杀"
    );
    assert_eq!(
        timeout_stage(
            Duration::ZERO,
            true,
            Some(Duration::from_secs(120)),
            &timeouts
        ),
        Some("listening")
    );
    assert_eq!(
        timeout_stage(
            Duration::from_secs(1),
            true,
            Some(Duration::from_secs(1)),
            &timeouts
        ),
        None
    );
}

#[test]
fn production_timeouts_match_the_contract() {
    let timeouts = VoiceTimeouts::production();
    assert_eq!(timeouts.idle, Duration::from_secs(30));
    assert_eq!(timeouts.session, Duration::from_secs(120));
    assert_eq!(timeouts.warmup, Duration::from_secs(10));
    assert_eq!(timeouts.drained, Duration::from_secs(10));
}

#[test]
fn injected_timeouts_are_honoured() {
    let timeouts = VoiceTimeouts {
        idle: Duration::from_millis(50),
        session: Duration::from_millis(80),
        warmup: Duration::from_millis(20),
        drained: Duration::from_millis(30),
    };
    assert_eq!(
        timeout_stage(Duration::from_millis(50), true, None, &timeouts),
        Some("connect")
    );
    assert_eq!(
        timeout_stage(
            Duration::ZERO,
            true,
            Some(Duration::from_millis(80)),
            &timeouts
        ),
        Some("listening")
    );
}

use super::*;

#[test]
fn online_notification_deduplicates_against_delivered_notice_ids_with_bounded_cap() {
    let mut state = NotificationState::default();
    assert!(!state.is_delivered("turn:s1:int-1:completed"));

    state.mark_delivered("turn:s1:int-1:completed");
    assert!(state.is_delivered("turn:s1:int-1:completed"));
    assert!(!state.should_emit_online_notification("turn:s1:int-1:completed"));

    assert!(state.should_emit_online_notification("turn:s1:int-2:completed"));
    assert!(!state.should_emit_online_notification("turn:s1:int-2:completed"));
    assert!(!state.should_emit_online_notification("   "));

    for index in 0..(DELIVERED_NOTICE_CAP + 5) {
        state.mark_delivered(&format!("cap-{index}"));
    }
    assert!(!state.is_delivered("cap-0"));
    assert!(state.is_delivered(&format!("cap-{}", DELIVERED_NOTICE_CAP + 4)));
}

#[test]
fn turn_notice_builds_matching_backend_notice_ids() {
    let completed = TurnNotice {
        id: "int-1".to_owned(),
        status: "completed".to_owned(),
        title: "本轮已完成".to_owned(),
        body: "结果".to_owned(),
    };
    assert_eq!(
        completed.notice_id("s1").as_deref(),
        Some("turn:s1:int-1:completed")
    );

    let question = TurnNotice {
        id: "call-1".to_owned(),
        status: "question_pending".to_owned(),
        title: "模型需要您的确认".to_owned(),
        body: "是否继续".to_owned(),
    };
    assert_eq!(
        question.notice_id("s1").as_deref(),
        Some("question:s1:call-1:pending")
    );
}

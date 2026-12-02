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

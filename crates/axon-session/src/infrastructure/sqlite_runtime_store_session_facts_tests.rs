//! 会话级事实投影：计划快照与作业清单的写入与合并。
//!
//! 固定三件事：计划只认序号最大的那一份（重放不会把新计划改回旧值）、作业的启动与收口
//! 合成同一行且旧序号不覆盖新终态、回填按日志真实序号补一次并明确标记。

use std::sync::atomic::{AtomicU64, Ordering};

use axon_domain::DaemonSessionId;

use super::SqliteRuntimeStore;
use crate::ports::RuntimeStore as _;

static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn fixture() -> (SqliteRuntimeStore, DaemonSessionId) {
    let directory = axon_test_support::test_temp_path(&format!(
        "session-facts-{}",
        FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let store = SqliteRuntimeStore::new(directory.join("runtime.sqlite3"));
    store.initialize().expect("初始化");
    let session_id = DaemonSessionId::new("session-session-facts").expect("session id");
    store
        .create_session(&session_id, ".", 10)
        .expect("create session");
    (store, session_id)
}

/// 一帧计划更新。
fn plan_event(title: &str, step: &str) -> (String, String) {
    (
        "wire_event".to_owned(),
        serde_json::json!({
            "interactionId": "interaction-facts",
            "kind": {
                "type": "planUpdate",
                "payload": { "title": title, "steps": [{ "step": step, "status": "pending" }] },
            },
        })
        .to_string(),
    )
}

/// 一帧作业启动。
fn job_started_event(job_id: &str, kind: &str, started_at_ms: u64) -> (String, String) {
    (
        "job_started".to_owned(),
        serde_json::json!({
            "jobId": job_id,
            "kind": kind,
            "owner": "fixture-owner",
            "startedAtMs": started_at_ms,
        })
        .to_string(),
    )
}

/// 一帧作业收口。
fn job_completed_event(
    job_id: &str,
    status: &str,
    elapsed_ms: u64,
    exit_code: i32,
) -> (String, String) {
    (
        "job_completed".to_owned(),
        serde_json::json!({
            "jobId": job_id,
            "status": status,
            "elapsedMs": elapsed_ms,
            "exitCode": exit_code,
        })
        .to_string(),
    )
}

/// 计划只认序号最大的那一份：同一批里后到的覆盖先到的，回放旧的不会改回。
#[test]
fn the_newest_plan_wins_and_a_replayed_older_batch_never_overwrites_it() {
    let (store, session_id) = fixture();
    let connection = store.connection().expect("连接");
    super::super::session_facts_projection::apply_session_fact_in(
        &connection,
        session_id.as_str(),
        10,
        &plan_event("先的计划", "旧步骤").0,
        &plan_event("先的计划", "旧步骤").1,
        1,
    )
    .expect("写入旧计划");
    super::super::session_facts_projection::apply_session_fact_in(
        &connection,
        session_id.as_str(),
        20,
        &plan_event("后到的计划", "新步骤").0,
        &plan_event("后到的计划", "新步骤").1,
        2,
    )
    .expect("写入新计划");
    // 回放一帧更早的计划：序号守卫必须拒绝它。
    super::super::session_facts_projection::apply_session_fact_in(
        &connection,
        session_id.as_str(),
        10,
        &plan_event("先的计划", "旧步骤").0,
        &plan_event("先的计划", "旧步骤").1,
        3,
    )
    .expect("回放旧计划");

    let plan = store
        .session_plan_of(&session_id)
        .expect("读计划")
        .expect("必须有计划");
    assert_eq!(plan.title, "后到的计划", "更新的计划不能被回放改回旧值");
    assert_eq!(plan.steps[0].step, "新步骤");
}

/// 作业的启动与收口合成同一行；晚到的旧记录不覆盖新终态。
#[test]
fn job_start_and_completion_merge_into_one_row_and_a_stale_replay_is_ignored() {
    let (store, session_id) = fixture();
    let connection = store.connection().expect("连接");
    let started = job_started_event("job-1", "shell", 1_500);
    super::super::session_facts_projection::apply_session_fact_in(
        &connection,
        session_id.as_str(),
        30,
        &started.0,
        &started.1,
        1,
    )
    .expect("写入启动");
    let completed = job_completed_event("job-1", "completed", 4_200, 0);
    super::super::session_facts_projection::apply_session_fact_in(
        &connection,
        session_id.as_str(),
        31,
        &completed.0,
        &completed.1,
        2,
    )
    .expect("写入收口");
    // 回放一帧更早的失败收口：终态必须仍是 completed。
    let stale = job_completed_event("job-1", "failed", 9_000, 1);
    super::super::session_facts_projection::apply_session_fact_in(
        &connection,
        session_id.as_str(),
        5,
        &stale.0,
        &stale.1,
        3,
    )
    .expect("回放旧收口");

    let jobs = store.session_jobs_of(&session_id).expect("读作业");
    assert_eq!(jobs.len(), 1, "同一作业只能有一行");
    let job = &jobs[0];
    assert_eq!(job.kind, "shell");
    assert_eq!(job.started_at_ms, Some(1_500));
    assert_eq!(
        job.status.as_deref(),
        Some("completed"),
        "旧记录不得改写新终态"
    );
    assert_eq!(job.elapsed_ms, Some(4_200));
    assert_eq!(job.exit_code, Some(0));
}

/// 回填把日志里的会话级事实补进投影，并写下「已补过」的标记。
#[test]
fn backfill_writes_the_facts_once_and_marks_itself_done() {
    let (store, session_id) = fixture();
    let mut writer = store.event_log(&session_id).writer().expect("事件日志写入");
    let plan = plan_event("回填的计划", "回填的步骤");
    let plan_record = axon_eventlog::RuntimeEventRecord::new(
        writer.next_sequence(),
        1_000,
        axon_eventlog::RuntimeEventKind::Other(plan.0.clone()),
        serde_json::from_str(&plan.1).expect("计划载荷"),
    );
    writer.append_batch(&[plan_record]).expect("写入计划帧");
    let completed = job_completed_event("job-2", "timeout", 9_000, 124);
    let completed_record = axon_eventlog::RuntimeEventRecord::new(
        writer.next_sequence(),
        1_001,
        axon_eventlog::RuntimeEventKind::JobCompleted,
        serde_json::from_str(&completed.1).expect("作业载荷"),
    );
    writer
        .append_batch(&[completed_record])
        .expect("写入作业帧");

    let filled = store.backfill_session_facts().expect("回填");
    assert_eq!(filled, 1, "只补有事件日志的那一条会话");
    let plan = store
        .session_plan_of(&session_id)
        .expect("读计划")
        .expect("回填必须补上计划");
    assert_eq!(plan.title, "回填的计划");
    let jobs = store.session_jobs_of(&session_id).expect("读作业");
    assert_eq!(jobs.len(), 1, "回填必须补上作业行");
    assert_eq!(jobs[0].status.as_deref(), Some("timeout"));

    // 第二次调用被标记挡住，不重复扫日志。
    assert_eq!(store.backfill_session_facts().expect("再次回填"), 0);
}

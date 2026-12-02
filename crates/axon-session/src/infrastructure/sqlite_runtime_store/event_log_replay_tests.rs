//! 事件回源按游标续读的验收用例。
//!
//! 单个请求只读一页（`limit` 条），整段历史靠调用方按游标续读拼起来。这里验证：续读
//! 拼出的序列必须与整段日志完全一致，不重不漏；定向回源不混入别条交互的帧。

use super::*;
use crate::domain::runtime::SessionEventRecord;
use crate::ports::RuntimeStore as _;
use axon_domain::{DaemonSessionId, RuntimeHostId};

/// 一页的条数。
const PAGE: u32 = 100;
/// 写入的帧数：明显大于一页。
const FRAMES: u64 = 640;

fn fixture() -> (SqliteRuntimeStore, DaemonSessionId) {
    let directory = axon_test_support::test_temp_path("event-log-replay");
    let store = SqliteRuntimeStore::new(directory.join("runtime.sqlite3"));
    store.initialize().expect("初始化");
    let host_id = RuntimeHostId::new("host-1").expect("host id");
    store
        .claim_host(&host_id, 1, None, 10, 60_000)
        .expect("claim host");
    let session_id = DaemonSessionId::new("session-replay").expect("session id");
    store
        .create_session(&session_id, ".", 10)
        .expect("建立会话");
    (store, session_id)
}

/// 直接按事件日志格式落一整段连续序号：本用例只验证读路径。
fn seed_log(store: &SqliteRuntimeStore, session_id: &DaemonSessionId) {
    let records: Vec<axon_eventlog::RuntimeEventRecord> = (1..=FRAMES)
        .map(|sequence| {
            let record = SessionEventRecord {
                session_id: session_id.clone(),
                sequence,
                generation: "1".to_owned(),
                event_type: "checkpoint".to_owned(),
                payload_json: format!("{{\"sequence\":{sequence}}}"),
                emitted_at_ms: 1_000 + sequence,
            };
            super::super::to_runtime_record(&record, None, None)
        })
        .collect();
    axon_eventlog::append_once(&store.event_log(session_id), 1, 1_000, &records)
        .expect("落一整段连续序号");
}

/// 按游标续读：拼起来的序号必须与整段日志一致，不重不漏。
#[test]
fn paged_replay_concatenates_into_the_whole_log() {
    let (store, session_id) = fixture();
    seed_log(&store, &session_id);

    let mut seen: Vec<u64> = Vec::new();
    let mut cursor = 0u64;
    loop {
        let page =
            super::super::replay_events(&store, &session_id, cursor, PAGE).expect("回源一页");
        if page.is_empty() {
            break;
        }
        // 一页不得超过请求条数：限页必须在读侧收敛。
        assert!(
            u32::try_from(page.len()).expect("页长") <= PAGE,
            "单页条数不得超过请求的 {PAGE}"
        );
        cursor = page.last().map_or(cursor, |record| record.sequence);
        seen.extend(page.iter().map(|record| record.sequence));
    }

    assert_eq!(
        seen,
        (1..=FRAMES).collect::<Vec<_>>(),
        "按游标续读必须拼出完整且严格递增的序号序列"
    );
}

/// 一条交互的定向回源同样按游标续读，且不把别条交互的帧算进来。
#[test]
fn paged_interaction_replay_stays_inside_the_interaction() {
    let (store, session_id) = fixture();
    // 两条交互交替落帧：定向回源只能拿到自己的那些号。
    let owner = InteractionId::new("interaction-replay").expect("interaction");
    let records: Vec<axon_eventlog::RuntimeEventRecord> = (1..=FRAMES)
        .map(|sequence| {
            let record = SessionEventRecord {
                session_id: session_id.clone(),
                sequence,
                generation: "1".to_owned(),
                event_type: "wire_event".to_owned(),
                payload_json: format!("{{\"sequence\":{sequence}}}"),
                emitted_at_ms: 1_000 + sequence,
            };
            let mine = sequence % 2 == 0;
            super::super::to_runtime_record(&record, mine.then_some(owner.as_str()), None)
        })
        .collect();
    axon_eventlog::append_once(&store.event_log(&session_id), 1, 1_000, &records)
        .expect("落一整段交替归属的帧");

    let mut seen: Vec<u64> = Vec::new();
    let mut cursor = 0u64;
    loop {
        let page =
            super::super::replay_interaction_events(&store, &session_id, &owner, cursor, PAGE)
                .expect("回源一页");
        if page.is_empty() {
            break;
        }
        assert!(
            u32::try_from(page.len()).expect("页长") <= PAGE,
            "单页条数不得超过请求的 {PAGE}"
        );
        cursor = page.last().map_or(cursor, |record| record.sequence);
        seen.extend(page.iter().map(|record| record.sequence));
    }

    let expected: Vec<u64> = (1..=FRAMES).filter(|sequence| sequence % 2 == 0).collect();
    assert_eq!(seen, expected, "定向回源不得混入别条交互的帧，也不得漏帧");
}

//! 事件帧合并写入的验收用例。
//!
//! 三类断言各管一件事，且都用**独立会话**取数，因此不受同进程其它用例的并发写入干扰：
//! - 并发合并后序号仍连续无洞、不重排（红线）；
//! - 单帧不为合并多等一个窗口（延迟不劣化）；
//! - 窗口内到达的帧确实合并成一批（批量生效）。
//!
//! 帧数分布由 `batch_sizes_for_tests` 按会话读取，是「批量化后帧数不再是 1」的直接证据。

use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::params;

use super::*;
use crate::ports::RuntimeStore as _;
use axon_domain::RuntimeHostId;

/// 判决阈值：合并路径相对就地提交的单帧延迟允许劣化量。
///
/// 合并只多两次互斥与一次队列进出（微秒级）；这个阈值足够吸收并发测试进程的调度抖动，
/// 又能把「固定等一个 50 毫秒窗口」这种实现错误直接判失败。取成对比值的中位数判定：
/// 逐轮交替测量两条路径，噪声同时落在两边，不会被单侧抖动带偏。
const LATENCY_TOLERANCE: Duration = Duration::from_millis(5);

fn fixture(session: &str) -> (SqliteRuntimeStore, DaemonSessionId, DaemonHostRecord) {
    let directory = axon_test_support::test_temp_path("event-log-merge");
    let store = SqliteRuntimeStore::new(directory.join("runtime.sqlite3"));
    store.initialize().expect("初始化");
    let host_id = RuntimeHostId::new("host-1").expect("host id");
    let host = store
        .claim_host(&host_id, 1, None, 10, 60_000)
        .expect("claim host");
    let session_id = DaemonSessionId::new(session).expect("session id");
    store
        .create_session(&session_id, ".", 10)
        .expect("建立会话");
    (store, session_id, host)
}

/// 一帧事件：载荷带序号，回放时可用于核对「哪一帧落在哪个号上」。
fn frame(index: usize) -> Vec<(String, String)> {
    vec![("wire_event".to_owned(), format!("{{\"index\":{index}}}"))]
}

/// 控制面水位（`sessions.last_event_sequence`）。
fn watermark(store: &SqliteRuntimeStore, session_id: &DaemonSessionId) -> u64 {
    let connection = store.connection().expect("取连接");
    let value: i64 = connection
        .query_row(
            "SELECT last_event_sequence FROM sessions WHERE session_id=?1",
            params![session_id.as_str()],
            |row| row.get(0),
        )
        .expect("读控制面水位");
    u64::try_from(value).expect("水位非负")
}

/// 从事件面回放已落盘序号。
fn landed_sequences(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
    limit: u32,
) -> Vec<u64> {
    super::super::replay_events(store, session_id, 0, limit)
        .expect("回放已落盘事件")
        .iter()
        .map(|record| record.sequence)
        .collect()
}

fn percentiles(samples: &mut [Duration]) -> (Duration, Duration) {
    samples.sort_unstable();
    let p50 = samples[samples.len() / 2];
    let p99 = samples[(samples.len() * 99) / 100];
    (p50, p99)
}

/// 并发合并：序号必须连续、无洞、不重排，且事务次数严格少于帧数。
#[test]
fn concurrent_frames_are_merged_and_stay_contiguous() {
    let session = "session-merge-concurrent";
    let (store, session_id, host) = fixture(session);
    let store = Arc::new(store);
    let workers = 8usize;
    let per_worker = 8usize;
    let mut handles = Vec::new();
    for worker in 0..workers {
        let store = Arc::clone(&store);
        let session_id = session_id.clone();
        let host = host.clone();
        handles.push(std::thread::spawn(move || {
            let interaction = InteractionId::new("interaction-merge").expect("interaction");
            for index in 0..per_worker {
                // 一半走「带归属」入口、一半走会话级入口：同一批里两种归属必须各自落对列。
                let owner = (index % 2 == 0).then_some(&interaction);
                submit(
                    &store,
                    &session_id,
                    &host,
                    &frame(worker * per_worker + index),
                    1_000,
                    None,
                    owner,
                )
                .expect("并发合并追加必须成功");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("并发线程异常退出");
    }

    let total = u64::try_from(workers * per_worker).expect("帧数");
    assert_eq!(
        landed_sequences(&store, &session_id, 200),
        (1..=total).collect::<Vec<_>>(),
        "合并后序号必须连续、无洞、不重排"
    );
    assert_eq!(
        watermark(&store, &session_id),
        total,
        "控制面水位必须等于落盘末号"
    );

    let sizes = batch::batch_sizes_for_tests(session_id.as_str());
    let batch_frames: u64 = sizes.iter().map(|frames| *frames as u64).sum();
    println!(
        "并发合并读数：帧数={total} 批数={} 最大批帧数={} 帧数分布={sizes:?}",
        sizes.len(),
        sizes.iter().copied().max().unwrap_or(0)
    );
    assert_eq!(batch_frames, total, "每一帧都必须落在某一批里，不得丢帧");
    assert!(
        sizes.iter().any(|frames| *frames > 1),
        "并发写入必须出现过覆盖多帧的批（改造前每批恒为 1 帧）"
    );
    assert!(
        u64::try_from(sizes.len()).expect("批数") < total,
        "合并后事务次数必须严格少于帧数"
    );
}

/// 孤立单帧不为合并等待：合并路径与「逐请求就地提交」的单帧延迟同级。
///
/// 同时给出反面对照：同一条会话只有单个顺序生产者时，每批仍是 1 帧。这是设计取舍的
/// 诚实边界，合并只在并发写者存在时生效，绝不靠人为等待把帧凑成一批。
#[test]
fn a_lone_frame_is_committed_without_waiting_for_a_window() {
    let session = "session-merge-latency";
    let (store, session_id, host) = fixture(session);
    set_merge_window_for_tests(Some(0));
    let frames = 40usize;

    let mut inline = Vec::with_capacity(frames);
    let mut merged = Vec::with_capacity(frames);
    let mut deltas = Vec::with_capacity(frames);
    // 逐轮交替测量两条路径：同一轮里机器负载相同，两侧噪声因此对称，差值才是真信号。
    for index in 0..frames {
        let started = Instant::now();
        submit_inline_for_tests(&store, &session_id, &host, &frame(index), 1_000)
            .expect("就地提交");
        let inline_elapsed = started.elapsed();

        let started = Instant::now();
        submit(
            &store,
            &session_id,
            &host,
            &frame(index + frames),
            1_000,
            None,
            None,
        )
        .expect("合并提交");
        let merged_elapsed = started.elapsed();

        inline.push(inline_elapsed);
        merged.push(merged_elapsed);
        deltas.push(merged_elapsed.saturating_sub(inline_elapsed));
    }

    let (inline_p50, inline_p99) = percentiles(&mut inline);
    let (merged_p50, merged_p99) = percentiles(&mut merged);
    let (delta_p50, delta_p99) = percentiles(&mut deltas);
    let sizes = batch::batch_sizes_for_tests(session_id.as_str());
    println!(
        "单帧入队到提交延迟：就地 p50={inline_p50:?} p99={inline_p99:?}｜合并 p50={merged_p50:?} \
         p99={merged_p99:?}｜逐轮差值 p50={delta_p50:?} p99={delta_p99:?}｜顺序生产者的批帧数={sizes:?}"
    );
    assert!(
        delta_p50 <= LATENCY_TOLERANCE,
        "合并不得为凑批引入固定等待：逐轮差值中位数 {delta_p50:?} 超过 {LATENCY_TOLERANCE:?}"
    );
    assert!(
        sizes.iter().all(|count| *count == 1),
        "单顺序生产者不会被合并（不为合并人为等待），实际分布={sizes:?}"
    );
}

/// 窗口内到达的帧合并成一批：窗口是显式配置的取舍，不是默认行为。
#[test]
fn frames_arriving_inside_the_window_share_one_transaction() {
    let session = "session-merge-window";
    let (store, session_id, host) = fixture(session);
    let store = Arc::new(store);
    let workers = 2usize;
    let per_worker = 8usize;
    let mut handles = Vec::new();
    for worker in 0..workers {
        let store = Arc::clone(&store);
        let session_id = session_id.clone();
        let host = host.clone();
        handles.push(std::thread::spawn(move || {
            // 两个线程都要设：队列由先提交的那一个线程创建。
            set_merge_window_for_tests(Some(25));
            for index in 0..per_worker {
                submit(
                    &store,
                    &session_id,
                    &host,
                    &frame(worker * per_worker + index),
                    1_000,
                    None,
                    None,
                )
                .expect("窗口合并追加必须成功");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("并发线程异常退出");
    }

    let total = u64::try_from(workers * per_worker).expect("帧数");
    assert_eq!(
        landed_sequences(&store, &session_id, 100),
        (1..=total).collect::<Vec<_>>(),
        "窗口合并同样不得打乱顺序或留洞"
    );
    let sizes = batch::batch_sizes_for_tests(session_id.as_str());
    let batch_frames: u64 = sizes.iter().map(|frames| *frames as u64).sum();
    println!(
        "窗口合并读数：帧数={total} 批数={} 帧数分布={sizes:?}",
        sizes.len()
    );
    assert_eq!(batch_frames, total, "每一帧都必须落在某一批里，不得丢帧");
    assert!(
        sizes.iter().any(|frames| *frames > 1),
        "窗口内到达的帧必须合并进同一批，实际分布={sizes:?}"
    );
}

/// 合并队列在提交完成后不得残留积压：`submit` 返回即代表帧已提交。
#[test]
fn a_returned_submission_leaves_no_backlog() {
    let session = "session-merge-backlog";
    let (store, session_id, host) = fixture(session);
    for index in 0..16 {
        submit(&store, &session_id, &host, &frame(index), 1_000, None, None).expect("提交");
    }
    let sizes = batch::batch_sizes_for_tests(session_id.as_str());
    assert_eq!(
        sizes.iter().sum::<usize>(),
        16,
        "返回给调用方的每一帧都必须已经提交"
    );
    assert_eq!(
        landed_sequences(&store, &session_id, 32),
        (1..=16).collect::<Vec<_>>(),
        "落盘序号必须连续无洞"
    );
}

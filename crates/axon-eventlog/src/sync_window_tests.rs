//! 落盘同步窗口的验收用例：窗口内合并、收口帧强制、窗口过期再同步、屏障清空积压。
//!
//! 窗口是按 `Instant` 判定的，直接跑时间会让用例变慢且易抖，因此断言分两层：策略层把窗口
//! 压到 0 或放到极大来精确控制，写句柄层用 `sync_count` 观察真实追加路径是否走了预期分支。

use std::fs::OpenOptions;

use std::time::Duration;
use tempfile::{TempDir, tempdir};

use super::{SYNC_WINDOW, SyncWindow, sync_within_window};
use crate::append::AppendSegments;
use crate::{EventLog, RuntimeEventRecord};

/// 一个可写临时文件；同步策略只为它就位 `sync_data`。
fn temp_file() -> (TempDir, std::fs::File) {
    let directory = tempdir().expect("临时目录");
    let path = directory.path().join("sync-window.log");
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("打开临时文件");
    (directory, file)
}

/// 首个帧必然同步；窗口内的后续帧只记数，不重复落屏障。
#[test]
fn frames_within_the_window_share_one_sync() {
    let (_directory, file) = temp_file();
    let mut sync = SyncWindow::fresh();
    let mut segments = AppendSegments::default();

    // 首帧没有「上次同步时刻」，因此立即落盘。
    sync_within_window(&file, false, &mut sync, &mut segments).expect("首帧同步");
    assert_eq!(sync.sync_count(), 1, "首帧必须落盘");
    assert!(!sync.has_pending());

    // 默认窗口内继续写：不再同步，只累积待同步帧。
    sync_within_window(&file, false, &mut sync, &mut segments).expect("窗口内跳过");
    sync_within_window(&file, false, &mut sync, &mut segments).expect("窗口内跳过");
    assert_eq!(sync.sync_count(), 1, "窗口内不得重复落屏障");
    assert!(sync.has_pending(), "跳过的帧必须记为待同步");
}

/// 窗口过期后的第一帧把积压一起带下去。
#[test]
fn an_expired_window_syncs_the_backlog() {
    let (_directory, file) = temp_file();
    let mut sync = SyncWindow::fresh();
    let mut segments = AppendSegments::default();
    sync_within_window(&file, false, &mut sync, &mut segments).expect("首帧同步");

    sync.set_window(Duration::MAX);
    sync_within_window(&file, false, &mut sync, &mut segments).expect("极大窗口内跳过");
    assert!(sync.has_pending());

    // 窗口归零等价于「已经过期」：下一次必须落屏障，并清空积压。
    sync.set_window(Duration::ZERO);
    sync_within_window(&file, false, &mut sync, &mut segments).expect("过期后同步");
    assert_eq!(sync.sync_count(), 2, "过期后的第一帧必须同步");
    assert!(!sync.has_pending(), "同步之后不得残留待同步帧");
}

/// 屏障点强制同步，与窗口无关。
#[test]
fn the_barrier_forces_a_sync_regardless_of_the_window() {
    let (_directory, file) = temp_file();
    let mut sync = SyncWindow::fresh();
    let mut segments = AppendSegments::default();
    sync.set_window(Duration::MAX);
    sync_within_window(&file, false, &mut sync, &mut segments).expect("首帧同步");
    sync_within_window(&file, false, &mut sync, &mut segments).expect("窗口内跳过");
    assert!(sync.has_pending());

    sync_within_window(&file, true, &mut sync, &mut segments).expect("强制同步");
    assert_eq!(sync.sync_count(), 2, "屏障必须立刻落盘");
    assert!(!sync.has_pending());
}

/// 积压帧数到达上限时也必须落屏障：掉电丢失量因此同时有帧数上界。
#[test]
fn the_backlog_cap_forces_a_sync_inside_the_window() {
    let (_directory, file) = temp_file();
    let mut sync = SyncWindow::fresh();
    let mut segments = AppendSegments::default();
    // 时间窗放到极大：本用例只观察帧数上限这一条判据。
    sync.set_window(Duration::MAX);
    sync.set_max_pending(3);
    sync_within_window(&file, false, &mut sync, &mut segments).expect("首帧同步");
    assert_eq!(sync.sync_count(), 1, "首帧必须落盘");

    for _ in 0..3 {
        sync_within_window(&file, false, &mut sync, &mut segments).expect("未到上限");
    }
    assert_eq!(sync.sync_count(), 1, "未到上限时不得落屏障");
    assert!(sync.has_pending(), "跳过的帧必须记为待同步");

    // 第 4 个积压帧到达上限：立刻落屏障并把积压一起带下去。
    sync_within_window(&file, false, &mut sync, &mut segments).expect("到达上限");
    assert_eq!(sync.sync_count(), 2, "积压到达上限必须落屏障");
    assert!(!sync.has_pending(), "同步之后不得残留待同步帧");
}

/// 批量追加与逐帧追加的屏障次数相同：屏障由窗口决定，不由批大小决定。
///
/// 这条断言同时给出两个方向的结论：批量化**没有把 fsync 变多**；但它也**不会让屏障更少**，
/// 因为改造前逐帧追加已经在窗口内合并。批量化真正减少的是控制面事务次数与文件追加次数。
/// 窗口放到极大以隔离时间因素，断言只反映「批大小」这一个自变量。
#[test]
fn batching_neither_adds_nor_removes_disk_barriers() {
    let directory = tempdir().expect("临时目录");
    let log = EventLog::open(directory.path(), "session-sync-batch");
    let mut writer = log.writer().expect("写句柄");
    writer.set_sync_window(Duration::MAX);

    for _ in 0..4 {
        writer
            .append_batch(&[plain_record(writer.next_sequence())])
            .expect("逐帧追加");
    }
    assert_eq!(
        writer.sync_count(),
        1,
        "逐帧追加重叠在同一窗口内只落一次屏障"
    );

    let first = writer.next_sequence();
    let batch: Vec<RuntimeEventRecord> = (0..4)
        .map(|offset| plain_record(first.saturating_add(offset)))
        .collect();
    writer.append_batch(&batch).expect("整批追加");
    assert_eq!(
        writer.sync_count(),
        1,
        "同样 4 帧压成一批：屏障次数不变，追加次数从 4 降到 1"
    );
}

/// 一帧普通（非收口）事件，供批量与逐帧两条路径共用。
fn plain_record(sequence: u64) -> RuntimeEventRecord {
    RuntimeEventRecord::new(
        sequence,
        1_000,
        crate::RuntimeEventKind::Other("wire_event".to_owned()),
        serde_json::json!({ "interactionId": "i1" }),
    )
}

/// 真实追加路径：普通帧走窗口合并，收口帧立刻落盘。
#[test]
fn the_writer_syncs_on_terminal_frames_and_batches_the_rest() {
    let directory = tempdir().expect("临时目录");
    let log = EventLog::open(directory.path(), "session-sync-window");
    let mut writer = log.writer().expect("写句柄");
    // 窗口放到极大：普通帧不可能因为「过期」而落屏障，断言因此只反映分支选择。
    writer.set_sync_window(Duration::MAX);

    writer
        .append_batch(&[RuntimeEventRecord::new(
            writer.next_sequence(),
            1_000,
            crate::RuntimeEventKind::Other("wire_event".to_owned()),
            serde_json::json!({ "interactionId": "i1" }),
        )])
        .expect("普通帧");
    assert_eq!(writer.sync_count(), 1, "首帧落盘，之后进入窗口");

    writer
        .append_batch(&[RuntimeEventRecord::new(
            writer.next_sequence(),
            1_001,
            crate::RuntimeEventKind::Other("wire_event".to_owned()),
            serde_json::json!({ "interactionId": "i1" }),
        )])
        .expect("普通帧");
    assert_eq!(writer.sync_count(), 1, "普通帧必须被窗口合并");

    writer
        .append_batch(&[RuntimeEventRecord::new(
            writer.next_sequence(),
            1_002,
            crate::RuntimeEventKind::TurnCompleted,
            serde_json::json!({ "interactionId": "i1", "response": "done" }),
        )])
        .expect("收口帧");
    assert_eq!(writer.sync_count(), 2, "收口帧必须立刻落盘");
    assert!(!writer.sync_count() > 2, "收口帧之外的路径不得多付屏障");

    // 显式屏障同样立刻落盘，且没有待同步帧时不重复付代价。
    writer.barrier().expect("屏障");
    let after_barrier = writer.sync_count();
    writer.barrier().expect("空屏障");
    assert_eq!(
        writer.sync_count(),
        after_barrier,
        "没有积压时屏障不得空转一次落盘"
    );
    assert_eq!(
        SYNC_WINDOW,
        Duration::from_millis(50),
        "生产窗口是 50 毫秒：掉电最多丢一个窗口的量"
    );
}

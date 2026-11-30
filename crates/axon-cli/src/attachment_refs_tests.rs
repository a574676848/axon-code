//! [`crate::attachment_refs`] 的用例。

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use super::scan::THREAD_BODY_DIR_NAME;
use super::sweep_impl::{BLOB_DIR_NAME, DAY_MS, SWEEP_INTERVAL_MS, TRASH_DIR_NAME};
use super::*;

const NOW_MS: u64 = 1_000_000_000_000;

fn sha(byte: char) -> String {
    byte.to_string().repeat(SHA256_HEX_LENGTH)
}

fn archive_root(root: &Path) -> PathBuf {
    root.join("data").join("attachments")
}

fn write_blob(archive_root: &Path, sha: &str, expired: bool) {
    let blobs = archive_root.join(BLOB_DIR_NAME);
    fs::create_dir_all(&blobs).expect("附件目录应可创建");
    let path = blobs.join(format!("{sha}.blob"));
    fs::write(&path, b"blob-bytes").expect("blob 应可写入");
    if expired {
        age(&path);
    }
}

fn age(path: &Path) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("测试文件应可打开");
    file.set_modified(UNIX_EPOCH + Duration::from_millis(1))
        .expect("测试文件应可回拨修改时间");
}

fn touch_history(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("历史文件应有父目录")).expect("历史目录应可创建");
    fs::write(&path, content).expect("历史文件应可写入");
}

fn refs(sha: &str) -> Vec<String> {
    vec![sha.to_owned()]
}

#[test]
fn archive_sha_accepts_only_content_addressed_references() {
    let valid = format!("blobs/{}.blob", sha('a'));
    assert_eq!(archive_sha(&valid), Some(sha('a').as_str()));

    assert!(
        archive_sha("blobs/short.blob").is_none(),
        "长度不足必须拒绝"
    );
    assert!(
        archive_sha(&format!("blobs/{}Z.blob", sha('a'))).is_none(),
        "非十六进制必须拒绝"
    );
    assert!(
        archive_sha(&format!("outputs/{}.blob", sha('a'))).is_none(),
        "其它命名空间必须拒绝"
    );
    assert!(
        archive_sha(&format!("blobs/{}.bin", sha('a'))).is_none(),
        "非 blob 后缀必须拒绝"
    );
}

#[test]
fn recorded_blob_is_never_trashed_even_when_expired() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('a');
    write_blob(&archive, &sha, true);
    record_turn_refs(&archive, &["session-1"], &refs(&sha)).expect("引用应可登记");

    let outcome = sweep(&archive, NOW_MS).expect("清扫应成功");

    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file(),
        "被引用的 blob 不得进入回收站"
    );
    assert_eq!(outcome.trashed, 0);
}

#[test]
fn unreferenced_expired_blob_is_trashed_then_purged() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('b');
    write_blob(&archive, &sha, true);

    let outcome = sweep(&archive, NOW_MS).expect("清扫应成功");
    assert_eq!(outcome.trashed, 1);
    assert!(
        !archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .exists()
    );
    let bucket = archive
        .join(TRASH_DIR_NAME)
        .join((NOW_MS / DAY_MS).to_string());
    assert!(
        bucket.join(format!("{sha}.blob")).is_file(),
        "回收站必须留一份，误判可人工取回"
    );

    // 宽限期内不动回收站。
    let early = sweep(&archive, NOW_MS + 1).expect("清扫应成功");
    assert_eq!(early.purged, 0, "宽限期内不得物理删除");
    // 过宽限期后物理删除。
    let late = sweep(&archive, NOW_MS + DAY_MS).expect("清扫应成功");
    assert_eq!(late.purged, 1);
    assert!(!bucket.join(format!("{sha}.blob")).exists());
}

#[test]
fn fresh_unreferenced_blob_survives_grace() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('c');
    write_blob(&archive, &sha, false);

    let outcome = sweep(&archive, NOW_MS).expect("清扫应成功");

    assert_eq!(outcome.trashed, 0, "写入未满宽限期的 blob 不得回收");
    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file()
    );
}

#[test]
fn dropping_owner_releases_the_blob() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('d');
    write_blob(&archive, &sha, true);
    record_turn_refs(&archive, &["session-2", "thread-2"], &refs(&sha)).expect("引用应可登记");
    sweep(&archive, NOW_MS).expect("首轮清扫应成功");

    // 只放掉一个身份：还有另一个身份引用着，文件必须留着。
    drop_owners(&archive, &["session-2".to_owned()]).expect("释放应成功");
    let still = sweep(&archive, NOW_MS + DAY_MS).expect("清扫应成功");
    assert_eq!(still.trashed, 0, "仍被另一身份引用时不得回收");

    drop_owners(&archive, &["thread-2".to_owned()]).expect("释放应成功");
    let released = sweep(&archive, NOW_MS + DAY_MS * 2).expect("清扫应成功");
    assert_eq!(released.trashed, 1, "所有身份释放后才可回收");
}

#[test]
fn non_content_addressed_files_are_kept() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let blobs = archive.join(BLOB_DIR_NAME);
    fs::create_dir_all(&blobs).expect("附件目录应可创建");
    let path = blobs.join("uploaded.png");
    fs::write(&path, b"png").expect("测试文件应可写入");
    age(&path);

    let outcome = sweep(&archive, NOW_MS).expect("清扫应成功");

    assert_eq!(outcome.trashed, 0);
    assert!(path.is_file(), "不是内容寻址的文件一律不动");
}

#[test]
fn sweep_is_rate_limited_by_interval() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    fs::create_dir_all(&archive).expect("附件目录应可创建");
    sweep(&archive, NOW_MS).expect("首轮清扫应成功");

    let sha = sha('e');
    write_blob(&archive, &sha, true);
    let soon = sweep(&archive, NOW_MS + 60 * 60 * 1_000).expect("清扫应成功");
    assert_eq!(soon.trashed, 0, "距上次清扫不足间隔时只清回收站，不做回收");

    let later = sweep(&archive, NOW_MS + SWEEP_INTERVAL_MS).expect("清扫应成功");
    assert_eq!(later.trashed, 1, "越过间隔后必须真的回收");
}

#[test]
fn backfill_covers_shards_archived_windows_and_bodies() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let shard_sha = sha('1');
    let archived_sha = sha('2');
    let body_sha = sha('3');
    write_blob(&archive, &shard_sha, true);
    write_blob(&archive, &archived_sha, true);
    write_blob(&archive, &body_sha, true);

    // 1. thread 分片：文件名是身份的十六进制，内容是带 archiveRef 的事件行。
    let thread_id = "01THREADSHARD0000000000000";
    let encoded = thread_id
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    touch_history(
        root.path(),
        &format!("data/sessions/threads/{encoded}.000000.jsonl"),
        &format!(
            r#"{{"kind":"turnCompleted","historyItems":[{{"archiveRef":"blobs/{shard_sha}.blob"}}]}}"#
        ),
    );
    // 2. 归档窗口：目录名就是会话身份。
    let archived_session = "01ARCHIVEDWINDOW0000000000";
    touch_history(
        root.path(),
        &format!("sessions/{archived_session}/archived_history/window_1.000000.jsonl"),
        &format!(r#"{{"archiveRef":"blobs/{archived_sha}.blob"}}"#),
    );
    // 3. thread 事件正文：zstd 帧，目录名是身份的十六进制。
    let body_id = "01THREADBODY00000000000000";
    let body_encoded = body_id
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let plain = format!(r#"{{"archiveRef":"blobs/{body_sha}.blob"}}"#);
    let frame = axon_eventlog::encode_frame(plain.as_bytes()).expect("帧应可压缩");
    let body_dir = root
        .path()
        .join("data")
        .join("sessions")
        .join(THREAD_BODY_DIR_NAME)
        .join(&body_encoded);
    fs::create_dir_all(&body_dir).expect("正文目录应可创建");
    fs::write(body_dir.join(format!("{:020}.json.zst", 5)), frame).expect("正文应可写入");

    let outcome = sweep(&archive, NOW_MS).expect("清扫应成功");

    assert!(
        outcome.backfilled_rows >= 3,
        "三类载体都必须回填：{outcome:?}"
    );
    for sha in [&shard_sha, &archived_sha, &body_sha] {
        assert!(
            archive
                .join(BLOB_DIR_NAME)
                .join(format!("{sha}.blob"))
                .is_file(),
            "历史仍引用的 blob 不得回收：{sha}"
        );
    }
    assert_eq!(outcome.trashed, 0);
}

#[test]
fn backfill_preserves_refs_recorded_after_the_scan_started() {
    // 回填是全量扫描，但在途轮次可能已经登记了尚未写进历史文件的引用：
    // 回填只能合并，不能清空，否则这一轮登记会被抹掉。
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('f');
    write_blob(&archive, &sha, true);
    record_turn_refs(&archive, &["in-flight"], &refs(&sha)).expect("引用应可登记");

    sweep(&archive, NOW_MS).expect("清扫应成功");

    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file(),
        "回填不得抹掉已登记的引用"
    );
}

#[test]
fn failed_backfill_backs_off_instead_of_rescanning_every_hour() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('9');
    write_blob(&archive, &sha, true);
    // 造一个读不出来的 thread 分片：同名路径是目录，`fs::read` 必然失败。
    let broken = root
        .path()
        .join("data")
        .join("sessions")
        .join("threads")
        .join("broken.jsonl");
    fs::create_dir_all(&broken).expect("故障分片目录应可创建");

    let first = sweep(&archive, NOW_MS);
    assert!(first.is_err(), "回填读盘失败必须整轮放弃");
    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file(),
        "回填失败时不得删除任何文件"
    );

    // 退避期内不再重扫，也不删除：静默跳过而不是报错。
    let second = sweep(&archive, NOW_MS + 60 * 60 * 1_000).expect("退避期内应静默跳过");
    assert_eq!(second.trashed, 0);
    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file()
    );

    // 退避结束才重试；文件依旧读不出来，依旧一个都不删。
    let third = sweep(&archive, NOW_MS + SWEEP_INTERVAL_MS);
    assert!(third.is_err());
    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file()
    );
}

#[test]
fn ledger_uses_wal_and_normal_sync() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let connection = open_ledger(&archive).expect("账本应可打开");

    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("读取日志模式");
    assert_eq!(mode.to_lowercase(), "wal", "记账写入必须走 WAL");
    let synchronous: i64 = connection
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .expect("读取同步级别");
    assert_eq!(synchronous, 1, "NORMAL 对应 1，避免每轮提交落 fsync");
}

#[test]
fn incomplete_ledger_reconciles_before_trashing() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('8');
    write_blob(&archive, &sha, true);
    record_turn_refs(&archive, &["session-x"], &refs(&sha)).expect("引用应可登记");
    // 并行轮次登记失败留下的标记：清扫必须先按全量历史补偿回填，再决定删不删。
    mark_refs_incomplete(&archive);
    assert!(incomplete_marker_path(&archive).is_file());

    let outcome = sweep(&archive, NOW_MS).expect("清扫应成功");

    assert!(
        !incomplete_marker_path(&archive).exists(),
        "补偿回填成功后必须摘掉标记"
    );
    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file(),
        "被引用的 blob 在补偿回填后仍须保留"
    );
    assert_eq!(outcome.trashed, 0);
}

#[test]
fn failed_reconciliation_keeps_marker_and_deletes_nothing() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('7');
    write_blob(&archive, &sha, true);
    mark_refs_incomplete(&archive);
    let broken = root
        .path()
        .join("data")
        .join("sessions")
        .join("threads")
        .join("broken.jsonl");
    fs::create_dir_all(&broken).expect("故障分片目录应可创建");

    let outcome = sweep(&archive, NOW_MS);
    assert!(outcome.is_err(), "补偿回填失败必须整轮放弃");
    assert!(
        incomplete_marker_path(&archive).is_file(),
        "补偿失败时标记必须保留，下一轮才能继续补齐"
    );
    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file(),
        "账本不完整期间不得删除任何文件"
    );
}

#[test]
fn sweep_refuses_archive_root_outside_the_runtime_layout() {
    // 归档路径不符合 <root>/data/attachments 时不能扫：历史根推不出来，
    // 「在 A 树扫、到 B 树删」正是 2026-11-30 误回收 3 个 blob 的成因。
    let root = axon_test_support::test_temp_dir();
    let odd = root.path().join("detached").join("attachments");
    let sha = sha('6');
    write_blob(&odd, &sha, true);

    let outcome = sweep(&odd, NOW_MS);

    assert!(outcome.is_err(), "非常规归档路径必须整轮放弃");
    assert!(
        odd.join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file(),
        "放弃时不得删除任何文件"
    );
}

#[test]
fn stale_backfill_algorithm_forces_a_rescan() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    let sha = sha('5');
    write_blob(&archive, &sha, true);
    let thread_id = "01ALGORITHMSTALE00000000000";
    let encoded = thread_id
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    touch_history(
        root.path(),
        &format!("data/sessions/threads/{encoded}.000000.jsonl"),
        &format!(r#"{{"archiveRef":"blobs/{sha}.blob"}}"#),
    );
    {
        let connection = open_ledger(&archive).expect("账本应可打开");
        // 旧算法版本的回填结论不可信：必须重扫，而不是沿用。
        state_set(&connection, STATE_BACKFILLED, NOW_MS).expect("写状态");
        state_set_text(&connection, STATE_BACKFILL_ALGO, "1").expect("写版本");
    }

    let outcome = sweep(&archive, NOW_MS).expect("清扫应成功");

    assert!(outcome.backfilled_rows > 0, "版本不一致必须触发重扫");
    assert!(
        archive
            .join(BLOB_DIR_NAME)
            .join(format!("{sha}.blob"))
            .is_file(),
        "重扫之后被引用的 blob 必须保留"
    );
}

/// 性能验收：打印每轮登记与单轮清扫的固定成本（需显式运行，CI 不跑）。
///
/// 用法：`cargo test -p axon-cli --lib -- --ignored perf_probe_ledger_hot_paths --nocapture`
#[test]
#[ignore = "性能验收：需显式运行并观察打印结果"]
fn perf_probe_ledger_hot_paths() {
    let root = axon_test_support::test_temp_dir();
    let archive = archive_root(root.path());
    fs::create_dir_all(&archive).expect("附件目录应可创建");
    let shas = (0..4)
        .map(|index| format!("{index:064x}"))
        .collect::<Vec<_>>();

    let started = std::time::Instant::now();
    for turn in 0..200_usize {
        record_turn_refs(
            &archive,
            &[&format!("session-{turn}"), &format!("thread-{turn}")],
            &shas,
        )
        .expect("登记应成功");
    }
    let per_turn = started.elapsed() / 200;

    let blobs = archive.join(BLOB_DIR_NAME);
    fs::create_dir_all(&blobs).expect("blob 目录应可创建");
    for index in 0..2_000_usize {
        let path = blobs.join(format!("{:064x}.blob", index));
        fs::write(&path, b"x").expect("blob 应可写入");
        age(&path);
    }
    let started = std::time::Instant::now();
    let first = sweep(&archive, NOW_MS).expect("首轮清扫应成功");
    let first_elapsed = started.elapsed();
    let started = std::time::Instant::now();
    let second = sweep(&archive, NOW_MS + SWEEP_INTERVAL_MS).expect("清扫应成功");
    let second_elapsed = started.elapsed();

    println!(
        "per-turn={per_turn:?} first-sweep={first_elapsed:?}(trashed={}) incremental={second_elapsed:?}(trashed={})",
        first.trashed, second.trashed
    );
}

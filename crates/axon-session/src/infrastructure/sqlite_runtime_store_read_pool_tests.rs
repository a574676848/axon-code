//! 只读连接池：读路径拿到的连接连一条写语句都执行不了。
//!
//! 这条约束的意义是把「读请求悄悄取得写锁」从连接层面排除掉：读路径一旦误写成写语句，
//! 在这里当场失败，而不是在并发压测里表现成偶发排队。

use std::sync::atomic::{AtomicU64, Ordering};

use axon_domain::DaemonSessionId;

use super::SqliteRuntimeStore;
use crate::ports::RuntimeStore as _;

static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn fixture() -> (SqliteRuntimeStore, DaemonSessionId) {
    let directory = axon_test_support::test_temp_path(&format!(
        "read-pool-{}",
        FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let store = SqliteRuntimeStore::new(directory.join("runtime.sqlite3"));
    store.initialize().expect("初始化");
    let session_id = DaemonSessionId::new("session-read-pool").expect("session id");
    store
        .create_session(&session_id, ".", 10)
        .expect("create session");
    (store, session_id)
}

/// 只读连接上写语句必须被 SQLite 拒绝，读语句照常可用。
#[test]
fn the_snapshot_connection_refuses_writes_and_allows_reads() {
    let (store, session_id) = fixture();

    let read = store.with_snapshot_connection(|connection| {
        connection.query_row(
            "SELECT COUNT(*) FROM sessions WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get::<_, i64>(0),
        )
    });
    assert_eq!(read.expect("只读连接必须能查"), 1);

    let write = store.with_snapshot_connection(|connection| {
        connection.execute(
            "UPDATE sessions SET title='不该落库' WHERE session_id=?1",
            [session_id.as_str()],
        )
    });
    assert!(
        write.is_err(),
        "只读连接上的 UPDATE 必须被拒绝，实际返回：{write:?}"
    );

    // 对照：写池上同一条语句必须成功，证明上面的失败来自只读档而不是语句本身有问题。
    let written = store
        .with_read_connection(|connection| {
            connection.execute(
                "UPDATE sessions SET title='落库成功' WHERE session_id=?1",
                [session_id.as_str()],
            )
        })
        .expect("写池必须能执行同一条语句");
    assert_eq!(written, 1);
}

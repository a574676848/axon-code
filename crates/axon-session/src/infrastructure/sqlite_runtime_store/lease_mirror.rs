//! 租约到期时刻回写业务库的镜像。
//!
//! 权威租约在 `lease.sqlite3`（见 `lease_store`），业务库的
//! `daemon_instances.lease_expires_at_ms` 只是给 JOIN、保留期清理与旧只读路径看的镜像。
//! 镜像因此必须**尽力而为**：拿不到写锁就放弃本拍，绝不把业务库的抖动带进续租判据。
//!
//! 单独成模块是因为 `runtime_repository` 已顶到单文件 700 行硬上限：这条旁路与续租判据
//! 没有调用关系，拆出来既给出上限余量，也让「镜像不得反噬 fence」这条约束有一个显式落点。

use super::SqliteRuntimeStore;
use super::helpers::i64_value;
use crate::domain::runtime::DaemonHostRecord;
use rusqlite::params;

/// 镜像写回的写锁等待上限：不占业务库写池的 2 秒预算，拿不到锁就放弃本拍。
const MIRROR_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(100);

/// 尽力把新到期时刻镜像回 `daemon_instances`；不参与 fence 判定。
pub(super) fn mirror_lease_expiry(
    store: &SqliteRuntimeStore,
    host: &DaemonHostRecord,
    expires_at_ms: u64,
    now_ms: u64,
) {
    /*
     * 库还没建出来时连打开都不做：`Connection::open` 会顺手创建一条空库文件，镜像写回
     * 不得成为「创建运行态库」的副作用。旧只读路径（`system_http_adapter`）同样守这条。
     */
    if !store.path().is_file() {
        return;
    }
    let (Ok(expires), Ok(now)) = (i64_value(expires_at_ms), i64_value(now_ms)) else {
        axon_logger::debug("租约到期时刻超出 SQLite INTEGER 范围，镜像未写回运行时库");
        return;
    };
    let mirror = SqliteRuntimeStore::with_busy_timeout(store.path(), MIRROR_BUSY_TIMEOUT);
    // 这里用的是可写池（`with_read_connection` 的 "read" 指「读路径用的可写池」，
    // 不是带 `query_only` 的只读池），在其上 UPDATE 合法。
    let mirrored = mirror.with_read_connection(|connection| {
        connection.execute(
            "UPDATE daemon_instances SET lease_expires_at_ms=?1,updated_at_ms=?2 \
             WHERE host_id=?3 AND generation=?4",
            params![expires, now, host.host_id.as_str(), host.generation],
        )
    });
    // 失败只留 DEBUG；函数返回 `()`，镜像错误因此不会进入续租重试循环。
    if let Err(error) = mirrored {
        axon_logger::debug(&format!(
            "租约已续上但镜像写回运行时库失败，本轮 fence 判定不受影响，下一拍重试: {error}"
        ));
    }
}

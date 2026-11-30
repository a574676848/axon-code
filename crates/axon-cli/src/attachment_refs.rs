//! 附件引用账本与孤儿回收。
//!
//! 为什么需要这一层：会话历史用 `archiveRef`（`blobs/<sha256>.blob`）长期引用会话正文，
//! 图片在每次 Provider 请求时按引用现读。附件归档因此不能用两种朴素规则回收：
//!
//! - 按修改时间回收：会话保留期是 7 天，任何 mtime 判定都会删掉仍被引用的正文（2026-11-29
//!   的真实故障就是 3 天文件期删了 7 天会话的图片）；
//! - 只看会话删没删：blob 是内容寻址、跨会话共享的，删掉一个会话就删它，会打断另一个
//!   会话的正文。
//!
//! 口径只有一条：**被任一存活会话的历史引用着的 blob 一律不删**。实现是一个极小的账本，
//! 记 `(owner_id, sha256)` 两列：
//!
//! - 登记：每轮收口落盘时登记本轮的附件引用。同一份引用按 session 与 thread 两个身份各记
//!   一行，因为删除侧的候选 id 两种键空间都有（会话 ULID 与 thread 身份）。
//! - 释放：会话族删除时用同一批 id 删账本行。漏释放只会让文件多留，不会少留。
//! - 清扫：每日一次。账本里没有、且写入超过宽限期的 blob 移入 `trash/`，隔日物理删除。
//!
//! 失效方向刻意选成「多留」：漏登记、漏释放、引用来源没覆盖到，最坏结果是文件多留一会儿；
//! 回填读盘失败时整轮清扫直接放弃，不做任何删除。已知保守点：thread 事件正文目录名对
//! 超长身份不可逆，这类引用记在合成 owner 上永不释放，只多占一点磁盘。
//!
//! 性能：登记与释放各是一次小事务（每轮几行）；清扫每小时只读一次状态行，真正干活每 20 小时
//! 一次，代价是列一次 `blobs/` 目录加一次 `DISTINCT` 查询；全量回填只在首次启用时做一次。

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, params_from_iter};

/// 账本文件名，与 `blobs/`、`previews/` 同级。
const LEDGER_FILE_NAME: &str = "refs.sqlite3";
/// 登记失败标记：存在即表示账本不完整，清扫前必须先按全量历史补偿回填。
const INCOMPLETE_MARKER_FILE: &str = ".refs-incomplete";
/// 回填合并的分批行数：一批一个事务，避免一次超长写事务把并行轮次的登记锁在后面。
const MERGE_BATCH_ROWS: usize = 500;
/// 宽限期：写入未满该时长的 blob 一律不动，覆盖「blob 已落盘、历史还没写完」的竞态。
pub(crate) const RECLAIM_GRACE_MS: u64 = 24 * 60 * 60 * 1_000;
/// sha256 的十六进制长度。
const SHA256_HEX_LENGTH: usize = 64;
/// 账本行主键表。
const LEDGER_DDL: &str = "
    CREATE TABLE IF NOT EXISTS attachment_refs (
        owner_id TEXT NOT NULL,
        sha256 TEXT NOT NULL,
        PRIMARY KEY (owner_id, sha256)
    );
    CREATE INDEX IF NOT EXISTS attachment_refs_sha ON attachment_refs(sha256);
    CREATE TABLE IF NOT EXISTS attachment_refs_state (
        state_key TEXT PRIMARY KEY NOT NULL,
        state_value TEXT NOT NULL
    );
";
/// 回填算法版本。算法或引用判定口径变化时递增，旧库会因此重扫一遍，而不是沿用旧结论。
const BACKFILL_ALGO_VERSION: &str = "2";
/// 状态行：回填完成时刻。
const STATE_BACKFILLED: &str = "backfilled_at_ms";
/// 状态行：回填算法版本；与当前版本不一致即视为未回填。
const STATE_BACKFILL_ALGO: &str = "backfill_algo";
/// 状态行：上次回填失败时刻；失败后退避一个清扫间隔再重试，避免每小时重扫全量历史。
const STATE_BACKFILL_FAILED: &str = "backfill_failed_at_ms";
/// 状态行：上次清扫时刻。
const STATE_SWEPT: &str = "swept_at_ms";
/// 单次清扫的 SQLite busy 等待上限。
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

#[path = "attachment_refs_scan.rs"]
mod scan;
#[path = "attachment_refs_sweep.rs"]
mod sweep_impl;
pub(crate) use sweep_impl::sweep;

/// 一轮附件清扫的结果，仅供日志与测试断言。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AttachmentSweepOutcome {
    /// 本轮回填登记的引用行数。
    pub(crate) backfilled_rows: usize,
    /// 本轮移入回收站的文件数。
    pub(crate) trashed: usize,
    /// 本轮从回收站物理删除的文件数。
    pub(crate) purged: usize,
}

/// 从 `archiveRef` 里取出 sha256。
///
/// 只认 `blobs/<64 位小写十六进制>.blob` 这一种形态：其余形态既不是内容寻址文件，
/// 也就没有账本口径可言，一律当作不可回收。
pub(crate) fn archive_sha(archive_ref: &str) -> Option<&str> {
    let rest = archive_ref.strip_prefix("blobs/")?;
    let sha = rest.strip_suffix(".blob")?;
    if sha.len() != SHA256_HEX_LENGTH || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(sha)
}

/// 登记本轮落盘的附件引用。
///
/// `owners` 是同一份引用的多个身份（session 与 thread），去重后逐个登记；两个都空或没有
/// 引用时不碰磁盘，因此纯文本轮次不付出任何 I/O。
///
/// # Errors
///
/// 账本打不开或写入失败时返回原因；调用方按「多留不删」口径只记警告，不阻断本轮。
pub(crate) fn record_turn_refs(
    archive_root: &Path,
    owners: &[&str],
    shas: &[String],
) -> Result<usize, String> {
    let owners = owners
        .iter()
        .map(|owner| owner.trim())
        .filter(|owner| !owner.is_empty())
        .collect::<BTreeSet<_>>();
    let shas = shas
        .iter()
        .map(|sha| sha.trim())
        .filter(|sha| sha.len() == SHA256_HEX_LENGTH)
        .collect::<BTreeSet<_>>();
    if owners.is_empty() || shas.is_empty() {
        return Ok(0);
    }
    let mut connection = open_ledger(archive_root)?;
    let transaction = connection
        .transaction()
        .map_err(|error| format!("附件引用账本事务启动失败：{error}"))?;
    {
        let mut statement = transaction
            .prepare_cached(
                "INSERT OR IGNORE INTO attachment_refs(owner_id, sha256) VALUES(?1, ?2)",
            )
            .map_err(|error| format!("附件引用账本准备写入失败：{error}"))?;
        for owner in &owners {
            for sha in &shas {
                statement
                    .execute((*owner, *sha))
                    .map_err(|error| format!("附件引用登记失败：{error}"))?;
            }
        }
    }
    transaction
        .commit()
        .map_err(|error| format!("附件引用账本提交失败：{error}"))?;
    Ok(owners.len().saturating_mul(shas.len()))
}

/// 释放一批身份名下的全部引用；账本还不存在时直接返回 0。
///
/// # Errors
///
/// 账本打不开或删除失败时返回原因。
pub(crate) fn drop_owners(archive_root: &Path, owners: &[String]) -> Result<usize, String> {
    let owners = owners
        .iter()
        .map(|owner| owner.trim())
        .filter(|owner| !owner.is_empty())
        .collect::<BTreeSet<_>>();
    if owners.is_empty() || !ledger_path(archive_root).is_file() {
        return Ok(0);
    }
    let mut connection = open_ledger(archive_root)?;
    let placeholders = placeholders(owners.len());
    let transaction = connection
        .transaction()
        .map_err(|error| format!("附件引用账本事务启动失败：{error}"))?;
    let deleted = transaction
        .execute(
            &format!("DELETE FROM attachment_refs WHERE owner_id IN ({placeholders})"),
            params_from_iter(owners.iter()),
        )
        .map_err(|error| format!("附件引用释放失败：{error}"))?;
    transaction
        .commit()
        .map_err(|error| format!("附件引用账本提交失败：{error}"))?;
    Ok(deleted)
}

/// 账本文件路径。
pub(crate) fn ledger_path(archive_root: &Path) -> PathBuf {
    archive_root.join(LEDGER_FILE_NAME)
}

/// 标记账本不完整：有轮次登记失败时由调用方落一个标记文件。
///
/// 写文件而不是写库：登记失败的原因通常就是库被锁或不可写，往同一个库写状态必然也失败。
/// 标记存在期间清扫会先按全量历史补偿回填，成功之前不删除任何文件。
pub(crate) fn mark_refs_incomplete(archive_root: &Path) {
    let path = archive_root.join(INCOMPLETE_MARKER_FILE);
    if let Err(error) = fs::write(&path, b"1") {
        axon_logger::warning(&format!("附件账本不完整标记写入失败：{error}"));
    }
}

fn incomplete_marker_path(archive_root: &Path) -> PathBuf {
    archive_root.join(INCOMPLETE_MARKER_FILE)
}

fn open_ledger(archive_root: &Path) -> Result<Connection, String> {
    fs::create_dir_all(archive_root).map_err(|error| format!("创建附件归档目录失败：{error}"))?;
    let connection = Connection::open(ledger_path(archive_root))
        .map_err(|error| format!("附件引用账本打开失败：{error}"))?;
    connection
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|error| format!("附件引用账本 busy timeout 配置失败：{error}"))?;
    // 记账是「每轮一次的小写入」：WAL 让读不挡写，NORMAL 让提交不必落 fsync。
    // 只有当前不是 WAL 时才切模式：切模式要拿排他锁，已 WAL 的库再切一次反而变贵。
    let mode = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
        .ok();
    if !mode.is_some_and(|mode| mode.eq_ignore_ascii_case("wal")) {
        // 设不上（网络盘、只读挂载等）就退回默认日志模式，记账功能不受影响。
        let _ = connection.pragma_update(None, "journal_mode", "WAL");
    }
    let _ = connection.pragma_update(None, "synchronous", "NORMAL");
    connection
        .execute_batch(LEDGER_DDL)
        .map_err(|error| format!("附件引用账本建表失败：{error}"))?;
    Ok(connection)
}

/// 登记一轮收口的附件引用。
///
/// 调用方只给身份与 `archiveRef`，归档根、身份去重、失败标记都在这里收口：收口路径因此
/// 不必知道账本的任何细节，也不会因为账本出问题而失败。
pub(crate) fn record_turn(session_id: &str, thread_id: &str, archive_refs: &[&str]) {
    let shas = archive_refs
        .iter()
        .filter_map(|archive_ref| archive_sha(archive_ref))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if shas.is_empty() {
        return;
    }
    let Some(archive_root) = axon_agent_runtime::default_attachment_archive_root() else {
        return;
    };
    let owners = [session_id.trim(), thread_id.trim()];
    if let Err(error) = record_turn_refs(&archive_root, &owners, &shas) {
        // 登记失败通常是库被并行写入锁住：落一个不完整标记，让下一次清扫先按全量历史
        // 补偿回填，补齐之前一个文件都不删。只警告，不阻断收口。
        mark_refs_incomplete(&archive_root);
        axon_logger::warning(&format!(
            "附件引用登记失败，已标记账本待补偿: session={session_id} error={error}"
        ));
    }
}

/// 释放一批身份名下的引用；解析不到归档根或失败都只记警告。
///
/// 定时清理与手工删除（`axon sessions delete`、`debug session prune --orphans`）必须走
/// 同一口径，并且只在历史文件全部删完之后调用：反过来先释放再删文件，就留下「引用没了、
/// 正文还在读」的空档，清扫可能把仍在被读的 blob 收走。
pub(crate) fn drop_refs(owners: &[String]) {
    let Some(archive_root) = axon_agent_runtime::default_attachment_archive_root() else {
        return;
    };
    if let Err(error) = drop_owners(&archive_root, owners) {
        axon_logger::warning(&format!("附件引用释放失败，文件保留到下一次清扫: {error}"));
    }
}

fn state_get(connection: &Connection, key: &str) -> Result<Option<String>, String> {
    let mut statement = connection
        .prepare_cached("SELECT state_value FROM attachment_refs_state WHERE state_key = ?1")
        .map_err(|error| format!("附件账本状态读取失败：{error}"))?;
    match statement.query_row([key], |row| row.get::<_, String>(0)) {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(format!("附件账本状态读取失败：{error}")),
    }
}

fn state_set(connection: &Connection, key: &str, value: u64) -> Result<(), String> {
    state_set_text(connection, key, &value.to_string())
}

fn state_set_text(connection: &Connection, key: &str, value: &str) -> Result<(), String> {
    connection
        .execute(
            "INSERT INTO attachment_refs_state(state_key, state_value) VALUES(?1, ?2)
             ON CONFLICT(state_key) DO UPDATE SET state_value = excluded.state_value",
            (key, value),
        )
        .map_err(|error| format!("附件账本状态写入失败：{error}"))?;
    Ok(())
}

fn referenced_shas(connection: &Connection) -> Result<HashSet<String>, String> {
    let mut statement = connection
        .prepare("SELECT DISTINCT sha256 FROM attachment_refs")
        .map_err(|error| format!("附件引用读取失败：{error}"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| format!("附件引用读取失败：{error}"))?;
    rows.collect::<rusqlite::Result<HashSet<_>>>()
        .map_err(|error| format!("附件引用读取失败：{error}"))
}

/// 把回填结果并进账本，按批提交。
///
/// 只插入不清空：回填是全量扫描，但扫描开始之后仍可能有在途轮次登记了新引用（那一轮
/// 的历史文件还没写完）。清表会把这些行抹掉，进而让刚写入的 blob 被判成孤儿。
///
/// 分批的理由是并发：多个会话同时收口时也在这个库上写，一个上万行的大事务会把它们的
/// 登记锁在 busy_timeout 里；每批一个事务把写锁持有时间压到毫秒级。
fn merge_all(connection: &mut Connection, rows: &BTreeSet<(String, String)>) -> Result<(), String> {
    let rows = rows.iter().collect::<Vec<_>>();
    for chunk in rows.chunks(MERGE_BATCH_ROWS) {
        let transaction = connection
            .transaction()
            .map_err(|error| format!("附件账本回填事务启动失败：{error}"))?;
        {
            let mut statement = transaction
                .prepare_cached(
                    "INSERT OR IGNORE INTO attachment_refs(owner_id, sha256) VALUES(?1, ?2)",
                )
                .map_err(|error| format!("附件账本回填准备写入失败：{error}"))?;
            for (owner, sha) in chunk {
                statement
                    .execute((owner.as_str(), sha.as_str()))
                    .map_err(|error| format!("附件账本回填失败：{error}"))?;
            }
        }
        transaction
            .commit()
            .map_err(|error| format!("附件账本回填提交失败：{error}"))?;
    }
    Ok(())
}

fn placeholders(count: usize) -> String {
    let mut text = String::with_capacity(count.saturating_mul(3));
    for index in 0..count {
        if index > 0 {
            text.push(',');
        }
        text.push('?');
    }
    text
}

#[cfg(test)]
#[path = "attachment_refs_tests.rs"]
mod tests;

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
    time::{Duration, UNIX_EPOCH},
};

use rusqlite::{Connection, params_from_iter};

/// 账本文件名，与 `blobs/`、`previews/` 同级。
const LEDGER_FILE_NAME: &str = "refs.sqlite3";
/// 登记失败标记：存在即表示账本不完整，清扫前必须先按全量历史补偿回填。
const INCOMPLETE_MARKER_FILE: &str = ".refs-incomplete";
/// 回填合并的分批行数：一批一个事务，避免一次超长写事务把并行轮次的登记锁在后面。
const MERGE_BATCH_ROWS: usize = 500;
/// 回收站目录名。
const TRASH_DIR_NAME: &str = "trash";
/// 内容归档子目录名；与 `AttachmentBlobStore` 同源口径。
const BLOB_DIR_NAME: &str = "blobs";
/// 附件归档目录名；与 `default_attachment_archive_root` 的最后一段同源。
const ATTACHMENTS_DIR_NAME: &str = "attachments";
/// 历史事件正文目录名；与 `thread_event_body` 同源口径。
const THREAD_BODY_DIR_NAME: &str = "thread-bodies";
/// 会话上下文根目录名。
const SESSIONS_DIR_NAME: &str = "sessions";
/// 归档窗口子目录名；与 agent runtime 同源常量。
const ARCHIVED_HISTORY_DIR_NAME: &str = axon_agent_runtime::ARCHIVED_HISTORY_DIR_NAME;
/// 宽限期：写入未满该时长的 blob 一律不动，覆盖「blob 已落盘、历史还没写完」的竞态。
pub(crate) const RECLAIM_GRACE_MS: u64 = 24 * 60 * 60 * 1_000;
/// 清扫最小间隔：20 小时，容忍定时抖动的同时保证每天最多一轮。
const SWEEP_INTERVAL_MS: u64 = 20 * 60 * 60 * 1_000;
/// 一天毫秒数，用于回收站分桶。
const DAY_MS: u64 = 24 * 60 * 60 * 1_000;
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
/// 引用前缀与后缀，与 `AttachmentIngressRuntime::project_for_model` 同源口径。
const ARCHIVE_REF_PREFIX: &[u8] = b"blobs/";
const ARCHIVE_REF_SUFFIX: &[u8] = b".blob";
/// 单次清扫的 SQLite busy 等待上限。
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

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

/// 执行一轮附件清扫。
///
/// 历史根目录由归档根反推（`<root>/data/attachments` 的祖父目录），不接受调用方另传：
/// 附件归档路径来自用户主目录，而运行根可以被 `--root` 改写，两者一旦不同源，
/// 「在 A 树扫历史、到 B 树删文件」就会把仍被引用的正文当成孤儿（2026-11-30 真实事故：
/// 临时 root 的验证运行扫到空历史，回收了主目录里仍被引用的 3 个 blob）。
/// 路径不符合约定时整轮放弃，一个文件都不删。
///
/// 顺序固定：先清回收站里过期的文件（释放磁盘），再按需回填账本，最后按引用回收孤儿。
/// 回填失败立即返回错误且不写完成状态，因此下一轮会重试，期间不会有文件被删。
///
/// # Errors
///
/// 归档路径不符合约定、账本读写、目录遍历或文件搬移失败时返回原因。调用方只记警告，
/// 不阻断整轮清理。
pub(crate) fn sweep(archive_root: &Path, now_ms: u64) -> Result<AttachmentSweepOutcome, String> {
    let mut outcome = AttachmentSweepOutcome::default();
    if !archive_root.is_dir() {
        return Ok(outcome);
    }
    let root = history_root_for(archive_root).ok_or_else(|| {
        format!(
            "附件归档路径不符合 <root>/data/attachments 约定，放弃回收：{}",
            archive_root.display()
        )
    })?;
    outcome.purged = purge_trash(archive_root, now_ms)?;
    let mut connection = open_ledger(archive_root)?;
    let incomplete = incomplete_marker_path(archive_root).is_file();
    let algorithm = state_get(&connection, STATE_BACKFILL_ALGO)?;
    let backfilled = state_get(&connection, STATE_BACKFILLED)?.is_some()
        && algorithm.as_deref() == Some(BACKFILL_ALGO_VERSION);
    if incomplete || !backfilled {
        let failed_at = state_get(&connection, STATE_BACKFILL_FAILED)?
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        if now_ms.saturating_sub(failed_at) < SWEEP_INTERVAL_MS {
            // 上一次回填失败：退避期内不重试，也不删除任何文件（失败即放弃）。
            return Ok(outcome);
        }
        match collect_history_refs(&root) {
            Ok(rows) => {
                merge_all(&mut connection, &rows)?;
                state_set(&connection, STATE_BACKFILLED, now_ms)?;
                state_set_text(&connection, STATE_BACKFILL_ALGO, BACKFILL_ALGO_VERSION)?;
                // 账本补齐之后才摘标记：标记还在，清扫就一直不做回收。
                let _ = fs::remove_file(incomplete_marker_path(archive_root));
                outcome.backfilled_rows = rows.len();
            }
            Err(error) => {
                state_set(&connection, STATE_BACKFILL_FAILED, now_ms)?;
                return Err(error);
            }
        }
    }
    let last_swept = state_get(&connection, STATE_SWEPT)?
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if now_ms.saturating_sub(last_swept) < SWEEP_INTERVAL_MS {
        return Ok(outcome);
    }
    let referenced = referenced_shas(&connection)?;
    outcome.trashed = trash_unreferenced(archive_root, &referenced, now_ms)?;
    state_set(&connection, STATE_SWEPT, now_ms)?;
    Ok(outcome)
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

/// 由归档根反推运行根：只接受 `<root>/data/attachments` 这一种布局。
///
/// 反推而不是接受调用方传入，是为了让「扫哪棵树的历史」与「删哪棵树里的文件」必然同源。
pub(crate) fn history_root_for(archive_root: &Path) -> Option<PathBuf> {
    let data_dir = archive_root.parent()?;
    if data_dir.file_name()? != axon_config::AXON_RUNTIME_DATA_DIR {
        return None;
    }
    let leaf = archive_root.file_name()?;
    if leaf != ATTACHMENTS_DIR_NAME {
        return None;
    }
    data_dir.parent().map(Path::to_path_buf)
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

/// 把不被引用且超过宽限期的 blob 移入回收站；非内容寻址文件一律不动。
fn trash_unreferenced(
    archive_root: &Path,
    referenced: &HashSet<String>,
    now_ms: u64,
) -> Result<usize, String> {
    let blobs = archive_root.join(BLOB_DIR_NAME);
    if !blobs.is_dir() {
        return Ok(0);
    }
    let mut trashed = 0_usize;
    let mut bucket: Option<PathBuf> = None;
    let entries = fs::read_dir(&blobs).map_err(|error| format!("读取附件归档目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取附件归档条目失败：{error}"))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(sha) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".blob"))
            .filter(|sha| sha.len() == SHA256_HEX_LENGTH)
        else {
            continue;
        };
        if referenced.contains(sha) || !is_expired(&path, now_ms)? {
            continue;
        }
        let directory = match &bucket {
            Some(directory) => directory.clone(),
            None => {
                let directory = archive_root
                    .join(TRASH_DIR_NAME)
                    .join((now_ms / DAY_MS).to_string());
                fs::create_dir_all(&directory)
                    .map_err(|error| format!("创建附件回收站失败：{error}"))?;
                bucket = Some(directory.clone());
                directory
            }
        };
        let target = directory.join(path.file_name().unwrap_or_default());
        fs::rename(&path, &target).map_err(|error| format!("移入附件回收站失败：{error}"))?;
        trashed = trashed.saturating_add(1);
    }
    Ok(trashed)
}

/// 物理删除超过宽限期的回收站桶，并清掉空桶。
///
/// 判据用桶名（搬入日期）而不是文件 mtime：刚搬进回收站的文件 mtime 还是它作为 blob 的
/// 写入时刻，用 mtime 判会让"刚进站"的旧文件立刻被删，宽限期形同虚设。
fn purge_trash(archive_root: &Path, now_ms: u64) -> Result<usize, String> {
    let trash = archive_root.join(TRASH_DIR_NAME);
    if !trash.is_dir() {
        return Ok(0);
    }
    let cutoff_ms = now_ms.saturating_sub(RECLAIM_GRACE_MS);
    let mut purged = 0_usize;
    let buckets = fs::read_dir(&trash).map_err(|error| format!("读取附件回收站失败：{error}"))?;
    for bucket in buckets {
        let bucket = bucket.map_err(|error| format!("读取附件回收站条目失败：{error}"))?;
        let bucket_path = bucket.path();
        if !bucket_path.is_dir() {
            continue;
        }
        let Some(day) = bucket_path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        if day.saturating_mul(DAY_MS) >= cutoff_ms {
            continue;
        }
        let files =
            fs::read_dir(&bucket_path).map_err(|error| format!("读取附件回收站桶失败：{error}"))?;
        for file in files {
            let file = file.map_err(|error| format!("读取附件回收站文件失败：{error}"))?;
            let path = file.path();
            if path.is_file() && fs::remove_file(&path).is_ok() {
                purged = purged.saturating_add(1);
            }
        }
        let _ = fs::remove_dir(&bucket_path);
    }
    Ok(purged)
}

/// 文件写入时刻是否早于「保留宽限」边界。
fn is_expired(path: &Path, now_ms: u64) -> Result<bool, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("读取附件元信息失败：{error}"))?;
    let modified = metadata
        .modified()
        .map_err(|error| format!("读取附件修改时间失败：{error}"))?;
    let modified_ms = modified
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    Ok(modified_ms < u128::from(now_ms.saturating_sub(RECLAIM_GRACE_MS)))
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

/// 扫描存活历史，产出 `(owner, sha256)` 全集。
///
/// 覆盖三类载体：thread 分片事件、会话归档窗口、thread 事件正文。任一文件读不出来都
/// 视为整轮回填失败（返回错误），绝不在「知识不完整」的前提下回收文件。
fn collect_history_refs(root: &Path) -> Result<BTreeSet<(String, String)>, String> {
    let mut rows = BTreeSet::new();
    let threads_dir = axon_session::JsonlThreadEventStore::path(root);
    collect_thread_shards(&threads_dir, &mut rows)?;
    collect_thread_bodies(&threads_dir, &mut rows)?;
    collect_archived_windows(&root.join(SESSIONS_DIR_NAME), &mut rows)?;
    Ok(rows)
}

fn collect_thread_shards(
    threads_dir: &Path,
    rows: &mut BTreeSet<(String, String)>,
) -> Result<(), String> {
    if !threads_dir.is_dir() {
        return Ok(());
    }
    let entries =
        fs::read_dir(threads_dir).map_err(|error| format!("读取 thread 分片目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取 thread 分片条目失败：{error}"))?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("jsonl") {
            continue;
        }
        let owner = path
            .file_stem()
            .and_then(|value| value.to_str())
            .map(owner_from_shard_stem)
            .unwrap_or_else(|| format!("thread:{}", path.display()));
        let bytes = fs::read(&path)
            .map_err(|error| format!("读取 thread 分片 {} 失败：{error}", path.display()))?;
        collect_refs_from_bytes(&bytes, &owner, rows);
    }
    Ok(())
}

/// thread 事件正文按「一行一帧」压缩存放，解压后与分片同样做文本扫描。
fn collect_thread_bodies(
    threads_dir: &Path,
    rows: &mut BTreeSet<(String, String)>,
) -> Result<(), String> {
    let bodies = threads_dir
        .parent()
        .map(|parent| parent.join(THREAD_BODY_DIR_NAME))
        .unwrap_or_else(|| threads_dir.join(THREAD_BODY_DIR_NAME));
    if !bodies.is_dir() {
        return Ok(());
    }
    let entries =
        fs::read_dir(&bodies).map_err(|error| format!("读取 thread 正文目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取 thread 正文条目失败：{error}"))?;
        let directory = entry.path();
        if !directory.is_dir() {
            continue;
        }
        let owner = directory
            .file_name()
            .and_then(|value| value.to_str())
            .map(|name| decode_hex(name).unwrap_or_else(|| format!("thread-body:{name}")))
            .unwrap_or_else(|| format!("thread-body:{}", directory.display()));
        let files = fs::read_dir(&directory)
            .map_err(|error| format!("读取 thread 正文文件失败：{error}"))?;
        for file in files {
            let file = file.map_err(|error| format!("读取 thread 正文文件失败：{error}"))?;
            let path = file.path();
            if !path.is_file() {
                continue;
            }
            let bytes = fs::read(&path)
                .map_err(|error| format!("读取 thread 正文 {} 失败：{error}", path.display()))?;
            let scan = axon_eventlog::scan_frames(&bytes)
                .map_err(|error| format!("扫描 thread 正文 {} 失败：{error}", path.display()))?;
            for span in scan.frames {
                let plain =
                    axon_eventlog::decode_frame(&bytes[span.start..span.end]).map_err(|error| {
                        format!("解压 thread 正文 {} 失败：{error}", path.display())
                    })?;
                collect_refs_from_bytes(&plain, &owner, rows);
            }
        }
    }
    Ok(())
}

fn collect_archived_windows(
    sessions_dir: &Path,
    rows: &mut BTreeSet<(String, String)>,
) -> Result<(), String> {
    if !sessions_dir.is_dir() {
        return Ok(());
    }
    let sessions =
        fs::read_dir(sessions_dir).map_err(|error| format!("读取会话目录失败：{error}"))?;
    for session in sessions {
        let session = session.map_err(|error| format!("读取会话目录条目失败：{error}"))?;
        let directory = session.path();
        if !directory.is_dir() {
            continue;
        }
        let Some(owner) = directory
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        let archived = directory.join(ARCHIVED_HISTORY_DIR_NAME);
        if !archived.is_dir() {
            continue;
        }
        let files =
            fs::read_dir(&archived).map_err(|error| format!("读取归档窗口失败：{error}"))?;
        for file in files {
            let file = file.map_err(|error| format!("读取归档窗口条目失败：{error}"))?;
            let path = file.path();
            if path.extension().and_then(|value| value.to_str()) != Some("jsonl") {
                continue;
            }
            let bytes = fs::read(&path)
                .map_err(|error| format!("读取归档窗口 {} 失败：{error}", path.display()))?;
            collect_refs_from_bytes(&bytes, &owner, rows);
        }
    }
    Ok(())
}

/// 在文本里找 `blobs/<64 位十六进制>.blob`，命中即登记到当前 owner 名下。
fn collect_refs_from_bytes(bytes: &[u8], owner: &str, rows: &mut BTreeSet<(String, String)>) {
    let mut index = 0_usize;
    while let Some(offset) = find_bytes(&bytes[index..], ARCHIVE_REF_PREFIX) {
        let start = index.saturating_add(offset);
        let sha_start = start.saturating_add(ARCHIVE_REF_PREFIX.len());
        let sha_end = sha_start.saturating_add(SHA256_HEX_LENGTH);
        if sha_end <= bytes.len()
            && bytes.get(sha_end..sha_end.saturating_add(ARCHIVE_REF_SUFFIX.len()))
                == Some(ARCHIVE_REF_SUFFIX)
        {
            let candidate = &bytes[sha_start..sha_end];
            if candidate.iter().all(u8::is_ascii_hexdigit)
                && let Ok(sha) = std::str::from_utf8(candidate)
            {
                rows.insert((owner.to_owned(), sha.to_owned()));
            }
        }
        index = start.saturating_add(ARCHIVE_REF_PREFIX.len());
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// 分片文件名形如 `<身份十六进制>.000000.jsonl`；解不出来时退回原始名字当 owner。
fn owner_from_shard_stem(stem: &str) -> String {
    let encoded = stem.split('.').next().unwrap_or(stem);
    decode_hex(encoded).unwrap_or_else(|| format!("thread:{stem}"))
}

fn decode_hex(encoded: &str) -> Option<String> {
    if encoded.is_empty() || !encoded.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    let raw = encoded.as_bytes();
    let mut index = 0_usize;
    while index < raw.len() {
        let high = (raw[index] as char).to_digit(16)?;
        let low = (raw[index + 1] as char).to_digit(16)?;
        bytes.push(u8::try_from(high * 16 + low).ok()?);
        index += 2;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
#[path = "attachment_refs_tests.rs"]
mod tests;

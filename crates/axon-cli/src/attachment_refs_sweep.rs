//! 附件孤儿回收：按引用账本把无人引用的 blob 移入回收站，再按日清空。
//!
//! 历史根由归档根反推，保证「扫哪棵树」与「删哪棵树」同源；推不出来就整轮放弃。

use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use super::*;

/// 回收站目录名。
pub(super) const TRASH_DIR_NAME: &str = "trash";

/// 内容归档子目录名；与 `AttachmentBlobStore` 同源口径。
pub(super) const BLOB_DIR_NAME: &str = "blobs";

/// 附件归档目录名；与 `default_attachment_archive_root` 的最后一段同源。
pub(super) const ATTACHMENTS_DIR_NAME: &str = "attachments";

/// 清扫最小间隔：20 小时，容忍定时抖动的同时保证每天最多一轮。
pub(super) const SWEEP_INTERVAL_MS: u64 = 20 * 60 * 60 * 1_000;

/// 一天毫秒数，用于回收站分桶。
pub(super) const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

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
        match super::scan::collect_history_refs(&root) {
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

/// 由归档根反推运行根：只接受 `<root>/data/attachments` 这一种布局。
///
/// 反推而不是接受调用方传入，是为了让「扫哪棵树的历史」与「删哪棵树里的文件」必然同源。
fn history_root_for(archive_root: &Path) -> Option<PathBuf> {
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

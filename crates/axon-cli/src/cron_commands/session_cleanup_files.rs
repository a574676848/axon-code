//! 会话保留清理的文件面：日志、临时目录与内容归档。
//!
//! 目标态要求 `~/.axon` 下所有数据与日志都有界：SQLite 事实表由
//! `runtime_cleanup` 清理，日志与缓存文件由本模块按同一保留期回收。
//!
//! 文件面口径：`logs`、`tmp`、`archive` 三个目录在保留期之外
//! **整体清空**，不再按文件名白名单挑选，旧实现的 `axon-*.log` 与
//! `*.shell.log` 白名单会让同目录的 `desktop-ui-failure.jsonl` 永久滞留。
//! 唯一例外是 `%TEMP%/tee` 回退目录：那里是进程临时区、可能与其他程序混放，
//! 仍按本工具后缀回收。
//!
//! `attachments` 刻意不参与按时间回收。那里的内容是会话正文而不是缓存：thread 历史用
//! `archiveRef`（`blobs/<sha256>.blob`）长期引用它，图片在每次 Provider 请求时按引用现读。
//! 会话保留期是 7 天而文件期只有 3 天，按修改时间删除必然让 3 到 7 天之间的会话失去正文，
//! 且删除不可逆（真机回执：2026-11-29 15:43 与 17:25 两轮报「本地图片附件读取失败」）。
//! 附件的回收只能按引用进行（会话未被清理就不得删除），在引用追踪落地之前一律不删。

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use rusqlite::Connection;

/// 日志目录，位于运行态 data 根之下。
const LOG_DIRECTORY: &str = "logs";
/// 缓存目录，位于运行态根之下。
const CACHE_DIRECTORY: &str = "cache";
const MCP_SCHEMA_CACHE_FILE: &str = "mcp_tool_schemas.sqlite3";
/// TUI 运行态临时目录，位于运行态 data 根之下。
const TMP_DIRECTORY: &str = "tmp";
/// 内容归档目录，位于运行态 data 根之下；复用 agent runtime 的归档目录名，避免两处漂移。
const CONTENT_ARCHIVE_DIRECTORY: &str = axon_agent_runtime::CONTENT_ARCHIVE_DIR_NAME;
/// Shell 完整输出归档子目录（位于日志根之下）；复用 agent runtime 常量避免两处漂移。
const SHELL_ARTIFACT_DIRECTORY: &str = axon_agent_runtime::SHELL_ARTIFACT_DIR_NAME;
/// Shell 归档文件后缀；仅用于回收进程临时目录下的回退归档。
const SHELL_ARTIFACT_FILE_SUFFIX: &str = axon_agent_runtime::SHELL_ARTIFACT_FILE_SUFFIX;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// 文件面清理计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FileCleanupCounts {
    pub(crate) log_files: usize,
    pub(crate) temp_entries: usize,
    pub(crate) mcp_schema_rows: usize,
    pub(crate) archive_files: usize,
    pub(crate) shell_artifact_files: usize,
}

/// 按保留期回收日志、临时文件与陈旧缓存。
pub(crate) fn cleanup_runtime_files(
    root: &Path,
    cutoff_ms: u64,
) -> Result<FileCleanupCounts, String> {
    run_file_cleanup(root, cutoff_ms, false, &std::env::temp_dir())
}

/// 只统计将要回收的文件与缓存行，不产生任何写入。
pub(crate) fn count_runtime_files(
    root: &Path,
    cutoff_ms: u64,
) -> Result<FileCleanupCounts, String> {
    run_file_cleanup(root, cutoff_ms, true, &std::env::temp_dir())
}

fn run_file_cleanup(
    root: &Path,
    cutoff_ms: u64,
    dry_run: bool,
    fallback_root: &Path,
) -> Result<FileCleanupCounts, String> {
    let data_root = root.join(axon_config::AXON_RUNTIME_DATA_DIR);
    // Shell 归档可能落在两处：注入了日志根时在 `<data>/logs/tee`（已被 logs 递归覆盖），
    // 否则回退到进程临时目录下的同名子目录（见 `create_artifact`）。回退处按后缀回收：
    // 那里可能与无关产物混放，不能整目录清空。
    //
    // `fallback_root` 显式传入而非在函数内取 `std::env::temp_dir()`：否则任何调用方
    // （含测试）都会以真实进程临时目录为作用域，把无关产物一并删除。
    let shell_artifact_files = cleanup_expired_shell_artifacts(
        &fallback_root.join(SHELL_ARTIFACT_DIRECTORY),
        cutoff_ms,
        dry_run,
    )?;
    // 进程资源遥测样本属于可重建的诊断数据，与日志同族、同一保留期回收。
    let log_files =
        cleanup_expired_files_recursive(&data_root.join(LOG_DIRECTORY), cutoff_ms, dry_run)?
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_resource_metrics::RESOURCE_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // Thread 读写遥测与资源遥测同族：都是按日分片的运行态样本，
            // 同样按保留期回收，否则每轮两条样本会一直堆在磁盘上。
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_thread_io_metrics::THREAD_IO_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // Prompt cache 遥测是每次 provider 请求一条的按日分片样本，同样按保留期回收。
            .saturating_add(cleanup_expired_files_recursive(
                &data_root.join(crate::runtime_prompt_cache_metrics::PROMPT_CACHE_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?)
            // 存量安装把 thread 读写遥测写在运行根根目录下；那份目录同样按保留期回收，
            // 否则样本搬走后旧目录会永久留在磁盘上。
            .saturating_add(cleanup_expired_files_recursive(
                &root.join(crate::runtime_thread_io_metrics::THREAD_IO_METRICS_DIR_NAME),
                cutoff_ms,
                dry_run,
            )?);
    let counts = FileCleanupCounts {
        log_files,
        temp_entries: cleanup_expired_temp_entries(
            &data_root.join(TMP_DIRECTORY),
            cutoff_ms,
            dry_run,
        )?,
        mcp_schema_rows: cleanup_mcp_schema_cache(
            &root.join(CACHE_DIRECTORY).join(MCP_SCHEMA_CACHE_FILE),
            cutoff_ms,
            dry_run,
        )?,
        // `data/archive/session-events/` 存放运行态事件外置正文（与 SQLite 7 天保留期绑定）
        // 及 `.jsonl.zst` 离线归档，必须由事件归档与会话族清理闭环回收，不得按 3 天文件期误删。
        archive_files: cleanup_expired_files_recursive_excluding(
            &data_root.join(CONTENT_ARCHIVE_DIRECTORY),
            cutoff_ms,
            dry_run,
            Some(axon_session::SESSION_EVENT_ARCHIVE_SUBDIR),
        )?,
        shell_artifact_files,
    };
    if !dry_run {
        reclaim_attachment_archives(root);
    }
    Ok(counts)
}

/// 附件归档按引用回收。
///
/// 这里只是每日一次的入口：是否真的回收由账本决定（每日最多一轮，其余时间只清回收站）。
/// 失败只记警告，绝不因为附件回收出问题让整轮清理报错；回填读不到历史时模块内部直接放弃，
/// 一个文件都不会删。
fn reclaim_attachment_archives(root: &Path) {
    let Some(archive_root) = axon_agent_runtime::default_attachment_archive_root() else {
        return;
    };
    match crate::attachment_refs::sweep(root, &archive_root, axon_time::unix_now_ms()) {
        Ok(outcome) if outcome.trashed > 0 || outcome.purged > 0 => {
            axon_logger::info(&format!(
                "附件归档回收: trashed={} purged={} backfilled_rows={}",
                outcome.trashed, outcome.purged, outcome.backfilled_rows
            ));
        }
        Ok(_) => {}
        Err(error) => {
            axon_logger::warning(&format!("附件归档回收失败，本轮不删除任何文件: {error}"))
        }
    }
}

/// 递归回收目录下所有超出保留期的文件，目录本身保留。
///
/// 只按时间判定、不按文件名挑选：调用方（logs / archive / attachments）已由
/// 保留期划定作用域，白名单只会留下同目录的漏网文件。
fn cleanup_expired_files_recursive(
    dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
) -> Result<usize, String> {
    cleanup_expired_files_recursive_excluding(dir, cutoff_ms, dry_run, None)
}

fn cleanup_expired_files_recursive_excluding(
    dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
    skip_root_subdir: Option<&str>,
) -> Result<usize, String> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut files = Vec::new();
    collect_expired_files(dir, cutoff_ms, skip_root_subdir, &mut files)?;
    let mut deleted = 0usize;
    for path in files {
        // 单个文件删除失败不阻断整轮清理（可能被并发持锁），与其余目录口径一致。
        if dry_run || fs::remove_file(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    Ok(deleted)
}

fn cleanup_expired_temp_entries(
    tmp_dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
) -> Result<usize, String> {
    if !tmp_dir.is_dir() {
        return Ok(0);
    }
    let mut files = Vec::new();
    collect_expired_files(tmp_dir, cutoff_ms, None, &mut files)?;
    let mut directories = Vec::new();
    collect_expired_directories(tmp_dir, cutoff_ms, &mut directories)?;
    // 目录按深度倒序回收，保证父目录在子目录之后删除。
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    let mut deleted = 0usize;
    for path in files {
        if dry_run {
            deleted = deleted.saturating_add(1);
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    for path in directories {
        if dry_run {
            deleted = deleted.saturating_add(1);
            continue;
        }
        if fs::remove_dir(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    Ok(deleted)
}

fn collect_expired_files(
    dir: &Path,
    cutoff_ms: u64,
    skip_root_subdir: Option<&str>,
    expired: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|error| format!("读取临时目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取临时目录失败：{error}"))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取临时目录项失败：{error}"))?;
        if file_type.is_dir() {
            if skip_root_subdir.is_some_and(|skip| entry.file_name() == skip) {
                continue;
            }
            collect_expired_files(&path, cutoff_ms, None, expired)?;
            continue;
        }
        if is_expired(&path, cutoff_ms) {
            expired.push(path);
        }
    }
    Ok(())
}

fn collect_expired_directories(
    dir: &Path,
    cutoff_ms: u64,
    expired: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|error| format!("读取临时目录失败：{error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取临时目录失败：{error}"))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取临时目录项失败：{error}"))?;
        if !file_type.is_dir() {
            continue;
        }
        collect_expired_directories(&path, cutoff_ms, expired)?;
        if is_expired(&path, cutoff_ms) {
            expired.push(path);
        }
    }
    Ok(())
}

fn cleanup_mcp_schema_cache(path: &Path, cutoff_ms: u64, dry_run: bool) -> Result<usize, String> {
    if !path.is_file() {
        return Ok(0);
    }
    let cutoff_ms = i64::try_from(cutoff_ms).unwrap_or(i64::MAX);
    let connection = Connection::open(path).map_err(|_| "MCP Schema 缓存打开失败".to_owned())?;
    connection
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|_| "MCP Schema 缓存 busy timeout 配置失败".to_owned())?;
    if dry_run {
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM mcp_schema_cache WHERE refreshed_at_ms < ?1",
                [cutoff_ms],
                |row| row.get(0),
            )
            .map_err(|_| "MCP Schema 缓存统计失败".to_owned())?;
        return Ok(usize::try_from(count).unwrap_or(usize::MAX));
    }
    connection
        .execute(
            "DELETE FROM mcp_schema_cache WHERE refreshed_at_ms < ?1",
            [cutoff_ms],
        )
        .map_err(|_| "MCP Schema 缓存清理失败".to_owned())
}

/// 回收超出保留期的 shell 完整输出归档。
///
/// 只处理后缀匹配的文件，同目录下的其他内容一律不动，该目录既可能落在
/// `<data>/logs/tee`（此时已被 logs 递归覆盖），也可能回退到进程临时目录，
/// 后者与其他程序产物混放，不能整目录清空。
fn cleanup_expired_shell_artifacts(
    artifact_dir: &Path,
    cutoff_ms: u64,
    dry_run: bool,
) -> Result<usize, String> {
    if !artifact_dir.is_dir() {
        return Ok(0);
    }
    let entries =
        fs::read_dir(artifact_dir).map_err(|error| format!("读取归档目录失败：{error}"))?;
    let mut deleted = 0usize;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取归档目录失败：{error}"))?;
        let path = entry.path();
        if !path.is_file() || !is_shell_artifact_file(&path) || !is_expired(&path, cutoff_ms) {
            continue;
        }
        // 单个文件删除失败不阻断整轮清理（可能被并发持锁），与归档目录的处理口径一致。
        if dry_run || fs::remove_file(&path).is_ok() {
            deleted = deleted.saturating_add(1);
        }
    }
    Ok(deleted)
}

fn is_shell_artifact_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(SHELL_ARTIFACT_FILE_SUFFIX))
}

fn is_expired(path: &Path, cutoff_ms: u64) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    let Ok(modified_ms) = modified.duration_since(UNIX_EPOCH) else {
        return false;
    };
    modified_ms.as_millis() < u128::from(cutoff_ms)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::Connection;

    use super::*;

    fn write_file(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().expect("路径应含父目录")).expect("测试目录应可创建");
        fs::write(path, content).expect("测试文件应可写入");
    }

    /// 测试专用：把 shell 归档的**临时回退根**隔离到 `root` 之下。
    ///
    /// 直接调用公开入口会以真实进程临时目录为作用域，把无关产物一并删除：
    /// 那是测试污染真实环境，必须隔离。
    fn cleanup_runtime_files_isolated(
        root: &Path,
        cutoff_ms: u64,
    ) -> Result<FileCleanupCounts, String> {
        run_file_cleanup(root, cutoff_ms, false, &root.join("isolated-temp"))
    }

    fn count_runtime_files_isolated(
        root: &Path,
        cutoff_ms: u64,
    ) -> Result<FileCleanupCounts, String> {
        run_file_cleanup(root, cutoff_ms, true, &root.join("isolated-temp"))
    }

    /// 把文件修改时间回拨到纪元初，模拟超出保留期的历史文件。
    fn age_file(path: &Path) {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("测试文件应可打开");
        file.set_modified(UNIX_EPOCH + Duration::from_millis(1))
            .expect("测试文件应可回拨修改时间");
    }

    #[test]
    fn expired_logs_and_temp_files_are_removed_but_attachments_survive() {
        let root = axon_test_support::test_temp_dir();
        let logs = root.path().join("data").join("logs");
        write_file(&logs.join("axon-2020-01-01.log"), "旧日志");
        age_file(&logs.join("axon-2020-01-01.log"));
        write_file(&logs.join("axon-2999-01-01.log"), "新日志");
        write_file(&logs.join("desktop-ui-failure.jsonl"), "旧诊断");
        age_file(&logs.join("desktop-ui-failure.jsonl"));
        write_file(&logs.join("other.log"), "保留期内的其他文件");
        let tee = logs.join(SHELL_ARTIFACT_DIRECTORY);
        write_file(&tee.join("stale.shell.log"), "旧归档");
        age_file(&tee.join("stale.shell.log"));
        let tmp = root.path().join("data").join("tmp");
        write_file(&tmp.join("stale.bin"), "旧临时文件");
        age_file(&tmp.join("stale.bin"));
        let archive = root.path().join("data").join("archive");
        write_file(&archive.join("old.log"), "旧工具输出");
        age_file(&archive.join("old.log"));
        write_file(&archive.join("new.log"), "新工具输出");
        // 附件归档属于会话正文：thread 历史用 archiveRef 长期引用 blob，
        // 按修改时间回收会把 3 到 7 天之间的会话正文删掉，因此这里必须整体保留。
        let attachments = root.path().join("data").join("attachments");
        write_file(&attachments.join("old.png"), "旧附件");
        age_file(&attachments.join("old.png"));
        write_file(
            &attachments.join("blobs").join("aged.blob"),
            "历史仍引用的图片",
        );
        age_file(&attachments.join("blobs").join("aged.blob"));

        let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

        assert_eq!(
            counts.log_files, 3,
            "logs 下过期文件（含 tee 与 jsonl）都要回收"
        );
        assert_eq!(counts.temp_entries, 1);
        assert_eq!(counts.archive_files, 1);
        assert!(!logs.join("axon-2020-01-01.log").exists());
        assert!(!logs.join("desktop-ui-failure.jsonl").exists());
        assert!(!tee.join("stale.shell.log").exists());
        assert!(logs.join("axon-2999-01-01.log").exists());
        assert!(logs.join("other.log").exists(), "保留期内的文件不得被删除");
        assert!(!tmp.join("stale.bin").exists());
        assert!(!archive.join("old.log").exists());
        assert!(archive.join("new.log").exists());
        assert!(
            attachments.join("old.png").exists(),
            "附件归档不参与按时间回收"
        );
        assert!(
            attachments.join("blobs").join("aged.blob").exists(),
            "被历史引用的 blob 不因超期被删除"
        );
    }

    #[test]
    fn dry_run_reports_without_deleting() {
        let root = axon_test_support::test_temp_dir();
        let logs = root.path().join("data").join("logs");
        write_file(&logs.join("axon-2020-01-01.log"), "旧日志");
        age_file(&logs.join("axon-2020-01-01.log"));
        let archive = root.path().join("data").join("archive");
        write_file(&archive.join("old.log"), "旧工具输出");
        age_file(&archive.join("old.log"));

        let counts = count_runtime_files_isolated(root.path(), 100).expect("dry-run 应成功");

        assert_eq!(counts.log_files, 1);
        assert_eq!(counts.archive_files, 1);
        assert!(logs.join("axon-2020-01-01.log").exists());
        assert!(archive.join("old.log").exists());
    }

    #[test]
    fn stale_mcp_schema_cache_rows_are_removed() {
        let root = axon_test_support::test_temp_dir();
        let cache = root.path().join("cache").join("mcp_tool_schemas.sqlite3");
        fs::create_dir_all(cache.parent().expect("路径应含父目录")).expect("测试目录应可创建");
        let connection = Connection::open(&cache).expect("测试缓存应可打开");
        connection
            .execute_batch(
                "CREATE TABLE mcp_schema_cache (
                     server_id TEXT PRIMARY KEY NOT NULL,
                     config_ref TEXT NOT NULL,
                     config_fingerprint TEXT NOT NULL,
                     refreshed_at_ms INTEGER NOT NULL,
                     schemas_json TEXT NOT NULL
                 );
                 INSERT INTO mcp_schema_cache VALUES('old','ref','fp',1,'{}');
                 INSERT INTO mcp_schema_cache VALUES('new','ref','fp',9999,'{}');",
            )
            .expect("测试缓存应可写入");
        drop(connection);

        let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

        assert_eq!(counts.mcp_schema_rows, 1);
        let connection = Connection::open(&cache).expect("测试缓存应可重开");
        let remaining: i64 = connection
            .query_row("SELECT COUNT(*) FROM mcp_schema_cache", [], |row| {
                row.get(0)
            })
            .expect("统计应成功");
        assert_eq!(remaining, 1);
    }

    /// R-25 回归：超出保留期的 shell 归档必须回收，且不误伤保留期内文件与其他内容。
    ///
    /// `<data>/logs/tee` 下的归档现由 logs 递归统一回收（不再单独按后缀挑选），
    /// 因此计数落在 `log_files` 上；保留期内的归档与同目录新文件必须留下。
    ///
    /// 归档此前**没有任何删除点**：`reap_once` 只清注册表，墓碑不携带路径；
    /// 而 P0-01 的 64 MiB 上限只约束单文件，对文件数无作用。实测单机 3 天累积 1131 个。
    #[test]
    fn expired_shell_artifacts_are_reclaimed_without_touching_fresh_files() {
        let root = axon_test_support::test_temp_dir();
        let tee = root
            .path()
            .join(axon_config::AXON_RUNTIME_DATA_DIR)
            .join("logs")
            .join(SHELL_ARTIFACT_DIRECTORY);
        let expired_session = tee.join("11111111-1111-1111-1111-111111111111.shell.log");
        let expired_job = tee.join("job-7.shell.log");
        let fresh = tee.join("22222222-2222-2222-2222-222222222222.shell.log");
        let unrelated = tee.join("keep-me.txt");
        write_file(&expired_session, "old session");
        write_file(&expired_job, "old job");
        write_file(&fresh, "fresh");
        write_file(&unrelated, "other");
        age_file(&expired_session);
        age_file(&expired_job);

        let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

        assert_eq!(counts.log_files, 2, "应回收两个过期归档");
        assert!(!expired_session.exists(), "过期的会话归档必须被删除");
        assert!(!expired_job.exists(), "过期的作业归档必须被删除");
        assert!(fresh.exists(), "保留期内的归档不得被删除");
        assert!(unrelated.exists(), "同目录下非本工具产生的文件不得被触碰");
    }

    /// R-25 回归（二）：未注入日志根时归档会回退到进程临时目录，该处同样必须回收。
    ///
    /// 实测泄漏正发生在这一分支（真实 `%TEMP%/tee` 累积 1131 个文件），
    /// 因此只覆盖 `<data>/logs/tee` 是不完整的。
    #[test]
    fn expired_shell_artifacts_in_the_fallback_root_are_reclaimed() {
        let root = axon_test_support::test_temp_dir();
        let fallback = root
            .path()
            .join("isolated-temp")
            .join(SHELL_ARTIFACT_DIRECTORY);
        let expired = fallback.join("33333333-3333-3333-3333-333333333333.shell.log");
        let fresh = fallback.join("44444444-4444-4444-4444-444444444444.shell.log");
        write_file(&expired, "old");
        write_file(&fresh, "fresh");
        age_file(&expired);

        let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

        assert_eq!(
            counts.shell_artifact_files, 1,
            "回退分支的过期归档也必须回收"
        );
        assert!(!expired.exists(), "回退根的过期归档必须被删除");
        assert!(fresh.exists(), "保留期内的归档不得被删除");
    }

    /// 真机性能验收：整条清理链路的只读统计必须在有界时间内完成。
    #[test]
    #[ignore = "真机验收：需设置 AXON_CLEANUP_BENCH_ROOT 指向 ~/.axon"]
    fn real_device_cleanup_dry_run_is_fast() {
        let root = std::path::PathBuf::from(
            std::env::var("AXON_CLEANUP_BENCH_ROOT").expect("需要 AXON_CLEANUP_BENCH_ROOT"),
        );
        let cutoff_ms = axon_time::unix_now_ms().saturating_sub(7 * 24 * 60 * 60 * 1_000);
        let started = std::time::Instant::now();
        let runtime =
            crate::cron_commands::runtime_cleanup::count_runtime_cleanup(&root, cutoff_ms)
                .expect("运行态统计应成功");
        let files = count_runtime_files(&root, cutoff_ms).expect("文件统计应成功");
        let elapsed = started.elapsed();
        println!("cleanup dry-run：runtime={runtime:?} files={files:?} elapsed={elapsed:?}");
        assert!(
            elapsed.as_millis() < 1_000,
            "清理 dry-run 统计必须在一秒内完成"
        );
    }

    /// 回归：3 天文件清理不得误删 `data/archive/session-events/` 下的事件外置正文与离线归档。
    #[test]
    fn expired_content_archive_cleanup_preserves_session_events_dir() {
        let root = axon_test_support::test_temp_dir();
        let archive = root.path().join("data").join("archive");
        let expired_content = archive.join("old.log");
        let session_events = archive.join(axon_session::SESSION_EVENT_ARCHIVE_SUBDIR);
        let external_payload = session_events.join("session-session-a").join("16651.json");
        let cold_archive = session_events.join("session-session-a.jsonl.zst");
        write_file(&expired_content, "旧工具输出");
        write_file(&external_payload, "{\"ok\":true}");
        write_file(&cold_archive, "zst-bytes");
        age_file(&expired_content);
        age_file(&external_payload);
        age_file(&cold_archive);

        let counts = cleanup_runtime_files_isolated(root.path(), 100).expect("清理应成功");

        assert_eq!(counts.archive_files, 1, "只应清理普通内容归档");
        assert!(!expired_content.exists(), "过期内容归档应被回收");
        assert!(
            external_payload.exists(),
            "事件外置正文文件不得被 3 天清理误删"
        );
        assert!(cold_archive.exists(), "事件离线压缩归档不得被 3 天清理误删");
    }
}

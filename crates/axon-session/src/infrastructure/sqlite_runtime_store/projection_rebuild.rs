//! 投影重建：按会话把三张派生表从事件日志整体重放一遍。
//!
//! 投影是派生数据，日志重排、投影失败与换窗修复之后都可能与日志不一致。这里是唯一的重建
//! 入口：清水位、清派生行，再按日志顺序按批重放。它不在写路径上，触发点是 Daemon 启动对账
//! 与人工故障处理。
//!
//! 重放复用写路径同一份投影实现（[`projection_worker::project_events`]），口径不会分叉。
//!
//! 作业计数不在日志里：它们由宿主按作业事件增量维护，重建前先读出来、重放后写回。

use std::collections::HashSet;

use axon_domain::DaemonSessionId;
use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior, params};

use super::super::SqliteRuntimeStore;
use super::super::session_facts_projection::{self, BACKFILL_TAIL_FRAMES, MAX_JOB_FACTS};
use super::projection_worker;
use crate::ports::RuntimeStoreError;

/// 会话级事实回填的标记名。
const SESSION_FACTS_EPOCH: &str = "session_facts";

/// 日志文件的修改时刻（纳秒）；平台不支持时按 0。
fn log_mtime_ns(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// 单次重放的记录数：与写路径的批次规模同量级，避免一次把整条日志读进内存。
const REBUILD_BATCH_RECORDS: usize = 256;

/// 投影落后多少条事件才值得在启动时重建。
///
/// 一个实时批次是 64 帧：落后不足一批的会话下一拍就会自己追上，重建只是白读整条日志。
/// 超过这个量说明这一批帧已经丢了（现场：实时投影通道在 `database is locked` 之后退出，
/// 之后每一帧都被丢弃），不重建就永远是缺口。
const PROJECTION_LAG_REBUILD_THRESHOLD: i64 = 64;

/// 单次启动最多重建多少个会话。
///
/// 重建要重放整条日志（单会话实测可达 1.8 万条），会话多了会把启动窗口拖长；按落后量
/// 取最狠的几个，其余的留到后续启动继续收敛。
const PROJECTION_REBUILD_LIMIT: usize = 8;

impl SqliteRuntimeStore {
    /// 重建一个会话的三张投影，返回重放的记录数。
    ///
    /// 先在一个事务里清掉派生行与水位，再按日志重放。清理失败整体回滚；重放中途失败会留下
    /// 部分行，调用方重跑即可：重建每次都从清水位开始，是幂等的。
    ///
    /// 没有事件日志时只清不建：此时正确的派生态就是「没有」，返回 0。
    pub fn rebuild_session_projections(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<u64, RuntimeStoreError> {
        let jobs = self.session_jobs_counts(session_id)?;
        self.clear_session_projections(session_id)?;
        let mut replayed = 0u64;
        let path = self.event_log(session_id).path();
        if path.exists() {
            let mut after = 0u64;
            loop {
                let mut records = axon_eventlog::read_after(&path, after, REBUILD_BATCH_RECORDS)
                    .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
                if records.is_empty() {
                    break;
                }
                /*
                 * 收口帧与它派生的指标帧同批落盘，投影要求两者同批才写读数。按固定条数
                 * 切片正好切在两者之间时，这一轮会落成没有读数的一行；这里多读一条把它
                 * 补齐，边界只在轮次之间切。
                 */
                if records
                    .last()
                    .is_some_and(|record| record.event_type.as_str() == "turn_completed")
                {
                    let tail = records.last().map_or(after, |record| record.sequence);
                    if let Ok(mut next) = axon_eventlog::read_after(&path, tail, 1)
                        && next
                            .first()
                            .is_some_and(|record| record.event_type.as_str() == "turn_metrics")
                    {
                        records.append(&mut next);
                    }
                }
                let events = records
                    .iter()
                    .map(|record| {
                        (
                            record.event_type.as_str().to_owned(),
                            record.payload.to_string(),
                        )
                    })
                    .collect::<Vec<_>>();
                let origin_channel = records
                    .iter()
                    .find_map(|record| record.origin_channel.clone());
                let now_ms = records.last().map_or(0, |record| record.emitted_at_ms);
                let first = records.first().map_or(after + 1, |record| record.sequence);
                projection_worker::project_events(
                    self,
                    session_id,
                    first,
                    &events,
                    origin_channel.as_deref(),
                    now_ms,
                )?;
                let last = records.last().map_or(after, |record| record.sequence);
                replayed += u64::try_from(records.len()).unwrap_or(0);
                if last <= after {
                    break;
                }
                after = last;
            }
        }
        self.restore_session_jobs(session_id, jobs)?;
        Ok(replayed)
    }

    /// Daemon 启动对账：水位与事件尾脱钩的会话，日志必然被截断、整体替换过，或者
    /// 实时投影通道中途死掉留下缺口。启动时是单写者窗口，重建不会与投影 worker 并发；
    /// 返回重建的会话数。
    pub fn rebuild_rewound_projections(&self) -> Result<usize, RuntimeStoreError> {
        let sessions = self.with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT s.session_id FROM sessions AS s \
                   JOIN projection_state AS p ON p.session_id = s.session_id \
                  WHERE p.last_projected_seq > s.last_event_sequence \
                     OR s.last_event_sequence - p.last_projected_seq > ?1 \
                  ORDER BY s.last_event_sequence - p.last_projected_seq DESC \
                  LIMIT ?2",
            )?;
            let rows = statement.query_map(
                rusqlite::params![
                    PROJECTION_LAG_REBUILD_THRESHOLD,
                    i64::try_from(PROJECTION_REBUILD_LIMIT).unwrap_or(i64::MAX)
                ],
                |row| row.get::<_, String>(0),
            )?;
            rows.collect::<rusqlite::Result<Vec<String>>>()
        })?;
        let mut rebuilt = 0usize;
        for raw in sessions {
            let Ok(session_id) = DaemonSessionId::new(raw) else {
                continue;
            };
            match self.rebuild_session_projections(&session_id) {
                Ok(_) => rebuilt += 1,
                Err(error) => axon_logger::warning(&format!(
                    "启动投影重建失败，保留原投影: session={} error={error}",
                    session_id.as_str()
                )),
            }
        }
        Ok(rebuilt)
    }

    /// Daemon 启动时按日志身份对账：长度或修改时刻与投影时不一致，说明日志被重写、
    /// 截断或整体替换过，投影已经与日志脱钩。返回重建的会话数。
    pub fn reconcile_log_identities(&self) -> Result<usize, RuntimeStoreError> {
        let rows = self.with_read_connection(|connection| {
            let mut statement = connection.prepare(
                "SELECT i.session_id, i.projected_tail, i.log_len, i.log_mtime_ns, \
                        s.last_event_sequence \
                   FROM projection_log_identity AS i \
                   JOIN sessions AS s ON s.session_id = i.session_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let mut rebuilt = 0usize;
        for (raw, tail, len, mtime, event_tail) in rows {
            let Ok(session_id) = DaemonSessionId::new(raw) else {
                continue;
            };
            let metadata = std::fs::metadata(self.event_log(&session_id).path()).ok();
            let same_file = metadata.as_ref().is_some_and(|meta| {
                i64::try_from(meta.len()).ok() == Some(len) && log_mtime_ns(meta) == mtime
            });
            // `projected_tail = -1` 是写路径标记的「日志被替换过」，无条件重建。
            if tail >= 0 && same_file && tail == event_tail {
                continue;
            }
            match self.rebuild_session_projections(&session_id) {
                Ok(_) => rebuilt += 1,
                Err(error) => axon_logger::warning(&format!(
                    "日志身份对不上且重建失败，保留原投影: session={} error={error}",
                    session_id.as_str()
                )),
            }
        }
        Ok(rebuilt)
    }

    /// 一次性回填会话级事实投影：计划快照与作业清单。返回回填的会话数。
    ///
    /// 为什么需要它：迁移层只加表不加数据，升级之后旧会话没有这两类行，而读侧只在
    /// 「水位到齐」时才信任投影。不补历史的话，这些会话要么读不到计划，要么退回重扫日志。
    ///
    /// 补完写回标记，此后每次启动直接跳过；回填只写投影行、不碰水位，因此不改变
    /// 「投影落后多少」的判定。
    pub fn backfill_session_facts(&self) -> Result<usize, RuntimeStoreError> {
        if self.session_facts_backfilled()? {
            return Ok(0);
        }
        let sessions = self.with_read_connection(|connection| {
            let mut statement = connection.prepare("SELECT session_id FROM sessions")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<Vec<String>>>()
        })?;
        let mut filled = 0usize;
        for raw in sessions {
            let Ok(session_id) = DaemonSessionId::new(raw) else {
                continue;
            };
            if !self.event_log(&session_id).path().exists() {
                continue;
            }
            match self.backfill_session_facts_of(&session_id) {
                Ok(()) => filled += 1,
                Err(error) => axon_logger::warning(&format!(
                    "会话级事实回填失败，读侧继续按日志回源: session={} error={error}",
                    session_id.as_str()
                )),
            }
        }
        self.mark_session_facts_backfilled()?;
        Ok(filled)
    }

    /// 补一条会话的计划与作业：先只读扫完日志，再在短事务里写入。
    ///
    /// 两段刻意分开：先把需要的帧捞出来（只读，不占任何写锁），再开一次 IMMEDIATE 事务
    /// 落库。整段尾扫包在一个写事务里，会让多会话并发时的其他写入排在几万帧解压后面，
    /// 而回填本来可以完全不占写锁。
    ///
    /// 尾扫是倒序的，序号守卫因此天然「新的先落、旧的被拒」：最后留下的就是最新那一份。
    fn backfill_session_facts_of(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<(), RuntimeStoreError> {
        let path = self.event_log(session_id).path();
        let mut seen: HashSet<String> = HashSet::new();
        // 只留会话级事实帧：一并封顶在「一份计划 + 最近的若干条作业」。
        let mut frames: Vec<(u64, String, String, u64)> = Vec::new();
        let _ = axon_eventlog::read_tail_scan(&path, BACKFILL_TAIL_FRAMES, |record| {
            let kind = record.event_type.as_str();
            let is_fact = if kind == "wire_event" {
                record
                    .payload
                    .get("kind")
                    .and_then(|kind| kind.get("type"))
                    .and_then(serde_json::Value::as_str)
                    == Some("planUpdate")
            } else {
                matches!(kind, "job_started" | "job_completed")
            };
            if !is_fact {
                return true;
            }
            if matches!(kind, "job_started" | "job_completed") {
                // 倒序扫到的前若干条作业标识就是最近的若干条，超出的不再落行。
                let job_id = record
                    .payload
                    .get("jobId")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !job_id.is_empty() && !seen.contains(&job_id) {
                    if seen.len() >= MAX_JOB_FACTS {
                        return true;
                    }
                    seen.insert(job_id);
                }
            }
            frames.push((
                record.sequence,
                kind.to_owned(),
                record.payload.to_string(),
                record.emitted_at_ms,
            ));
            true
        });

        self.with_read_connection(|connection| {
            let transaction =
                Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
            for (sequence, event_type, payload_json, now_ms) in &frames {
                session_facts_projection::apply_session_fact_in(
                    &transaction,
                    session_id.as_str(),
                    *sequence,
                    event_type,
                    payload_json,
                    *now_ms,
                )
                .map_err(|error| {
                    rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(1),
                        Some(error.to_string()),
                    )
                })?;
            }
            transaction.commit()
        })
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))
    }

    /// 会话级事实是否已经补过。
    fn session_facts_backfilled(&self) -> Result<bool, RuntimeStoreError> {
        let value = self.with_read_connection(|connection| {
            connection
                .query_row(
                    "SELECT value FROM projection_epoch WHERE name = ?1",
                    [SESSION_FACTS_EPOCH],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
        })?;
        Ok(value.is_some_and(|value| value >= 1))
    }

    /// 写回填标记。
    fn mark_session_facts_backfilled(&self) -> Result<(), RuntimeStoreError> {
        self.with_read_connection(|connection| {
            connection.execute(
                "INSERT INTO projection_epoch (name, value) VALUES (?1, 1) \
                 ON CONFLICT(name) DO UPDATE SET value = excluded.value",
                [SESSION_FACTS_EPOCH],
            )
        })?;
        Ok(())
    }

    /// 清掉三张派生表与投影水位；单事务，失败整体回滚。
    fn clear_session_projections(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<(), RuntimeStoreError> {
        self.with_read_connection(|connection| {
            let transaction =
                Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
            for table in [
                "turn_activity",
                "context_snapshots",
                "session_metrics",
                "session_plan",
                "session_job",
                "projection_state",
                "projection_log_identity",
            ] {
                transaction.execute(
                    &format!("DELETE FROM {table} WHERE session_id=?1"),
                    [session_id.as_str()],
                )?;
            }
            transaction.commit()
        })
    }

    /// 读当前作业计数；没有行时返回 `None`。
    fn session_jobs_counts(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<(i64, i64, i64, i64)>, RuntimeStoreError> {
        self.with_read_connection(|connection| {
            connection
                .query_row(
                    "SELECT jobs_started, jobs_completed, jobs_failed, jobs_running \
                       FROM session_metrics WHERE session_id=?1",
                    [session_id.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()
        })
    }

    /// 写回重建前读到的作业计数；行不存在时跳过（没有轮次指标的会话本来就没有这一行）。
    fn restore_session_jobs(
        &self,
        session_id: &DaemonSessionId,
        jobs: Option<(i64, i64, i64, i64)>,
    ) -> Result<(), RuntimeStoreError> {
        let Some((started, completed, failed, running)) = jobs else {
            return Ok(());
        };
        self.with_read_connection(|connection| {
            connection.execute(
                "UPDATE session_metrics SET jobs_started=?1, jobs_completed=?2, \
                    jobs_failed=?3, jobs_running=?4 WHERE session_id=?5",
                params![started, completed, failed, running, session_id.as_str()],
            )
        })?;
        Ok(())
    }
}

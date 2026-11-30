//! 会话级事实投影的读取：计划快照与作业清单各一次查询。
//!
//! 两条路径都不回放事件日志：计划是主键查，作业是按会话的区间查，代价与会话长度无关。

use axon_domain::DaemonSessionId;
use rusqlite::{Connection, OptionalExtension as _, params};

use super::super::SqliteRuntimeStore;
use super::context_snapshot_repository::projection_covers_session;
use super::session_facts_projection::{
    MAX_JOB_FACTS, SessionJobFact, SessionPlanFact, SessionPlanStepFact,
};
use crate::ports::RuntimeStoreError;

/// 读会话当前那一份计划；投影里没有时返回 `None`。
pub(super) fn plan_of(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Option<SessionPlanFact>, RuntimeStoreError> {
    let connection = store.connection()?;
    plan_in(&connection, session_id)
}

/// 读会话的作业清单，最近启动的在前。
pub(super) fn jobs_of(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Vec<SessionJobFact>, RuntimeStoreError> {
    let connection = store.connection()?;
    jobs_in(&connection, session_id)
}

/// 会话级事实投影是否已覆盖该会话的全部事件。
///
/// 判据与其余投影同源：水位落后就说明最近一批事件还没投影进来，读侧这时必须回源，
/// 否则会把「刚更新过的计划」读成旧的那一份。
pub(super) fn is_current(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<bool, RuntimeStoreError> {
    projection_covers_session(store, session_id)
}

/// 会话级事实投影已投影到的序号；没有水位行时为空。
pub(super) fn watermark_of(
    store: &SqliteRuntimeStore,
    session_id: &DaemonSessionId,
) -> Result<Option<u64>, RuntimeStoreError> {
    let connection = store.connection()?;
    let value = connection
        .query_row(
            "SELECT last_projected_seq FROM projection_state WHERE session_id = ?1",
            params![session_id.as_str()],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    Ok(value.and_then(|raw| u64::try_from(raw).ok()))
}

/// 计划快照的主键读。
fn plan_in(
    connection: &Connection,
    session_id: &DaemonSessionId,
) -> Result<Option<SessionPlanFact>, RuntimeStoreError> {
    let row = connection
        .query_row(
            "SELECT title, steps_json FROM session_plan WHERE session_id = ?1",
            params![session_id.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    let Some((title, steps_json)) = row else {
        return Ok(None);
    };
    // 步骤是投影自己写的 JSON，解析失败说明这一行坏了：按「没有计划」处理，
    // 由读侧回源兜底，而不是整页读取失败。
    let Ok(steps) = serde_json::from_str::<Vec<SessionPlanStepFact>>(&steps_json) else {
        return Ok(None);
    };
    Ok(Some(SessionPlanFact { title, steps }))
}

/// 作业清单的按会话区间读。
fn jobs_in(
    connection: &Connection,
    session_id: &DaemonSessionId,
) -> Result<Vec<SessionJobFact>, RuntimeStoreError> {
    let mut statement = connection
        .prepare(
            "SELECT job_id, kind, started_at_ms, status, elapsed_ms, exit_code
               FROM session_job WHERE session_id = ?1
              ORDER BY MAX(start_seq, completion_seq) DESC
              LIMIT ?2",
        )
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    let rows = statement
        .query_map(
            params![
                session_id.as_str(),
                i64::try_from(MAX_JOB_FACTS).unwrap_or(i64::MAX)
            ],
            |row| {
                Ok(SessionJobFact {
                    job_id: row.get(0)?,
                    kind: row.get(1)?,
                    started_at_ms: optional_ms(row.get(2)?),
                    status: row.get(3)?,
                    elapsed_ms: optional_ms(row.get(4)?),
                    exit_code: row.get::<_, Option<i64>>(5)?.map(|value| value as i32),
                })
            },
        )
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))
}

/// 可空毫秒值：负值一律当缺省。
fn optional_ms(value: Option<i64>) -> Option<u64> {
    value.and_then(|raw| u64::try_from(raw).ok())
}
impl SqliteRuntimeStore {
    /// 会话当前那一份计划快照；投影里没有时为空，由调用方回落日志尾扫。
    pub fn session_plan_of(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<SessionPlanFact>, RuntimeStoreError> {
        plan_of(self, session_id)
    }

    /// 会话的后台作业清单（最近启动的在前）；投影里没有时为空。
    pub fn session_jobs_of(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Vec<SessionJobFact>, RuntimeStoreError> {
        jobs_of(self, session_id)
    }

    /// 会话级事实投影是否已覆盖该会话的全部事件。
    pub fn session_facts_are_current(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<bool, RuntimeStoreError> {
        is_current(self, session_id)
    }

    /// 会话级事实投影已投影到的序号；没有水位行时为空。
    ///
    /// 读路径用它给回源加下界：投影落后时只补水位之后的那一段，扫描量正比于「落后多少」，
    /// 而不是每次都重扫一个固定窗口。
    pub fn session_facts_watermark(
        &self,
        session_id: &DaemonSessionId,
    ) -> Result<Option<u64>, RuntimeStoreError> {
        watermark_of(self, session_id)
    }
}

#[cfg(test)]
#[path = "../sqlite_runtime_store_session_facts_tests.rs"]
mod tests;

//! 会话级事实投影：计划快照与后台作业清单。
//!
//! 为什么需要它：计划与作业都不属于任何一轮，原先只能按事件类型从日志尾部倒扫出来，
//! 一条会话的冷启动因此要解压上万帧。两者都是「写完就不再变」的事实，投影成表之后读路径
//! 变成一次主键查（计划）与一次按会话的区间查（作业），代价与会话长度无关。
//!
//! 写侧与逐轮事实同批：同一个 IMMEDIATE 提交里写完，水位在它们之后推进，因此「水位到齐」
//! 就必然意味着两份事实也到齐，读侧不需要第二套水位。
//!
//! 序号是权威判据：同一批里后到的事件序号更大；重建时会从头重放，历史批永远比已写的旧。
//! 因此两处写入都带「只有更新的序号才覆盖」的守卫，乱序或重放都不会把新终态改回旧值。

use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};

use super::helpers::{i64_value, storage};
use crate::ports::RuntimeStoreError;

/// 计划快照最多保留的步骤数。
///
/// 计划坞只关心「几步做完」，超出的步骤不改变结论；索引是首屏载荷，更不该被一份失控的
/// 计划撑大。
pub(super) const MAX_PLAN_STEPS: usize = 64;

/// 一条会话最多保留的作业行数。
///
/// 与作业名册的配额同源：名册只列最近的若干条，投影留着更早的行只会让读侧白查。
pub(super) const MAX_JOB_FACTS: usize = 64;

/// 计划里的一步。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPlanStepFact {
    /// 步骤内容。
    pub step: String,
    /// 步骤状态；读侧按后端原值归类，不在这里翻译。
    pub status: String,
}

/// 会话当前那一份计划。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPlanFact {
    /// 计划标题。
    pub title: String,
    /// 步骤明细，已按上限截断。
    pub steps: Vec<SessionPlanStepFact>,
}

/// 会话级后台作业的一行事实。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionJobFact {
    /// 服务端作业标识。
    pub job_id: String,
    /// 作业类型（shell / subagent 等）。
    pub kind: String,
    /// 启动时刻（Unix 毫秒）；只有终态事实时为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    /// 终态名称：completed / failed / killed / timeout / refusal / unresponsive。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// 从启动到终态的实测耗时；未测得时缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    /// 退出码（若可得）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// `wire_event` 载荷里的计划更新。
#[derive(Deserialize)]
struct WirePlanUpdate {
    title: String,
    steps: Vec<SessionPlanStepFact>,
}

/// 从一帧 wire 事件里取计划快照；不是计划帧时返回 `None`。
///
/// 热路径：先做一次 `kind.type` 字符串比较，命中才反序列化。写路径的投影与读路径的
/// 回源共用这一处，协议改名时两边一起编译报错，不会各解析一套。
pub fn plan_fact_of(payload: &serde_json::Value) -> Option<SessionPlanFact> {
    let kind = payload.get("kind")?;
    if kind.get("type").and_then(serde_json::Value::as_str) != Some("planUpdate") {
        return None;
    }
    let update = serde_json::from_value::<WirePlanUpdate>(kind.get("payload")?.clone()).ok()?;
    let mut steps = update.steps;
    steps.truncate(MAX_PLAN_STEPS);
    Some(SessionPlanFact {
        title: update.title,
        steps,
    })
}

/// 一帧作业事件收成哪一半事实。
enum JobUpdate {
    /// `job_started`：类型与启动时刻。
    Started {
        job_id: String,
        kind: String,
        started_at_ms: u64,
    },
    /// `job_completed`：终态、实测耗时与退出码。
    Completed {
        job_id: String,
        status: String,
        elapsed_ms: Option<u64>,
        exit_code: Option<i32>,
    },
}

/// 把一帧事件解析成作业更新；不是作业事件时返回 `None`。
fn job_update_of(event_type: &str, payload_json: &str) -> Option<JobUpdate> {
    match event_type {
        "job_started" => {
            let reference = serde_json::from_str::<axon_eventlog::JobRef>(payload_json).ok()?;
            Some(JobUpdate::Started {
                job_id: reference.job_id,
                kind: reference.kind,
                started_at_ms: reference.started_at_ms,
            })
        }
        "job_completed" => {
            let outcome = serde_json::from_str::<axon_eventlog::JobOutcome>(payload_json).ok()?;
            Some(JobUpdate::Completed {
                job_id: outcome.job_id,
                status: outcome.status,
                elapsed_ms: outcome.elapsed_ms,
                exit_code: outcome.exit_code,
            })
        }
        _ => None,
    }
}

/// 把一批事件里的会话级事实写进投影。
///
/// `start_sequence` 是本批第一条事件的序号，批内按位置递增。逐条应用即可：序号守卫保证
/// 批内后到（序号更大）的那一份计划与作业终态覆盖先到的，不需要在这里预筛。
pub(super) fn project_session_facts_in(
    connection: &Connection,
    session_id: &str,
    start_sequence: u64,
    events: &[(String, String)],
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    for (index, (event_type, payload_json)) in events.iter().enumerate() {
        let sequence = start_sequence.saturating_add(u64::try_from(index).unwrap_or(0));
        apply_session_fact_in(
            connection,
            session_id,
            sequence,
            event_type,
            payload_json,
            now_ms,
        )?;
    }
    Ok(())
}

/// 计划帧在原始载荷里的类型标记。
///
/// 投影跑在单线程队列里，多会话并发时每条流式增量都会经过这里；`wire_event` 里计划帧
/// 极少，其余是正文增量。因此先在原文上做一次子串判定位，命中才反序列化：整批流式帧
/// 不因为多了一张投影表而各付一次 `serde_json` 解析。判定位命中而实际不是计划帧时，
/// [`plan_fact_of`] 的 `kind.type` 比较会把它挡掉，正确性不依赖这个粗筛。
const PLAN_EVENT_MARKER: &str = "planUpdate";

/// 应用一条事件带来的会话级事实；与投影无关的事件直接跳过。
///
/// 单条入口同时服务写路径的批投影与启动回填：回填带着日志里的真实序号进来，口径与写路径
/// 完全一致，不存在「补出来的行序号不同」这种分叉。
pub(super) fn apply_session_fact_in(
    connection: &Connection,
    session_id: &str,
    sequence: u64,
    event_type: &str,
    payload_json: &str,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    if event_type == "wire_event" {
        if !payload_json.contains(PLAN_EVENT_MARKER) {
            return Ok(());
        }
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload_json) else {
            return Ok(());
        };
        if let Some(plan) = plan_fact_of(&payload) {
            write_plan_in(connection, session_id, &plan, sequence, now_ms)?;
        }
        return Ok(());
    }
    let Some(update) = job_update_of(event_type, payload_json) else {
        return Ok(());
    };
    apply_job_update_in(connection, session_id, sequence, &update, now_ms)
}

/// 写一份计划；序号不比已写的旧时才覆盖。
fn write_plan_in(
    connection: &Connection,
    session_id: &str,
    plan: &SessionPlanFact,
    event_seq: u64,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let steps_json = serde_json::to_string(&plan.steps)
        .map_err(|error| RuntimeStoreError::Storage(error.to_string()))?;
    connection
        .execute(
            "INSERT INTO session_plan (session_id, title, steps_json, event_seq, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(session_id) DO UPDATE SET
                 title = excluded.title,
                 steps_json = excluded.steps_json,
                 event_seq = excluded.event_seq,
                 updated_at_ms = excluded.updated_at_ms
             WHERE excluded.event_seq >= session_plan.event_seq",
            params![
                session_id,
                plan.title,
                steps_json,
                i64_value(event_seq)?,
                i64_value(now_ms)?,
            ],
        )
        .map_err(storage)?;
    Ok(())
}

/// 已在库里的作业行（合并用）。
#[derive(Debug, Clone, Default)]
struct StoredJob {
    kind: String,
    started_at_ms: Option<u64>,
    status: Option<String>,
    elapsed_ms: Option<u64>,
    exit_code: Option<i32>,
    start_seq: u64,
    completion_seq: u64,
}

/// 合并一条作业更新：启动与收口各管自己那一半，旧的永不覆盖新的。
fn apply_job_update_in(
    connection: &Connection,
    session_id: &str,
    sequence: u64,
    update: &JobUpdate,
    now_ms: u64,
) -> Result<(), RuntimeStoreError> {
    let job_id = match update {
        JobUpdate::Started { job_id, .. } | JobUpdate::Completed { job_id, .. } => job_id.as_str(),
    };
    let stored = read_stored_job(connection, session_id, job_id)?;
    let mut row = stored.unwrap_or_default();
    match update {
        JobUpdate::Started {
            kind,
            started_at_ms,
            ..
        } => {
            if sequence >= row.start_seq {
                row.kind = kind.clone();
                row.started_at_ms = Some(*started_at_ms);
                row.start_seq = sequence;
            }
        }
        JobUpdate::Completed {
            status,
            elapsed_ms,
            exit_code,
            ..
        } => {
            if sequence >= row.completion_seq {
                row.status = Some(status.clone());
                row.elapsed_ms = *elapsed_ms;
                row.exit_code = *exit_code;
                row.completion_seq = sequence;
            }
        }
    }
    connection
        .execute(
            "INSERT OR REPLACE INTO session_job (
                 session_id, job_id, kind, started_at_ms, status, elapsed_ms, exit_code,
                 start_seq, completion_seq, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                session_id,
                job_id,
                row.kind,
                row.started_at_ms.map(i64_value).transpose()?,
                row.status,
                row.elapsed_ms.map(i64_value).transpose()?,
                row.exit_code.map(i64::from),
                i64_value(row.start_seq)?,
                i64_value(row.completion_seq)?,
                i64_value(now_ms)?,
            ],
        )
        .map_err(storage)?;
    Ok(())
}

/// 读一条作业当前已写的事实；没有时返回 `None`。
fn read_stored_job(
    connection: &Connection,
    session_id: &str,
    job_id: &str,
) -> Result<Option<StoredJob>, RuntimeStoreError> {
    connection
        .query_row(
            "SELECT kind, started_at_ms, status, elapsed_ms, exit_code, start_seq, completion_seq
               FROM session_job WHERE session_id = ?1 AND job_id = ?2",
            params![session_id, job_id],
            |row| {
                Ok(StoredJob {
                    kind: row.get(0)?,
                    started_at_ms: optional_ms(row.get(1)?),
                    status: row.get(2)?,
                    elapsed_ms: optional_ms(row.get(3)?),
                    exit_code: row.get::<_, Option<i64>>(4)?.map(|value| value as i32),
                    start_seq: count(row.get(5)?),
                    completion_seq: count(row.get(6)?),
                })
            },
        )
        .optional()
        .map_err(storage)
}

/// 可空毫秒值：负值一律当缺省，避免脏数据变成超大正数。
fn optional_ms(value: Option<i64>) -> Option<u64> {
    value.and_then(|raw| u64::try_from(raw).ok())
}

/// 计数值：负值按 0 处理。
fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// 回填用的日志尾扫口径：与作业名册同一档，覆盖「最近这段时间发生过什么」。
///
/// 回填只补历史上没有投影的那些会话，补完即走投影；它是一次性动作，不进入任何读热路径。
pub(super) const BACKFILL_TAIL_FRAMES: usize = 20_000;

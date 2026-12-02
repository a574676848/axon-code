//! 时序聚合表 (`usage_rollup_day`) 的桶维护操作。
//!
//! 分钟桶与小时桶已于 2026-12-02 的架构结论中删除，理由有两条：
//!
//! 1. `usage_rollup_minute` 的唯一读取方是 `axon debug realtime`，而该命令本身
//!    已有进程内滑动窗口（`realtime_aggregator`），维护一张几百行的表纯属重复；
//! 2. `usage_rollup_hour` 的保留期（90 天）与 `usage_facts` 完全相同，任何时刻
//!    都能从事实表重算，而事实表只有千级行、直接 `GROUP BY` 是毫秒级。
//!
//! 两者共同的代价是每 60 秒一次的「整桶 DELETE + 全量 GROUP BY 重建」：一次投影
//! 改动横跨多个桶时，这些重建在同一个事务里串行执行，把运行态库的写锁拖成秒级，
//! 进而让所有写者撞上 2 秒 `busy_timeout`。
//!
//! 日桶保留的唯一理由是归档：`usage_facts` 只保留 90 天，日桶保留 365 天，事实被
//! 清理之后它是唯一的历史来源。

use rusqlite::Transaction;
use rusqlite::params;

use crate::usage_statistics::model::UsageFact;

use super::{db_error, to_i64};

/// 日桶增量累加一条**首次落库**的事实。
///
/// 重复投影（同一 `(session_id, assistant_part_id)` 再次落库）不走这里，改由
/// [`rebuild_day_bucket`] 整桶重建：增量累加无法扣减旧值，重复调用会把同一轮
/// 重复计费。两条路径的取舍是「新事实走 O(1) 增量、罕见更新走整桶重建」，因此
/// 投影的写放大不再随历史体量线性增长。
pub(crate) fn accumulate_day_bucket(
    transaction: &Transaction<'_>,
    fact: &UsageFact,
) -> Result<u64, String> {
    // `i64` 没有 `From<bool>`：这两个计数必须显式分支，不能写成 `i64::from(cond)`。
    let measured_latency = if fact.provider_duration_ms > 0 {
        1_i64
    } else {
        0_i64
    };
    let unpriced = if fact.cost_micros.is_none() {
        1_i64
    } else {
        0_i64
    };
    let changed = transaction
        .execute(
            "INSERT INTO usage_rollup_day (
                bucket_start_ms, provider, model, source, status,
                request_count, provider_call_count, total_input_tokens,
                cache_read_input_tokens, cache_write_input_tokens, output_tokens,
                reasoning_output_tokens, provider_duration_ms, measured_latency_count,
                priced_cost_micros, unpriced_request_count
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
             )
             ON CONFLICT(bucket_start_ms, provider, model, source, status) DO UPDATE SET
                request_count = usage_rollup_day.request_count + 1,
                provider_call_count = usage_rollup_day.provider_call_count + excluded.provider_call_count,
                total_input_tokens = usage_rollup_day.total_input_tokens + excluded.total_input_tokens,
                cache_read_input_tokens = usage_rollup_day.cache_read_input_tokens + excluded.cache_read_input_tokens,
                cache_write_input_tokens = usage_rollup_day.cache_write_input_tokens + excluded.cache_write_input_tokens,
                output_tokens = usage_rollup_day.output_tokens + excluded.output_tokens,
                reasoning_output_tokens = usage_rollup_day.reasoning_output_tokens + excluded.reasoning_output_tokens,
                provider_duration_ms = usage_rollup_day.provider_duration_ms + excluded.provider_duration_ms,
                measured_latency_count = usage_rollup_day.measured_latency_count + excluded.measured_latency_count,
                priced_cost_micros = usage_rollup_day.priced_cost_micros + excluded.priced_cost_micros,
                unpriced_request_count = usage_rollup_day.unpriced_request_count + excluded.unpriced_request_count",
            params![
                to_i64(fact.day_bucket_ms)?,
                fact.provider,
                fact.model,
                fact.source.as_str(),
                fact.status.as_str(),
                to_i64(fact.provider_calls)?,
                to_i64(fact.total_input_tokens)?,
                to_i64(fact.cache_read_input_tokens)?,
                to_i64(fact.cache_write_input_tokens)?,
                to_i64(fact.output_tokens)?,
                to_i64(fact.reasoning_output_tokens)?,
                to_i64(fact.provider_duration_ms)?,
                measured_latency,
                to_i64(fact.cost_micros.unwrap_or(0))?,
                unpriced,
            ],
        )
        .map_err(db_error("增量累加 usage_rollup_day"))?;
    Ok(u64::try_from(changed).unwrap_or(0))
}

/// 按桶从 `usage_facts` 全量重建日桶。
///
/// 只在事实**更新**（跨桶迁移、指纹变化、重新计价）时调用。它是幂等修复路径，
/// 与 [`accumulate_day_bucket`] 的结果逐列等价。
pub(crate) fn rebuild_day_bucket(transaction: &Transaction<'_>, bucket: u64) -> Result<(), String> {
    let bucket = to_i64(bucket)?;
    transaction
        .execute(
            "DELETE FROM usage_rollup_day WHERE bucket_start_ms = ?1",
            [bucket],
        )
        .map_err(db_error("清理 usage_rollup_day 桶"))?;
    transaction
        .execute(
            "INSERT INTO usage_rollup_day (
                bucket_start_ms, provider, model, source, status,
                request_count, provider_call_count, total_input_tokens,
                cache_read_input_tokens, cache_write_input_tokens, output_tokens,
                reasoning_output_tokens, provider_duration_ms, measured_latency_count,
                priced_cost_micros, unpriced_request_count
             )
             SELECT day_bucket_ms, provider, model, source, status,
                COUNT(*), SUM(provider_calls), SUM(total_input_tokens),
                SUM(cache_read_input_tokens), SUM(cache_write_input_tokens),
                SUM(output_tokens), SUM(reasoning_output_tokens),
                SUM(provider_duration_ms),
                SUM(CASE WHEN provider_duration_ms > 0 THEN 1 ELSE 0 END),
                SUM(COALESCE(cost_micros, 0)),
                SUM(CASE WHEN cost_micros IS NULL THEN 1 ELSE 0 END)
             FROM usage_facts
             WHERE day_bucket_ms = ?1
             GROUP BY day_bucket_ms, provider, model, source, status",
            [bucket],
        )
        .map_err(db_error("重建 usage_rollup_day 桶"))?;
    Ok(())
}

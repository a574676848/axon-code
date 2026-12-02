//! 分钟级用量聚合的读取路径。
//!
//! 这里**不再有独立的分钟聚合表**。2026-12-02 的架构结论删掉了
//! `usage_rollup_minute`：它唯一的读取方是 `axon debug realtime`，而该命令本身
//! 已有进程内滑动窗口（`realtime_aggregator`）；同时每 60 秒一次「整桶
//! DELETE + 全量 GROUP BY 重建」会把运行态库的写锁拖成秒级，收益与代价完全失衡。
//!
//! 现在分钟聚合直接对 `usage_facts` 分组：事实表是千级行，按分钟 `GROUP BY`
//! 是毫秒级；数据的新鲜度也不再受聚合表 TTL（原为 48 小时）截断。

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::{db_error, to_i64};

/// 分钟桶时长（60 秒 = 60,000 毫秒）。
pub const MINUTE_BUCKET_DURATION_MS: u64 = 60_000;

/// 分钟级聚合行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MinuteRollupRow {
    pub bucket_start_ms: u64,
    pub provider: String,
    pub model: String,
    pub source: String,
    pub status: String,
    pub request_count: u64,
    pub total_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_write_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_output_tokens: u64,
    pub provider_duration_ms: u64,
    pub ttft_duration_ms: u64,
    pub measured_ttft_count: u64,
    pub priced_cost_micros: u64,
    pub unpriced_request_count: u64,
}

/// 查询指定时间之后的分钟聚合数据。
///
/// 直接对 `usage_facts` 按分钟分组，按桶倒序取至多 `limit` 行。聚合列的定义与
/// 日桶 `rebuild_day_bucket` 的 SQL 逐列一致，两个粒度之间不会出现口径漂移。
pub fn query_minute_rollups(
    connection: &Connection,
    since_ms: u64,
    limit: usize,
) -> Result<Vec<MinuteRollupRow>, String> {
    let since_i64 = to_i64(since_ms)?;
    let limit_i64 = i64::try_from(limit).unwrap_or(100);
    // 桶对齐用整数除法在 SQL 内完成，避免在 Rust 侧逐行换算再回填。
    let mut stmt = connection
        .prepare(
            "SELECT (recorded_at_ms / ?2) * ?2 AS bucket_start_ms,
                    provider, model, source, status,
                    COUNT(*),
                    COALESCE(SUM(total_input_tokens), 0),
                    COALESCE(SUM(cache_read_input_tokens), 0),
                    COALESCE(SUM(cache_write_input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(reasoning_output_tokens), 0),
                    COALESCE(SUM(provider_duration_ms), 0),
                    COALESCE(SUM(COALESCE(ttft_ms, 0)), 0),
                    COALESCE(SUM(CASE WHEN ttft_ms IS NOT NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(COALESCE(cost_micros, 0)), 0),
                    COALESCE(SUM(CASE WHEN cost_micros IS NULL THEN 1 ELSE 0 END), 0)
             FROM usage_facts
             WHERE recorded_at_ms >= ?1
             GROUP BY bucket_start_ms, provider, model, source, status
             ORDER BY bucket_start_ms DESC
             LIMIT ?3",
        )
        .map_err(db_error("准备分钟用量聚合查询"))?;

    let bucket_ms = to_i64(MINUTE_BUCKET_DURATION_MS)?;
    let rows = stmt
        .query_map(params![since_i64, bucket_ms, limit_i64], |row| {
            Ok(MinuteRollupRow {
                bucket_start_ms: row.get::<_, i64>(0)? as u64,
                provider: row.get(1)?,
                model: row.get(2)?,
                source: row.get(3)?,
                status: row.get(4)?,
                request_count: row.get::<_, i64>(5)? as u64,
                total_input_tokens: row.get::<_, i64>(6)? as u64,
                cache_read_input_tokens: row.get::<_, i64>(7)? as u64,
                cache_write_input_tokens: row.get::<_, i64>(8)? as u64,
                output_tokens: row.get::<_, i64>(9)? as u64,
                reasoning_output_tokens: row.get::<_, i64>(10)? as u64,
                provider_duration_ms: row.get::<_, i64>(11)? as u64,
                ttft_duration_ms: row.get::<_, i64>(12)? as u64,
                measured_ttft_count: row.get::<_, i64>(13)? as u64,
                priced_cost_micros: row.get::<_, i64>(14)? as u64,
                unpriced_request_count: row.get::<_, i64>(15)? as u64,
            })
        })
        .map_err(db_error("查询分钟用量聚合"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_error("解析分钟用量聚合数据"))?;

    Ok(rows)
}

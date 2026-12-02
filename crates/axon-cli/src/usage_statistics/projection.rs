use std::path::Path;
use std::time::{Duration, Instant};

use axon_crypto::sha256_hex;
use axon_session::{JsonlThreadEventStore, ThreadService};
use chrono::{DateTime, Datelike as _, Local, LocalResult, TimeZone as _, Timelike as _};

use super::{
    model::{ThreadUsageRecord, UsageFact, UsageProjectionReport, UsageSource, UsageStatus},
    repository::{UsageRepository, UsageSourceRow},
};
/// 逐 thread 水位推进项：`(thread_id, 已处理到的最大时间)`。
///
/// 通常是该 thread 已投影的最大轮次时间；索引里只剩条目、分片已被删掉时是索引行的
/// `updated_at_ms`，用来把这条记录永久移出增量集合，而不是每轮都重新选中再跳过。
type ThreadWatermark = (String, u64);

/// 增量集合里的候选项：`(thread_id, 索引行的最近更新时间)`。
type IndexedThread = (String, u64);

/// 增量读取结果：待投影的源行、本次真正推进的 thread 水位，以及本轮退役的索引条目数。
type UsageSourceRead = (Vec<UsageSourceRow>, Vec<ThreadWatermark>, u64);

/// 变更 thread 的读取结果：投影明细、本次真正推进的 thread 水位，以及退役的索引条目数。
type ChangedThreadRead = (Vec<axon_session::ThreadDetail>, Vec<ThreadWatermark>, u64);

const ACTIVE_FACT_RECONCILIATION_LIMIT: usize = 256;
/// 增量读取单个会话时尾部占用的字节预算。
///
/// 由 16 MiB 降到 1 MiB：单会话分片最大约 8 MiB，16 MiB 预算几乎等于整条读，
/// 而尾部读一旦判定「不安全」就会退化成整条重读。1 MiB 足以覆盖最近数百轮，配合
/// 逐 thread 水位定位增量；越界时仍由整条重读兜底，正确性不变。
const CHANGED_THREAD_TAIL_BUDGET_BYTES: u64 = 1024 * 1024;

/// 单轮投影的时间预算。
///
/// 到点即截断，剩余交给下一轮。没有预算时一次投影可能跑到 411 秒（停机后追平积压），
/// 期间持续占用磁盘、把运行态库的写事务从亚毫秒拖到秒级。截断之所以安全，是因为
/// 水位按 thread 记录：被截断的 thread 水位不推进，下一轮必然重试它。
///
/// 取 5 秒的依据：1 MiB 尾读在本地 SSD 上单 thread 约 5 至 20 毫秒，5 秒可覆盖两三百
/// 个 thread；即使触发整条重读（单分片上限约 8 MiB）也能处理十来个，追平速度与写
/// 路径保护之间取得平衡。再小会让积压追平退化到数小时，再大则重新逼近巡检窗口。
const PROJECTION_TIME_BUDGET: Duration = Duration::from_secs(5);

pub(crate) fn run_usage_rollup_once(config_path: &Path) -> Result<UsageProjectionReport, String> {
    let axon_root = crate::runtime_paths::runtime_axon_root_path_static(config_path)
        .map_err(ToOwned::to_owned)?;
    let mut repository = UsageRepository::open(&axon_root)?;
    let state = repository.projection_state()?;
    let thread_watermarks = repository.thread_watermarks()?;
    let active_keys = repository.active_fact_keys(ACTIVE_FACT_RECONCILIATION_LIMIT)?;
    let deadline = Instant::now() + PROJECTION_TIME_BUDGET;
    let (source_rows, advanced_threads, index_only_threads) =
        read_thread_usage_rows(&axon_root, &thread_watermarks, &active_keys, deadline)?;
    let projected_records = u64::try_from(source_rows.len()).unwrap_or(u64::MAX);

    /*
     * 全局水位只留作观测：它是本批已处理事实里最大的 recorded_at_ms，不再参与
     * 「下次该读哪些 thread」的判定。真正的增量位移键是逐 thread 水位。
     */
    let mut source_watermark_rowid = state.source_watermark_rowid;
    let pricing_rules = repository.list_pricing_rules()?;
    let mut facts = Vec::with_capacity(source_rows.len());
    for row in source_rows {
        source_watermark_rowid = source_watermark_rowid.max(row.recorded_at_ms);
        facts.push(fact_from_source(
            row.recorded_at_ms,
            &row.record,
            &pricing_rules,
        )?);
    }
    let completed_at_ms = axon_time::unix_now_ms();
    let changed_facts = repository.project_facts_with_watermarks(
        &facts,
        source_watermark_rowid,
        completed_at_ms,
        &advanced_threads,
    )?;
    Ok(UsageProjectionReport {
        projected_records,
        changed_facts,
        index_only_threads,
        source_watermark_rowid,
        completed_at_ms,
    })
}

/// 读取 thread 事件面里的轮次事实。
///
/// 水位是「上次投影到的记录时间（毫秒）」：取 `>=` 而不是 `>`，同毫秒的多轮宁可重
/// 投影一次（事实按 `(sessionId, assistantPartId)` 幂等覆盖），也不能漏掉一轮。
/// 活动事实的键同时参与对账，中途落盘的同一轮在终态更新后必定重读。
///
/// 增量口径：先用 thread 派生索引判断「哪些会话在上次投影之后写过」，只读这些会话的
/// 头部分片 + 尾部分片；索引缺失（旧库首次运行）才回退整表投影。
fn read_thread_usage_rows(
    axon_root: &Path,
    thread_watermarks: &std::collections::HashMap<String, u64>,
    reconcile_keys: &[(String, String)],
    deadline: Instant,
) -> Result<UsageSourceRead, String> {
    let store = JsonlThreadEventStore;
    let reconcile = reconcile_keys
        .iter()
        .collect::<std::collections::HashSet<_>>();
    let (details, advanced, index_only_threads) = match store
        .read_thread_index(axon_root)
        .map_err(|error| format!("读取 thread 索引失败：{error}"))?
    {
        Some(snapshot) => {
            let changed = snapshot
                .entries
                .into_iter()
                .filter(|entry| {
                    let previous = thread_watermarks
                        .get(&entry.thread_id)
                        .copied()
                        .unwrap_or(0);
                    entry.updated_at_ms > previous
                        || reconcile
                            .iter()
                            .any(|(session_id, _)| session_id == &entry.thread_id)
                })
                .map(|entry| (entry.thread_id, entry.updated_at_ms))
                .collect::<Vec<_>>();
            if changed.is_empty() {
                return Ok((Vec::new(), Vec::new(), 0));
            }
            read_changed_threads(axon_root, &changed, thread_watermarks, deadline)?
        }
        None => {
            // 索引缺失（旧库首次运行）：全量扫描一次，水位按各 thread 的最大轮次推进。
            let details = ThreadService::new(JsonlThreadEventStore)
                .scan_threads(axon_root)
                .map_err(|error| format!("扫描 thread 事件面失败：{error}"))?;
            let advanced = details.iter().filter_map(thread_advanced_to).collect();
            (details, advanced, 0)
        }
    };
    let mut rows = Vec::new();
    for detail in &details {
        let thread = &detail.thread;
        for turn in &detail.turns {
            let Some(metadata) = turn_metadata(&turn.token_usage_json) else {
                continue;
            };
            let recorded_at_ms = turn
                .completed_at_ms
                .or(turn.interrupted_at_ms)
                .unwrap_or(turn.started_at_ms);
            let key = (thread.thread_id.clone(), metadata.assistant_part_id.clone());
            /*
             * 逐 thread 比较水位，而不是一条全局时间戳。全局键下，任何一条落后的 thread
             * 都会把其他 thread 已投影过的轮次重新拉进来重算一遍。
             */
            let thread_watermark = thread_watermarks
                .get(&thread.thread_id)
                .copied()
                .unwrap_or(0);
            if recorded_at_ms < thread_watermark && !reconcile.contains(&key) {
                continue;
            }
            rows.push(UsageSourceRow {
                recorded_at_ms,
                record: ThreadUsageRecord {
                    session_id: thread.thread_id.clone(),
                    is_subagent: thread.parent_thread_id.is_some(),
                    origin_channel: metadata.origin_channel.clone(),
                    provider: thread.settings.provider.clone(),
                    model: thread.settings.model.clone(),
                    assistant_part_id: metadata.assistant_part_id.clone(),
                    usage: metadata.usage,
                    status: match turn.status {
                        axon_session::TurnStatus::Completed => UsageStatus::Completed,
                        axon_session::TurnStatus::Failed => UsageStatus::Failed,
                        axon_session::TurnStatus::Interrupted => UsageStatus::Interrupted,
                        axon_session::TurnStatus::Active => UsageStatus::Active,
                    },
                    provider_call_count: metadata.provider_call_count,
                    provider_duration_ms: metadata.provider_duration_ms,
                    upstream_model: metadata.upstream_model.clone(),
                    reasoning_effort: metadata.reasoning_effort.clone(),
                    request_path: metadata.request_path.clone(),
                    speed_mode: metadata.speed_mode.clone(),
                    ttft_ms: metadata.ttft_ms,
                    generation_speed_tps: metadata.generation_speed_tps,
                },
            });
        }
    }
    Ok((rows, advanced, index_only_threads))
}

/// 轮次 metadata 的只读解码；缺失时该轮不参与用量投影。
fn turn_metadata(
    token_usage_json: &Option<String>,
) -> Option<super::super::run_commands::run_thread_store::ThreadTurnMetadata> {
    serde_json::from_str(token_usage_json.as_deref()?).ok()
}

/// 增量读取「上次投影之后写过」的会话：只读头部分片（settings）与尾部分片（近期轮次）。
///
/// 尾部覆盖不足且水位早于尾部起点时，这部分轮次可能被漏掉，因此该会话回退整条读。
fn read_changed_threads(
    axon_root: &Path,
    indexed_threads: &[IndexedThread],
    thread_watermarks: &std::collections::HashMap<String, u64>,
    deadline: Instant,
) -> Result<ChangedThreadRead, String> {
    let store = JsonlThreadEventStore;
    let mut details = Vec::with_capacity(indexed_threads.len());
    let mut advanced = Vec::with_capacity(indexed_threads.len());
    let mut index_only_threads = 0_u64;
    for (index, (thread_id, updated_at_ms)) in indexed_threads.iter().enumerate() {
        /*
         * 时间预算到点即截断，剩余留给下一轮。第一个 thread 无论如何都要跑完：
         * 否则一旦上一轮把预算耗尽，下一轮会在同一个位置再次立刻超时，永远没有进展。
         */
        if index > 0 && Instant::now() >= deadline {
            break;
        }
        let previous = thread_watermarks.get(thread_id).copied().unwrap_or(0);
        let head = store
            .read_thread_head(axon_root, thread_id)
            .map_err(|error| format!("读取 thread 头部失败：{error}"))?;
        let tail = store
            .read_thread_tail(axon_root, thread_id, CHANGED_THREAD_TAIL_BUDGET_BYTES)
            .map_err(|error| format!("读取 thread 尾部失败：{error}"))?;
        /*
         * 索引里还挂着、分片却已经不在了。这是**派生缓存与文件面的失配**，不是故障：
         * thread 索引（`axon-session` 侧的 `thread-index.v1.jsonl`）只是缓存，它的删除
         * 补丁尽力而为（写失败只丢缓存），分片也可能被仓库之外的清理动作直接删掉，
         * 两种情形都会留下这种「只有索引、没有分片」的条目。
         *
         * 它对用量没有任何含义：头部与尾部都读不到记录，就没有可投影的轮次。跳过它
         * 不会丢已汇总的用量，因为事实与日桶都落在 usage 库的 `usage_facts` /
         * `usage_rollup_day` 里，按 `(session_id, assistant_part_id)` 记账，与 thread
         * 索引无关；一条被外部删掉分片的 thread 也不能把整桶统计永久打死。
         *
         * 所以这里只留 DEBUG：现场没有可执行动作，WARNING 只会按 5 分钟的汇总周期刷屏。
         *
         * 但必须把它**移出增量集合**，否则每轮都会重新选中再跳过，白吃时间预算：水位是
         * 「已处理到这个时刻」的持久记录，推进到索引行的 `updated_at_ms` 之后
         * `updated_at_ms > 水位` 不再成立。它是自愈的：分片若因新事件重新出现，
         * `updated_at_ms` 会越过水位，该 thread 自然回到增量集合。
         */
        if head.is_empty() && tail.records.is_empty() {
            advanced.push((thread_id.clone(), *updated_at_ms));
            index_only_threads = index_only_threads.saturating_add(1);
            /*
             * 只在水位真的推进时留痕：极端情况下这条 thread 还有 active 事实留在对账
             * 集合里，它会绕过水位被重新选中，此时再打印一遍没有任何信息量。
             */
            if *updated_at_ms > previous {
                axon_logger::debug(&format!(
                    "[usage-rollup] 跳过索引中已无分片的 thread：{thread_id}"
                ));
            }
            continue;
        }
        let tail_start_ms = tail.records.first().map(|record| record.recorded_at_ms);
        let safe = tail.complete || tail_start_ms.is_some_and(|earliest| previous >= earliest);
        if !safe {
            match ThreadService::new(JsonlThreadEventStore).read_thread(axon_root, thread_id) {
                Ok(detail) => {
                    if let Some(entry) = thread_advanced_to(&detail) {
                        advanced.push(entry);
                    }
                    details.push(detail);
                }
                // 同一类幽灵记录：预算外要整条重读时才发现分片不完整，同样跳过而不是整体失败。
                Err(error) => axon_logger::warning(&format!(
                    "[usage-rollup] 跳过不可读 thread {thread_id}（{error}），本次不投影该条"
                )),
            }
            continue;
        }
        let mut records = head;
        records.extend(tail.records);
        records.sort_by_key(|record| record.sequence);
        records.dedup_by_key(|record| record.sequence);
        let projected = axon_session::project_threads(&records);
        for detail in &projected {
            if let Some(entry) = thread_advanced_to(detail) {
                advanced.push(entry);
            }
        }
        details.extend(projected);
    }
    Ok((details, advanced, index_only_threads))
}

/// 该 thread 本次已投影到的最大轮次时间；没有任何轮次时返回 `None`（水位不动）。
fn thread_advanced_to(detail: &axon_session::ThreadDetail) -> Option<(String, u64)> {
    let latest = detail
        .turns
        .iter()
        .map(|turn| {
            turn.completed_at_ms
                .or(turn.interrupted_at_ms)
                .unwrap_or(turn.started_at_ms)
        })
        .max()?;
    Some((detail.thread.thread_id.clone(), latest))
}

fn fact_from_source(
    recorded_at_ms: u64,
    source: &ThreadUsageRecord,
    pricing_rules: &[axon_domain::ModelPriceRule],
) -> Result<UsageFact, String> {
    let (hour_bucket_ms, day_bucket_ms) = local_buckets(recorded_at_ms)?;
    let usage_observed = source.usage.is_some();
    let usage = source.usage.unwrap_or_default();

    let (cost_micros, pricing_rule_id) =
        if let Some(rule) = axon_domain::match_rule(pricing_rules, &source.model) {
            let cost = axon_domain::calculate_cost_micros(
                rule,
                usage.total_input_tokens,
                usage.cache_read_input_tokens,
                usage.cache_write_input_tokens,
                usage.output_tokens,
            );
            (Some(cost), Some(rule.id.clone()))
        } else {
            (None, None)
        };

    Ok(UsageFact {
        session_id: source.session_id.clone(),
        assistant_part_id: source.assistant_part_id.clone(),
        recorded_at_ms,
        hour_bucket_ms,
        day_bucket_ms,
        provider: source.provider.clone(),
        model: source.model.clone(),
        source: UsageSource::from_origin(source.is_subagent, source.origin_channel.as_deref()),
        status: source.status,
        total_input_tokens: usage.total_input_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_write_input_tokens: usage.cache_write_input_tokens,
        output_tokens: usage.output_tokens,
        reasoning_output_tokens: usage.reasoning_output_tokens,
        provider_calls: source.provider_call_count,
        provider_duration_ms: source.provider_duration_ms,
        usage_observed,
        cost_micros,
        pricing_rule_id,
        recalculated_at_ms: None,
        source_fingerprint: sha256_hex(
            format!(
                "{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
                source.session_id,
                source.assistant_part_id,
                source.provider,
                source.model,
                source.status.as_str(),
                usage.total_input_tokens,
                usage.cache_read_input_tokens,
                usage.cache_write_input_tokens,
                usage.output_tokens,
                usage.reasoning_output_tokens,
                source.provider_call_count,
                source.provider_duration_ms
            )
            .as_bytes(),
        ),
        upstream_model: source.upstream_model.clone(),
        reasoning_effort: source.reasoning_effort.clone(),
        request_path: source.request_path.clone(),
        speed_mode: source.speed_mode.clone(),
        ttft_ms: source.ttft_ms,
        generation_speed_tps: source.generation_speed_tps,
    })
}

pub(super) fn period_start_ms(
    period: super::model::UsagePeriod,
    now_ms: u64,
) -> Result<u64, String> {
    if period == super::model::UsagePeriod::All {
        return Ok(0);
    }
    let now = local_datetime(now_ms)?;
    let days_back = match period {
        super::model::UsagePeriod::Today => 0,
        super::model::UsagePeriod::SevenDays => 6,
        super::model::UsagePeriod::ThirtyDays => 29,
        super::model::UsagePeriod::All => unreachable!(),
    };
    let date = now
        .date_naive()
        .checked_sub_days(chrono::Days::new(days_back))
        .ok_or_else(|| "usage 查询周期超出本地日期范围".to_owned())?;
    local_timestamp_ms(date.year(), date.month(), date.day(), 0)
}

fn local_buckets(recorded_at_ms: u64) -> Result<(u64, u64), String> {
    let local = local_datetime(recorded_at_ms)?;
    Ok((
        local_timestamp_ms(local.year(), local.month(), local.day(), local.hour())?,
        local_timestamp_ms(local.year(), local.month(), local.day(), 0)?,
    ))
}

fn local_datetime(timestamp_ms: u64) -> Result<DateTime<Local>, String> {
    let timestamp_ms =
        i64::try_from(timestamp_ms).map_err(|_| "usage 时间戳超出本地时间范围".to_owned())?;
    Local
        .timestamp_millis_opt(timestamp_ms)
        .single()
        .ok_or_else(|| "usage 时间戳无法转换为本地时间".to_owned())
}

fn local_timestamp_ms(year: i32, month: u32, day: u32, hour: u32) -> Result<u64, String> {
    let resolved = match Local.with_ymd_and_hms(year, month, day, hour, 0, 0) {
        LocalResult::Single(value) => value,
        LocalResult::Ambiguous(first, second) => first.min(second),
        LocalResult::None => return Err("usage 本地时间 bucket 不存在".to_owned()),
    };
    u64::try_from(resolved.timestamp_millis())
        .map_err(|_| "usage 本地时间 bucket 早于 Unix epoch".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_start_uses_local_calendar_days() {
        let now = Local
            .with_ymd_and_hms(2026, 7, 27, 12, 30, 0)
            .single()
            .expect("本地测试时间应有效");
        let now_ms = u64::try_from(now.timestamp_millis()).expect("测试时间应有效");
        let start = period_start_ms(super::super::model::UsagePeriod::SevenDays, now_ms)
            .expect("周期应可计算");
        let start = local_datetime(start).expect("开始时间应有效");
        assert_eq!((start.year(), start.month(), start.day()), (2026, 7, 21));
        assert_eq!((start.hour(), start.minute()), (0, 0));
    }

    #[test]
    fn usage_fact_reads_terminal_status_and_provider_counters_from_metadata() {
        let record = ThreadUsageRecord {
            session_id: "session-real".to_owned(),
            is_subagent: false,
            origin_channel: None,
            provider: "provider-real".to_owned(),
            model: "model-real".to_owned(),
            assistant_part_id: "assistant-real".to_owned(),
            usage: None,
            status: UsageStatus::Completed,
            provider_call_count: 1,
            provider_duration_ms: 123,
            upstream_model: None,
            reasoning_effort: None,
            request_path: None,
            speed_mode: None,
            ttft_ms: None,
            generation_speed_tps: None,
        };
        let fact = fact_from_source(axon_time::unix_now_ms(), &record, &[])
            .expect("缺用量的轮次不应阻断 usage 投影");

        assert_eq!(fact.status, UsageStatus::Completed);
        assert_eq!(fact.provider_calls, 1);
        assert_eq!(fact.provider_duration_ms, 123);
        assert!(!fact.usage_observed);
        assert!(fact.cost_micros.is_none());
        assert!(fact.pricing_rule_id.is_none());
    }

    #[test]
    fn fact_from_source_applies_matched_pricing_rule() {
        let rule = axon_domain::ModelPriceRule {
            id: "rule-test-1".to_string(),
            model_pattern: "gpt-4o*".to_string(),
            pricing_style: axon_domain::PricingStyle::OpenAi,
            input_price_per_m_micros: 2_500_000,
            output_price_per_m_micros: 10_000_000,
            cache_read_price_per_m_micros: 1_250_000,
            cache_write_price_per_m_micros: 0,
            multiplier_basis_points: 10_000,
            priority: 1,
            created_at_ms: 1000,
            updated_at_ms: 1000,
        };

        let record = ThreadUsageRecord {
            session_id: "sess-price".to_owned(),
            is_subagent: false,
            origin_channel: None,
            provider: "openai".to_owned(),
            model: "gpt-4o".to_owned(),
            assistant_part_id: "asst-price".to_owned(),
            usage: Some(axon_agent_runtime::TokenUsageTelemetry {
                input_tokens: 800,
                cache_read_input_tokens: 200,
                cache_write_input_tokens: 0,
                output_tokens: 100,
                reasoning_output_tokens: 0,
                current_context_tokens: 1100,
                total_input_tokens: 1000,
                ..axon_agent_runtime::TokenUsageTelemetry::default()
            }),
            status: UsageStatus::Completed,
            provider_call_count: 1,
            provider_duration_ms: 250,
            upstream_model: None,
            reasoning_effort: None,
            request_path: None,
            speed_mode: None,
            ttft_ms: None,
            generation_speed_tps: None,
        };

        let fact =
            fact_from_source(axon_time::unix_now_ms(), &record, &[rule]).expect("应成功投影并计费");
        // cost_in = (800 * 2_500_000 + 500_000) / 1_000_000 = 2000
        // cost_out = (100 * 10_000_000 + 500_000) / 1_000_000 = 1000
        // cost_read = (200 * 1_250_000 + 500_000) / 1_000_000 = 250
        // total = 3250
        assert_eq!(fact.cost_micros, Some(3250));
        assert_eq!(fact.pricing_rule_id.as_deref(), Some("rule-test-1"));
        assert!(fact.recalculated_at_ms.is_none());
    }
}

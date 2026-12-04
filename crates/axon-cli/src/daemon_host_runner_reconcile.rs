//! 启动收敛：把「已归档线程、末轮却仍 Active」的陈旧轮次收口。
//!
//! 与 [`super::daemon_host_runner_requeue`] 同一条启动时序：pid 锁之后、宿主 start 之前。
//!
//! 为什么需要单独一环：`repair_open_turns` 只在「某个线程要被恢复使用」时才跑，因而一个
//! 再也没被打开的线程可以把 Active 轮次挂上数小时（现场：turn 26 从 20:16 挂到 22:16）。
//!
//! 收口范围刻意收窄到**已归档**线程：Idle 线程仍可能被重投的在途会话接着跑，daemon
//! 重启的正确语义是自动重试在途会话，而不是把它们标成中断；归档线程不会再被调度，
//! 残留 Active 才是真陈旧，按 R2 收口成 `Interrupted`。
//!
//! 幂等：收口后索引的 `last_turn_status` 变成终态，第二次启动不会再命中。
//! 有界：只遍历索引条目，不扫事件分片；单线程失败只告警，不阻断启动。

use std::path::Path;

use axon_session::{
    JsonlThreadEventStore, RepairOpenTurnsCommand, ThreadService, ThreadStatus, TurnRepairOutcome,
    TurnStatus,
};

/// 单次启动允许收口的线程数上限，避免异常数据把启动拖长。
const RECONCILE_MAX_THREADS: usize = 64;
/// 单次启动用于收敛的总时间预算。
///
/// 判据虽然是索引级的，但每个命中线程仍要读一次激活快照（全量解析该线程事件）；
/// 归档线程可能历史很长，不加预算就会把启动耗时交给数据规模决定。超预算即停止，
/// 剩余线程留给下一次启动，收敛本身是幂等的。
const RECONCILE_BUDGET: std::time::Duration = std::time::Duration::from_millis(200);

/// 收口陈旧 Active 轮次，返回本次收口的线程数。
pub(crate) fn reconcile_stale_open_turns(runtime_root: &Path, now_ms: u64) -> usize {
    let store = JsonlThreadEventStore;
    let index = match store.read_thread_index(runtime_root) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return 0,
        Err(error) => {
            axon_logger::warning(&format!("启动收敛：thread 索引不可读，跳过：{error}"));
            return 0;
        }
    };

    let stale: Vec<String> = index
        .entries
        .into_iter()
        .filter(|entry| {
            // R1：已有终态的一律不动。
            // 只收口**已归档**线程的陈旧轮次：Idle 线程仍可能被重投的会话接着跑，
            // daemon 重启的正确语义是自动重试在途会话，而不是把它们标成中断
            // （用户明确要求）。归档线程不会再被调度，残留 Active 才是真陈旧。
            entry.last_turn_status == Some(TurnStatus::Active)
                && matches!(entry.status, ThreadStatus::Archived)
        })
        .take(RECONCILE_MAX_THREADS)
        .map(|entry| entry.thread_id)
        .collect();
    if stale.is_empty() {
        return 0;
    }

    let service = ThreadService::new(JsonlThreadEventStore);
    let mut reconciled = 0_usize;
    let started = std::time::Instant::now();
    let mut skipped = 0_usize;
    for thread_id in stale {
        if started.elapsed() >= RECONCILE_BUDGET {
            skipped = skipped.saturating_add(1);
            continue;
        }
        let activation = match service.read_thread_activation(runtime_root, &thread_id) {
            Ok(activation) => activation,
            Err(error) => {
                axon_logger::warning(&format!(
                    "启动收敛：thread {thread_id} 激活态读取失败，跳过：{error}"
                ));
                continue;
            }
        };
        if activation.active_turn_id.is_none() {
            continue;
        }
        match service.repair_open_turns(
            runtime_root,
            RepairOpenTurnsCommand {
                thread_id: thread_id.clone(),
                recorded_at_ms: now_ms,
                known_next_sequence: Some(activation.next_sequence),
            },
        ) {
            Ok(TurnRepairOutcome::Repaired {
                turn_ids,
                synthetic_results,
            }) => {
                reconciled += 1;
                axon_logger::warning(&format!(
                    "启动收敛：thread {thread_id} 陈旧轮次 {} 已收口，补合成工具结果 {synthetic_results} 条，reason=startup_reconcile",
                    turn_ids.join(", ")
                ));
            }
            Ok(TurnRepairOutcome::Balanced) => {}
            Err(error) => axon_logger::warning(&format!(
                "启动收敛：thread {thread_id} 收口失败，保留现状：{error}"
            )),
        }
    }
    if skipped > 0 {
        axon_logger::warning(&format!(
            "启动收敛：时间预算 {}ms 用尽，跳过 {skipped} 个线程，留给下次启动（收敛幂等）",
            RECONCILE_BUDGET.as_millis()
        ));
    }
    if reconciled > 0 {
        axon_logger::warning(&format!("启动收敛：本次收口 {reconciled} 个线程的陈旧轮次"));
    }
    reconciled
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::reconcile_stale_open_turns;

    #[test]
    fn reconcile_is_a_near_no_op_without_an_index() {
        // 回归守卫：没有 thread 索引时必须立即返回，不能因为启动收敛引入启动耗时。
        let directory = axon_test_support::test_temp_dir();
        let started = Instant::now();
        let reconciled = reconcile_stale_open_turns(directory.path(), 1);
        let elapsed = started.elapsed();
        assert_eq!(reconciled, 0);
        assert!(
            elapsed < Duration::from_millis(200),
            "无索引时启动收敛耗时应远低于预算，实测 {elapsed:?}"
        );
    }
}

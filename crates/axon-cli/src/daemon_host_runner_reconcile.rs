//! 启动收敛：把「线程已空闲、末轮却仍 Active」的陈旧轮次收口。
//!
//! 与 [`super::daemon_host_runner_requeue`] 同一条启动时序：pid 锁之后、宿主 start 之前。
//!
//! 为什么需要单独一环：`repair_open_turns` 只在「某个线程要被恢复使用」时才跑，
//! 因而一个再也没被打开的线程可以把 Active 轮次挂上数小时（现场：turn 26 从 20:16
//! 挂到 22:16）。这里的判据只吃权威 thread 索引——索引里线程已经 `Idle`/`Archived`，
//! 末轮却还是 `Active`，这是不可能同时成立的状态，直接按 R2 收口成 `Interrupted`。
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
            // R1：已有终态的一律不动。R2：只有「线程已空闲、末轮仍 Active」才收口。
            entry.last_turn_status == Some(TurnStatus::Active)
                && matches!(entry.status, ThreadStatus::Idle | ThreadStatus::Archived)
        })
        .take(RECONCILE_MAX_THREADS)
        .map(|entry| entry.thread_id)
        .collect();
    if stale.is_empty() {
        return 0;
    }

    let service = ThreadService::new(JsonlThreadEventStore);
    let mut reconciled = 0_usize;
    for thread_id in stale {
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
    if reconciled > 0 {
        axon_logger::warning(&format!("启动收敛：本次收口 {reconciled} 个线程的陈旧轮次"));
    }
    reconciled
}

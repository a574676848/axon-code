//! 守护进程停止请求通道：调用方只写一个请求文件，守护进程自行退出。
//!
//! 守护进程由计划任务以 `HighestAvailable` 启动，而 `axon daemon stop` 通常由普通用户
//! shell 执行；跨完整性级别无法结束对方进程（`taskkill` 只会得到 Access is denied）。
//! 因此停止采用「请求退出」而不是「杀死进程」：调用方写文件，守护进程自行 drain 并退出，
//! 全程不要求调用方具备与守护进程相同的权限。计划任务结束与强制结束只作为兜底。
//!
//! 请求文件与 `daemon.pid` 同目录，这样停止与存活判据共用同一个运行态根。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 停止请求文件名。
pub(super) const DAEMON_STOP_FILE_NAME: &str = "daemon.stop";

/// 观察到停止请求后，留给在跑轮次收口的预算。
///
/// 没有预算时，一次 `daemon restart` 会被在跑的轮次拖到分钟级：现场实测旧进程在停止
/// 请求之后仍跑了 60 秒才退出，期间网关端口无人监听，桌面端直接报「未连接」。到点强制
/// 退出是安全的：运行态库是 WAL 崩溃安全模型，遗留轮次由启动恢复路径补收口记录
/// （现场日志里那条「崩溃遗留轮次…已在恢复前收口，补合成工具结果」就是这条路径）。
///
/// 取 8 秒：够在跑的单个工具调用收尾，又不会让重启体感变成分钟级。
pub(super) const DAEMON_DRAIN_BUDGET_MS: u64 = 8_000;

/// 停止请求文件的完整路径。
pub(super) fn stop_request_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(DAEMON_STOP_FILE_NAME)
}

/// 写入停止请求；重复请求幂等。
///
/// 文件内容记录发起方 PID，仅用于排障，不参与判定。
///
/// 非 Windows 的守护进程由 systemd / launchd 收口，不产生请求文件，
/// 因此该函数在那些平台只由测试驱动，需要显式抑制 dead_code。
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn request(runtime_dir: &Path) -> Result<(), String> {
    let path = stop_request_path(runtime_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("创建守护进程停止请求目录失败: {error}"))?;
    }
    std::fs::write(&path, std::process::id().to_string())
        .map_err(|error| format!("写入守护进程停止请求失败: {error}"))
}

/// 清除停止请求。
///
/// 两个时机必须调用：启动前（避免陈旧请求立刻结束新进程）与停止收尾。
pub(super) fn clear(runtime_dir: &Path) {
    let _ = std::fs::remove_file(stop_request_path(runtime_dir));
}

/// 是否已有停止请求。
pub(super) fn is_requested(runtime_dir: &Path) -> bool {
    stop_request_path(runtime_dir).is_file()
}

/// 在后台观察停止请求，出现即置位 `stop_requested`。
///
/// 轮询间隔由调用方给出：生产用 `SERVICE_STOP_WAKEUP_POLL_MS`，测试用毫秒级。
///
/// `drain_budget` 为 `Some` 时，**置位之后**再起一条一次性看门线程：睡满预算仍未退出就
/// 强制结束进程。看门线程只在停机那一次存在，不引入常驻轮询，观察循环本身已经在跑，
/// 复用它可以避免多养一条永久线程。
pub(super) fn watch(
    runtime_dir: PathBuf,
    stop_requested: Arc<AtomicBool>,
    poll_interval: Duration,
    drain_budget: Option<Duration>,
) {
    std::thread::spawn(move || {
        while !stop_requested.load(Ordering::Acquire) {
            if is_requested(&runtime_dir) {
                stop_requested.store(true, Ordering::Release);
                if let Some(budget) = drain_budget {
                    spawn_drain_deadline(budget);
                }
                return;
            }
            std::thread::sleep(poll_interval);
        }
    });
}

/// 停机预算看门狗：睡满预算后强制退出，避免一次重启被在跑的轮次拖成分钟级。
///
/// 只依赖 `std::thread` 与 `std::process::exit`，三平台同一份实现。退出码取 0：这是**计划内
/// 停机**，不该被服务管理器当成失败重启；真正的失败由 fence 路径用非零码上报。
///
/// 到点仍有在跑的轮次时进程被硬停，遗留记录由启动恢复路径补收口；那条路径本就在处理
/// 崩溃遗留（现场日志里「崩溃遗留轮次…已在恢复前收口」即此）。
fn spawn_drain_deadline(budget: Duration) {
    std::thread::Builder::new()
        .name("axon-drain-deadline".to_owned())
        .spawn(move || {
            std::thread::sleep(budget);
            std::process::exit(0);
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_and_clear_round_trip() {
        let dir = axon_test_support::test_temp_dir();
        let root = dir.path();
        assert!(!is_requested(root), "初始不应存在停止请求");
        request(root).expect("写入停止请求");
        assert!(is_requested(root), "写入后应判定为已请求停止");
        clear(root);
        assert!(!is_requested(root), "清除后不应再判定为已请求停止");
        // 重复清除必须幂等：停止路径可能多次收尾。
        clear(root);
    }

    #[test]
    fn watcher_flips_the_flag_when_the_request_appears() {
        let dir = axon_test_support::test_temp_dir();
        let flag = Arc::new(AtomicBool::new(false));
        watch(
            dir.path().to_path_buf(),
            Arc::clone(&flag),
            Duration::from_millis(5),
            None,
        );
        std::thread::sleep(Duration::from_millis(30));
        assert!(!flag.load(Ordering::Acquire), "无请求时不应自行置位");

        request(dir.path()).expect("写入停止请求");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !flag.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(flag.load(Ordering::Acquire), "请求出现后应立即置位停止标志");
    }
}

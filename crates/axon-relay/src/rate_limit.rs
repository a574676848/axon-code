//! 中继服务器速率限制与并发连接配额控制。

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const MAX_TRACKED_IPS: usize = 4096;
const MAX_TRACKED_SESSIONS: usize = 4096;

/// 按单源 IP、每宿主会话及每会话吞吐执行无持久化内存限流。
#[derive(Debug)]
pub struct RelayLimiter {
    max_conns_per_ip: usize,
    max_bytes_per_sec: usize,
    ip_counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
    session_windows: Arc<Mutex<HashMap<String, ThroughputWindow>>>,
}

#[derive(Debug, Clone, Copy)]
struct ThroughputWindow {
    window_start: Instant,
    bytes_in_window: usize,
}

/// 归属于单个客户端/宿主机 IP 的连接计数守卫，释放连接时自动归还配额。
#[derive(Debug)]
pub struct IpConnGuard {
    ip: IpAddr,
    ip_counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
}

impl Drop for IpConnGuard {
    fn drop(&mut self) {
        let mut guard = self
            .ip_counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = guard.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.remove(&self.ip);
            }
        }
    }
}

impl RelayLimiter {
    /// 构造限流器。
    #[must_use]
    pub fn new(max_conns_per_ip: usize, max_bytes_per_sec: usize) -> Self {
        Self {
            max_conns_per_ip: max_conns_per_ip.max(1),
            max_bytes_per_sec: max_bytes_per_sec.max(1024),
            ip_counts: Arc::new(Mutex::new(HashMap::new())),
            session_windows: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 尝试为来源 IP 申请一条连接配额；超限返回 `None`。
    pub fn try_acquire_ip(&self, ip: IpAddr) -> Option<IpConnGuard> {
        let mut guard = self
            .ip_counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.contains_key(&ip) && guard.len() >= MAX_TRACKED_IPS {
            return None;
        }
        let entry = guard.entry(ip).or_insert(0);
        if *entry >= self.max_conns_per_ip {
            return None;
        }
        *entry += 1;
        Some(IpConnGuard {
            ip,
            ip_counts: Arc::clone(&self.ip_counts),
        })
    }

    /// 校验当前会话在 1 秒滑动窗口内是否允许发送 `bytes` 字节。
    pub fn allow_session_bytes(&self, session_id: &str, bytes: usize) -> bool {
        let mut guard = self
            .session_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        if !guard.contains_key(session_id) && guard.len() >= MAX_TRACKED_SESSIONS {
            guard.retain(|_, window| now.duration_since(window.window_start).as_secs() < 1);
            if guard.len() >= MAX_TRACKED_SESSIONS
                && let Some(oldest) = guard
                    .iter()
                    .min_by_key(|(_, window)| window.window_start)
                    .map(|(sid, _)| sid.clone())
            {
                guard.remove(&oldest);
            }
        }
        let entry = guard
            .entry(session_id.to_owned())
            .or_insert(ThroughputWindow {
                window_start: now,
                bytes_in_window: 0,
            });
        if now.duration_since(entry.window_start).as_secs() >= 1 {
            entry.window_start = now;
            entry.bytes_in_window = 0;
        }
        if entry.bytes_in_window.saturating_add(bytes) > self.max_bytes_per_sec {
            return false;
        }
        entry.bytes_in_window = entry.bytes_in_window.saturating_add(bytes);
        true
    }

    /// 清理已关闭会话的速率窗口记录。
    pub fn remove_session(&self, session_id: &str) {
        self.session_windows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
    }
}

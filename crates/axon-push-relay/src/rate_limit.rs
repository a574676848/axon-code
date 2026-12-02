//! 基于源 IP 的分钟级内存限流器（无持久化状态）。

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WINDOW_DURATION: Duration = Duration::from_secs(60);
const MAX_TRACKED_IPS: usize = 4096;

struct IpBucket {
    window_start: Instant,
    count: usize,
}

/// 进程内无状态 IP 速率限制器。
pub(crate) struct IpRateLimiter {
    max_per_minute: usize,
    buckets: Mutex<HashMap<IpAddr, IpBucket>>,
}

impl IpRateLimiter {
    pub(crate) fn new(max_per_minute: usize) -> Self {
        Self {
            max_per_minute: max_per_minute.max(1),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn allow(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let mut guard = match self.buckets.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !guard.contains_key(&ip) && guard.len() >= MAX_TRACKED_IPS {
            guard.retain(|_, bucket| now.duration_since(bucket.window_start) < WINDOW_DURATION);
            if guard.len() >= MAX_TRACKED_IPS
                && let Some(oldest_ip) = guard
                    .iter()
                    .min_by_key(|(_, bucket)| bucket.window_start)
                    .map(|(addr, _)| *addr)
            {
                guard.remove(&oldest_ip);
            }
        }
        let entry = guard.entry(ip).or_insert(IpBucket {
            window_start: now,
            count: 0,
        });
        if now.duration_since(entry.window_start) >= WINDOW_DURATION {
            entry.window_start = now;
            entry.count = 0;
        }
        if entry.count >= self.max_per_minute {
            return false;
        }
        entry.count += 1;
        true
    }
}

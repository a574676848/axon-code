//! 固定容量 Gateway mailbox；满载时拒绝写入，避免无限堆积。

use super::{GatewayKernelError, GatewayLifecycle};
use std::sync::{
    Mutex,
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
};
use std::time::Duration;

/// 固定容量 mailbox；满载时拒绝写入，避免无限堆积。
pub struct GatewayMailbox<T> {
    sender: SyncSender<T>,
    receiver: Mutex<Receiver<T>>,
}

impl<T> GatewayMailbox<T> {
    /// 创建至少容量为 1 的 mailbox。
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (sender, receiver) = mpsc::sync_channel(capacity.max(1));
        Self {
            sender,
            receiver: Mutex::new(receiver),
        }
    }

    /// 非阻塞写入；满载返回 `false`。
    pub fn try_send(&self, value: T) -> bool {
        match self.sender.try_send(value) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// 在指定时间内读取一条消息。
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<T>, GatewayKernelError> {
        let receiver = self
            .receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match receiver.recv_timeout(timeout) {
            Ok(value) => Ok(Some(value)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(GatewayKernelError::InvalidLifecycle(
                GatewayLifecycle::Stopped,
            )),
        }
    }
}

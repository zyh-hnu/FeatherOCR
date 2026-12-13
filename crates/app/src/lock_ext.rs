//! Mutex 加锁辅助：锁中毒时取回内部数据继续运行。
//!
//! 标准库的 `lock().unwrap()` 在锁被中毒（持锁线程 panic）后会让所有后续加锁者连锁 panic。
//! 本程序保护的都是状态文本、配置、通道接收端等简单数据，丢弃"中毒"标记继续使用比整体崩溃更合适。

use std::sync::{Mutex, MutexGuard};

pub trait LockExt<T> {
    /// 加锁；若锁已中毒，直接取回内部数据（不 panic）。
    fn lock_or_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> LockExt<T> for Mutex<T> {
    fn lock_or_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn recovers_from_poisoned_lock() {
        let m = Arc::new(Mutex::new(1));
        let m2 = Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let _guard = m2.lock().unwrap();
            panic!("故意中毒");
        })
        .join();
        assert!(m.is_poisoned());
        *m.lock_or_recover() += 1;
        assert_eq!(*m.lock_or_recover(), 2);
    }
}

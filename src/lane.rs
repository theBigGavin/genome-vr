use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// 单进程内每个 Lane 的执行互斥锁；不同 Lane 仍可并行。
#[derive(Clone, Default)]
pub struct LaneExecutionLocks {
    locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl LaneExecutionLocks {
    pub fn get(&self, lane_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.entry(lane_id.to_owned()).or_default().clone()
    }

    pub async fn lock(&self, lane_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.get(lane_id).lock_owned().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn same_lane_is_exclusive_while_other_lanes_are_independent() {
        let locks = LaneExecutionLocks::default();
        let first = locks.lock("lane-a").await;
        let same_lane = locks.get("lane-a");
        let other_lane = locks.get("lane-b");
        assert!(same_lane.try_lock().is_err());
        assert!(other_lane.try_lock().is_ok());

        drop(first);
        assert!(same_lane.try_lock().is_ok());
    }
}

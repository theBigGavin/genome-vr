//! 一次逻辑执行的统一事件收集与报告提交边界。

use std::time::Instant;

use crate::{
    model::{ExecutionReport, StreamEvent},
    work::WorkStore,
};

/// UI、daemon、后台和库调用共用同一报告生命周期，避免入口各自记账。
pub struct ExecutionScope {
    started: Instant,
    events: Vec<StreamEvent>,
}

impl ExecutionScope {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            events: Vec::new(),
        }
    }

    pub fn record(&mut self, event: &StreamEvent) {
        self.events.push(event.clone());
    }

    pub fn finish(self, store: &WorkStore, lane_id: Option<String>, execution_id: Option<String>) {
        let report = ExecutionReport::from_events(
            u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            lane_id,
            execution_id,
            self.events,
        );
        if let Err(error) = store.save_execution_report(&report) {
            tracing::warn!(error = %format!("{error:#}"), "统一执行明细保存失败");
        }
    }
}

impl Default for ExecutionScope {
    fn default() -> Self {
        Self::new()
    }
}

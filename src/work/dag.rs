//! 垂直切片 DAG、预算、frontier 与人工介入状态。

use super::*;

#[derive(Clone, Debug)]
pub struct PlanRuntime {
    pub plan_id: String,
    pub budget: DagBudget,
    pub elapsed_ms: u64,
    pub resume_count: u32,
    pub last_error_fingerprint: Option<String>,
    pub repeated_error_count: u32,
}

fn block_failed_dependents_tx(connection: &Connection, plan_id: &str) -> anyhow::Result<usize> {
    let changed = connection.execute(
        "WITH RECURSIVE descendants(id) AS (
             SELECT id FROM work_items
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
               AND status IN ('failed', 'needs_intervention')
             UNION
             SELECT d.work_item_id FROM work_item_dependencies d
             JOIN descendants parent ON d.depends_on = parent.id
         )
         UPDATE work_items SET status = 'blocked',
             blocked_reason = COALESCE(blocked_reason, '上游切片失败或需要人工处理'),
             assigned_worker = NULL, lease_expires_at = NULL,
             version = version + 1, updated_at = ?2
         WHERE id IN (SELECT id FROM descendants)
           AND status IN ('pending', 'ready', 'blocked')",
        params![plan_id, Utc::now().to_rfc3339()],
    )?;
    Ok(changed)
}

fn query_plan_runtime(
    connection: &Connection,
    plan_id: &str,
) -> anyhow::Result<Option<PlanRuntime>> {
    let row = connection
        .query_row(
            "SELECT budget_json, elapsed_ms, resume_count, last_error_fingerprint,
                    repeated_error_count FROM plan_runtime WHERE plan_id = ?1",
            [plan_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, u32>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, u32>(4)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(budget, elapsed_ms, resume_count, fingerprint, repeated)| {
            Ok(PlanRuntime {
                plan_id: plan_id.to_owned(),
                budget: serde_json::from_str(&budget).context("计划预算 JSON 已损坏")?,
                elapsed_ms: u64::try_from(elapsed_ms).unwrap_or(u64::MAX),
                resume_count,
                last_error_fingerprint: fingerprint,
                repeated_error_count: repeated,
            })
        },
    )
    .transpose()
}

pub(super) fn vertical_plan_id(
    connection: &Connection,
    work_item_id: &str,
) -> anyhow::Result<String> {
    connection
        .query_row(
            "SELECT json_extract(input_json, '$.plan_id') FROM work_items
             WHERE id = ?1 AND kind = 'vertical_slice'",
            [work_item_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .context("垂直切片工作单不存在")
}

fn validate_persisted_dependencies(connection: &Connection, plan_id: &str) -> anyhow::Result<()> {
    let ids = connection
        .prepare(
            "SELECT id FROM work_items
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1",
        )?
        .query_map([plan_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
    if ids.is_empty() {
        bail!("计划 {plan_id} 没有垂直切片");
    }
    let mut dependencies = std::collections::BTreeMap::<String, Vec<String>>::new();
    let mut statement = connection.prepare(
        "SELECT d.work_item_id, d.depends_on FROM work_item_dependencies d
         JOIN work_items w ON w.id = d.work_item_id
         WHERE w.kind = 'vertical_slice' AND json_extract(w.input_json, '$.plan_id') = ?1",
    )?;
    let rows = statement.query_map([plan_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (work_item_id, depends_on) = row?;
        if work_item_id == depends_on || !ids.contains(&depends_on) {
            bail!("工作单 {work_item_id} 存在自依赖、跨计划或未知依赖 {depends_on}");
        }
        dependencies
            .entry(work_item_id)
            .or_default()
            .push(depends_on);
    }
    let mut visiting = std::collections::BTreeSet::new();
    let mut visited = std::collections::BTreeSet::new();
    for id in ids {
        visit_persisted_dependency(&id, &dependencies, &mut visiting, &mut visited)?;
    }
    Ok(())
}

fn visit_persisted_dependency(
    id: &str,
    dependencies: &std::collections::BTreeMap<String, Vec<String>>,
    visiting: &mut std::collections::BTreeSet<String>,
    visited: &mut std::collections::BTreeSet<String>,
) -> anyhow::Result<()> {
    if visited.contains(id) {
        return Ok(());
    }
    if !visiting.insert(id.to_owned()) {
        bail!("工作单依赖存在环：{id}");
    }
    for dependency in dependencies.get(id).into_iter().flatten() {
        visit_persisted_dependency(dependency, dependencies, visiting, visited)?;
    }
    visiting.remove(id);
    visited.insert(id.to_owned());
    Ok(())
}

impl WorkStore {
    pub fn create_vertical_slice(
        &self,
        plan_id: &str,
        lane_id: &str,
        contract: &SliceContract,
    ) -> anyhow::Result<WorkItem> {
        self.create_work_item(
            lane_id,
            "vertical_slice",
            serde_json::json!({
                "plan_id": plan_id,
                "contract": contract,
            }),
        )
    }

    pub fn create_vertical_plan(
        &mut self,
        plan_id: &str,
        objective: &str,
        plan: &SlicePlan,
    ) -> anyhow::Result<()> {
        let plan = SlicePlan::new_with_budget(plan.slices().to_vec(), plan.budget().clone())?;
        let transaction = self.transaction_with_immediate()?;
        let mut work_item_by_slice = std::collections::BTreeMap::new();
        for contract in plan.slices() {
            let lane =
                lanes::insert_lane(&transaction, &format!("{objective} / {}", contract.title))?;
            let item = insert_work_item(
                &transaction,
                &lane.id,
                "vertical_slice",
                serde_json::json!({
                    "plan_id": plan_id,
                    "contract": contract,
                }),
            )?;
            work_item_by_slice.insert(contract.id.clone(), item.id);
        }
        for contract in plan.slices() {
            for dependency in &contract.dependencies {
                transaction.execute(
                    "INSERT INTO work_item_dependencies (work_item_id, depends_on) VALUES (?1, ?2)",
                    [
                        &work_item_by_slice[&contract.id],
                        &work_item_by_slice[dependency],
                    ],
                )?;
            }
        }
        validate_persisted_dependencies(&transaction, plan_id)?;
        transaction.execute(
            "INSERT INTO plan_runtime
             (plan_id, budget_json, elapsed_ms, resume_count, last_error_fingerprint, repeated_error_count, updated_at)
             VALUES (?1, ?2, 0, 0, NULL, 0, ?3)",
            params![
                plan_id,
                serde_json::to_string(plan.budget())?,
                Utc::now().to_rfc3339()
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn add_work_item_dependency(
        &mut self,
        work_item_id: &str,
        depends_on: &str,
    ) -> anyhow::Result<()> {
        let transaction = self.transaction_with_immediate()?;
        let plan_id = vertical_plan_id(&transaction, work_item_id)?;
        if vertical_plan_id(&transaction, depends_on)? != plan_id {
            bail!("依赖不能跨计划或指向非垂直切片");
        }
        transaction.execute(
            "INSERT INTO work_item_dependencies (work_item_id, depends_on) VALUES (?1, ?2)",
            [work_item_id, depends_on],
        )?;
        validate_persisted_dependencies(&transaction, &plan_id)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn ensure_plan_runtime(
        &mut self,
        plan_id: &str,
        budget: &DagBudget,
    ) -> anyhow::Result<PlanRuntime> {
        self.connection.execute(
            "INSERT OR IGNORE INTO plan_runtime
             (plan_id, budget_json, elapsed_ms, resume_count, last_error_fingerprint, repeated_error_count, updated_at)
             VALUES (?1, ?2, 0, 0, NULL, 0, ?3)",
            params![
                plan_id,
                serde_json::to_string(budget)?,
                Utc::now().to_rfc3339()
            ],
        )?;
        self.plan_runtime(plan_id)?
            .context("计划运行状态初始化失败")
    }

    pub fn plan_runtime(&self, plan_id: &str) -> anyhow::Result<Option<PlanRuntime>> {
        query_plan_runtime(&self.connection, plan_id)
    }

    pub fn add_plan_elapsed(
        &mut self,
        plan_id: &str,
        elapsed: Duration,
    ) -> anyhow::Result<PlanRuntime> {
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        self.connection.execute(
            "UPDATE plan_runtime SET elapsed_ms = MIN(elapsed_ms + ?2, 9223372036854775807),
             updated_at = ?3 WHERE plan_id = ?1",
            params![plan_id, elapsed_ms, Utc::now().to_rfc3339()],
        )?;
        self.plan_runtime(plan_id)?.context("计划运行状态不存在")
    }

    pub fn register_plan_resume(&mut self, plan_id: &str) -> anyhow::Result<PlanRuntime> {
        self.connection.execute(
            "UPDATE plan_runtime SET resume_count = resume_count + 1, updated_at = ?2
             WHERE plan_id = ?1",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        self.plan_runtime(plan_id)?.context("计划运行状态不存在")
    }

    pub fn record_plan_error(
        &mut self,
        plan_id: &str,
        fingerprint: &str,
    ) -> anyhow::Result<PlanRuntime> {
        let current = self.plan_runtime(plan_id)?.context("计划运行状态不存在")?;
        let repeated = if current.last_error_fingerprint.as_deref() == Some(fingerprint) {
            current.repeated_error_count.saturating_add(1)
        } else {
            1
        };
        self.connection.execute(
            "UPDATE plan_runtime SET last_error_fingerprint = ?2, repeated_error_count = ?3,
             updated_at = ?4 WHERE plan_id = ?1",
            params![plan_id, fingerprint, repeated, Utc::now().to_rfc3339()],
        )?;
        self.plan_runtime(plan_id)?.context("计划运行状态不存在")
    }

    pub fn clear_plan_error(&mut self, plan_id: &str) -> anyhow::Result<()> {
        self.connection.execute(
            "UPDATE plan_runtime SET last_error_fingerprint = NULL, repeated_error_count = 0,
             updated_at = ?2 WHERE plan_id = ?1",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn start_work_item_by_id(&mut self, id: &str) -> anyhow::Result<WorkItem> {
        let item = self.work_item(id)?;
        let ready = match item.status {
            WorkStatus::Pending => {
                self.transition_work_item(&item.id, item.version, WorkStatus::Ready)?
            }
            WorkStatus::Ready => item,
            _ => bail!("只有 Pending 或 Ready 切片可以开始执行"),
        };
        self.claim_work_item(
            &ready.id,
            ready.version,
            "lane-executor",
            Duration::from_secs(300),
        )
    }

    /// 当前计划中所有依赖均已成功的待执行切片。
    pub fn vertical_slice_frontier(&self, plan_id: &str) -> anyhow::Result<Vec<WorkItem>> {
        self.vertical_slice_ids(plan_id, true)
    }

    pub fn vertical_slice_items(&self, plan_id: &str) -> anyhow::Result<Vec<WorkItem>> {
        self.vertical_slice_ids(plan_id, false)
    }

    fn vertical_slice_ids(
        &self,
        plan_id: &str,
        frontier_only: bool,
    ) -> anyhow::Result<Vec<WorkItem>> {
        let frontier = if frontier_only {
            "AND w.status IN ('pending', 'ready')
             AND NOT EXISTS (
                 SELECT 1 FROM work_item_dependencies d
                 JOIN work_items parent ON parent.id = d.depends_on
                 WHERE d.work_item_id = w.id AND parent.status != 'succeeded'
             )"
        } else {
            ""
        };
        let sql = format!(
            "SELECT w.id FROM work_items w
             WHERE w.kind = 'vertical_slice' AND json_extract(w.input_json, '$.plan_id') = ?1
             {frontier} ORDER BY w.created_at"
        );
        let ids = self
            .connection
            .prepare(&sql)?
            .query_map([plan_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.into_iter().map(|id| self.work_item(&id)).collect()
    }

    pub fn retry_vertical_slice(&self, id: &str) -> anyhow::Result<WorkItem> {
        let changed = self.connection.execute(
            "UPDATE work_items
             SET status = 'ready', blocked_reason = NULL, assigned_worker = NULL, lease_expires_at = NULL,
                 version = version + 1, updated_at = ?2
             WHERE id = ?1 AND status IN ('failed', 'cancelled')",
            params![id, Utc::now().to_rfc3339()],
        )?;
        if changed != 1 {
            bail!("只有失败或取消的切片可以恢复");
        }
        self.work_item(id)
    }

    /// 按 Lane 找到未完成的原计划，并原子重开其中失败或取消的切片。
    ///
    /// 返回计划 ID 和实际重开的工作单 ID；Ready/Pending 切片保持原状，
    /// 因而进程在重开后崩溃也可以继续同一 DAG。
    pub fn retry_vertical_plan_for_lane(
        &mut self,
        lane_id: &str,
    ) -> anyhow::Result<Option<(String, Vec<String>)>> {
        let transaction = self.transaction_with_immediate()?;
        let plan_id = transaction
            .query_row(
                "SELECT json_extract(input_json, '$.plan_id') FROM work_items
                 WHERE lane_id = ?1 AND kind = 'vertical_slice'
                   AND status IN ('pending', 'ready', 'failed', 'needs_intervention', 'cancelled')
                 ORDER BY updated_at DESC LIMIT 1",
                [lane_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(plan_id) = plan_id else {
            return Ok(None);
        };

        let ids = transaction
            .prepare(
                "SELECT id FROM work_items
                 WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
                 ORDER BY created_at",
            )?
            .query_map([&plan_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut items = Vec::with_capacity(ids.len());
        for id in &ids {
            let item = query_work_item(&transaction, id)?
                .with_context(|| format!("原计划工作单不存在：{id}"))?;
            items.push(item);
        }
        if items
            .iter()
            .any(|item| item.kind == "vertical_slice" && item.status == WorkStatus::Running)
        {
            bail!("原计划仍有运行中的切片，不能并发恢复");
        }
        if let Some(item) = items
            .iter()
            .find(|item| item.status == WorkStatus::NeedsIntervention)
        {
            bail!(
                "切片 {} 需要人工处理：{}",
                item.id,
                item.blocked_reason.as_deref().unwrap_or("未提供原因")
            );
        }
        let retry_ids = items
            .iter()
            .filter(|item| matches!(item.status, WorkStatus::Failed | WorkStatus::Cancelled))
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        let changed = transaction.execute(
            "UPDATE work_items
             SET status = 'ready', blocked_reason = NULL, assigned_worker = NULL, lease_expires_at = NULL,
                 version = version + 1, updated_at = ?2
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
               AND status IN ('failed', 'cancelled')",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        if changed != retry_ids.len() {
            bail!("原计划切片恢复数量发生变化，请重新读取状态");
        }
        transaction.execute(
            "UPDATE work_items SET status = 'pending', blocked_reason = NULL,
             version = version + 1, updated_at = ?2
             WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
               AND status = 'blocked'",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        transaction.commit()?;
        debug!(
            plan_id,
            lane_id,
            retry_count = retry_ids.len(),
            "原垂直切片 DAG 已恢复"
        );
        Ok(Some((plan_id, retry_ids)))
    }

    pub fn block_failed_dependents(&mut self, plan_id: &str) -> anyhow::Result<usize> {
        let transaction = self.transaction_with_immediate()?;
        let changed = block_failed_dependents_tx(&transaction, plan_id)?;
        transaction.commit()?;
        Ok(changed)
    }

    pub fn mark_plan_needs_intervention(
        &mut self,
        plan_id: &str,
        reason: &str,
    ) -> anyhow::Result<()> {
        let transaction = self.transaction_with_immediate()?;
        let target = transaction
            .query_row(
                "SELECT id, version FROM work_items
                 WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
                   AND status IN ('failed', 'ready', 'pending')
                 ORDER BY CASE status WHEN 'failed' THEN 0 WHEN 'ready' THEN 1 ELSE 2 END,
                          created_at LIMIT 1",
                [plan_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
            )
            .optional()?;
        let Some(target) = target else {
            let already_marked = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_items
                 WHERE kind = 'vertical_slice' AND json_extract(input_json, '$.plan_id') = ?1
                   AND status = 'needs_intervention')",
                [plan_id],
                |row| row.get::<_, bool>(0),
            )?;
            if already_marked {
                block_failed_dependents_tx(&transaction, plan_id)?;
                transaction.commit()?;
                return Ok(());
            }
            bail!("没有可标记为需要人工处理的切片");
        };
        let changed = transaction.execute(
            "UPDATE work_items SET status = 'needs_intervention', blocked_reason = ?3,
             assigned_worker = NULL, lease_expires_at = NULL,
             version = version + 1, updated_at = ?4
             WHERE id = ?1 AND version = ?2",
            params![target.0, target.1, reason, Utc::now().to_rfc3339()],
        )?;
        if changed != 1 {
            bail!("标记需要人工处理时工作单版本冲突");
        }
        block_failed_dependents_tx(&transaction, plan_id)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn resolve_needs_intervention(
        &mut self,
        lane_id: &str,
        resolution: &str,
    ) -> anyhow::Result<WorkItem> {
        if resolution.trim().is_empty() {
            bail!("人工处理说明不能为空");
        }
        let transaction = self.transaction_with_immediate()?;
        let item = transaction
            .query_row(
                "SELECT id, lane_id, kind, status, input_json, result_json, blocked_reason,
                        assigned_worker, lease_expires_at, attempt, version, created_at, updated_at
                 FROM work_items WHERE lane_id = ?1 AND kind = 'vertical_slice'
                   AND status = 'needs_intervention'
                 ORDER BY updated_at DESC LIMIT 1",
                [lane_id],
                row_to_work_item,
            )
            .optional()?
            .context("该 Lane 没有需要人工处理的垂直切片")?;
        let previous = item.blocked_reason.as_deref().unwrap_or("未提供原因");
        let plan_id = vertical_plan_id(&transaction, &item.id)?;
        transaction.execute(
            "UPDATE work_items SET status = 'failed', blocked_reason = ?3,
             version = version + 1, updated_at = ?4
             WHERE id = ?1 AND version = ?2 AND status = 'needs_intervention'",
            params![
                item.id,
                item.version,
                format!("人工处理完成：{resolution}；原阻塞原因：{previous}"),
                Utc::now().to_rfc3339()
            ],
        )?;
        transaction.execute(
            "UPDATE plan_runtime SET last_error_fingerprint = NULL, repeated_error_count = 0,
             updated_at = ?2 WHERE plan_id = ?1",
            params![plan_id, Utc::now().to_rfc3339()],
        )?;
        transaction.commit()?;
        self.work_item(&item.id)
    }
}

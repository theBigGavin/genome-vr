//! 垂直切片的验收、有界修复、DAG 执行和恢复。

use sha2::Digest;

use super::*;

impl<P: ModelProvider> Orchestrator<P> {
    fn slice_validation_failure(
        &self,
        contract: &SliceContract,
        work_item: &WorkItem,
    ) -> anyhow::Result<Option<String>> {
        if let Some(failure) = acceptance::structured_acceptance_failure(
            &self.store,
            self.project_root.as_deref(),
            contract,
            work_item,
        )? {
            return Ok(Some(failure));
        }
        let requires_test = contract.test_seam.is_some()
            || contract
                .acceptance_criteria
                .iter()
                .any(|criterion| criterion.contains("测试"));
        if !requires_test {
            return Ok(None);
        }
        let evidence = self.store.evidence_for_work_item(&work_item.id)?;
        if evidence.iter().any(|record| record.kind == "test_success") {
            return Ok(None);
        }
        Ok(Some(format!(
            "切片 {} 当前工作单缺少真实测试成功证据；请在最后一次代码修改后重新运行声明的测试，\
             并保持它为当前工作单最后一次项目测试；历史工作单、不同参数、test_stale、\
             最后修改前的测试或非最新失败结果均不能作为验收证据",
            contract.title
        )))
    }

    pub(crate) async fn execute_slice_with_repair(
        &mut self,
        lane_id: &str,
        contract: &SliceContract,
        target: Option<&ProposalTarget>,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        let max_attempts = contract.retry.max_attempts_per_dispatch;
        let mut feedback = None;
        for attempt in 1..=max_attempts {
            let input = if let Some(feedback) = &feedback {
                format!(
                    "{}\n上一轮验收或执行未通过：{}\n请诊断根因、最小修复并重新验证。",
                    contract.execution_prompt(
                        target
                            .map(|target| target.objective.as_str())
                            .unwrap_or("当前工程目标")
                    ),
                    feedback
                )
            } else {
                contract.execution_prompt(
                    target
                        .map(|target| target.objective.as_str())
                        .unwrap_or("当前工程目标"),
                )
            };
            let execution = self
                .execute_lane_as(&contract.lane_type, lane_id, &input, target, on_event)
                .await;
            match execution {
                Ok((answer, work_item)) => {
                    let failure = self.slice_validation_failure(contract, &work_item)?;
                    match failure {
                        None => return Ok((answer, work_item)),
                        Some(failure) if attempt < max_attempts => feedback = Some(failure),
                        Some(failure) => return Err(anyhow::anyhow!(failure)),
                    }
                }
                Err(error) if attempt < max_attempts => {
                    feedback = Some(format!("{error:#}"));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("切片修复循环最多执行 max_attempts 次")
    }

    pub(super) async fn execute_vertical_plan(
        &mut self,
        proposal: &ProposalRecord,
        target: &ProposalTarget,
        plan: SlicePlan,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        self.store
            .create_vertical_plan(&proposal.id, &target.objective, &plan)?;
        self.run_vertical_plan(&proposal.id, target, &[], plan.budget(), on_event)
            .await
    }

    pub(super) async fn resume_vertical_plan(
        &mut self,
        continuation_target: &ProposalTarget,
        lane_id: &str,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<Option<(String, WorkItem)>> {
        let Some((plan_id, recovered_slice_ids)) =
            self.store.retry_vertical_plan_for_lane(lane_id)?
        else {
            return Ok(None);
        };
        let budget = self
            .store
            .plan_runtime(&plan_id)?
            .map(|runtime| runtime.budget)
            .unwrap_or_default();
        self.store.ensure_plan_runtime(&plan_id, &budget)?;
        let runtime = self.store.register_plan_resume(&plan_id)?;
        if runtime.resume_count > budget.max_resume_count {
            let reason = format!(
                "DAG 恢复次数 {} 超过预算 {}",
                runtime.resume_count, budget.max_resume_count
            );
            self.store.mark_plan_needs_intervention(&plan_id, &reason)?;
            bail!(reason);
        }
        let original_target = self.store.proposal_target(&plan_id)?;
        let target = ProposalTarget {
            proposal_id: continuation_target.proposal_id.clone(),
            version: continuation_target.version,
            objective: original_target.objective,
            execution_input: format!(
                "{}\n\n恢复时用户补充：\n{}",
                original_target.execution_input, continuation_target.execution_input
            ),
            content_hash: continuation_target.content_hash.clone(),
            updated_at: continuation_target.updated_at,
        };
        let result = self
            .run_vertical_plan(&plan_id, &target, &recovered_slice_ids, &budget, on_event)
            .await?;
        Ok(Some(result))
    }

    fn slice_contract_for_execution(
        item: &WorkItem,
        recovered_slice_ids: &[String],
    ) -> anyhow::Result<SliceContract> {
        let mut contract: SliceContract = serde_json::from_value(item.input["contract"].clone())?;
        if recovered_slice_ids.contains(&item.id) {
            contract.execution_input = format!(
                "{}\n这是从失败工作单恢复的执行。请利用当前 Lane 已有对话、工具结果和证据，\
                 先诊断上次失败原因，不要重复已经成功的步骤，也不要另开任务。",
                contract.execution_input
            );
        }
        Ok(contract)
    }

    async fn run_vertical_plan(
        &mut self,
        plan_id: &str,
        target: &ProposalTarget,
        recovered_slice_ids: &[String],
        budget: &DagBudget,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        self.store.ensure_plan_runtime(plan_id, budget)?;
        let started = std::time::Instant::now();
        let result = self
            .run_vertical_plan_inner(
                plan_id,
                target,
                recovered_slice_ids,
                budget,
                started,
                on_event,
            )
            .await;
        self.store.add_plan_elapsed(plan_id, started.elapsed())?;
        match &result {
            Ok(_) => self.store.clear_plan_error(plan_id)?,
            Err(error) => {
                let fingerprint = error_fingerprint(&format!("{error:#}"));
                let runtime = self.store.record_plan_error(plan_id, &fingerprint)?;
                if runtime.repeated_error_count >= budget.max_repeated_errors {
                    let reason = format!(
                        "相同错误已连续出现 {} 次，停止自动恢复：{}",
                        runtime.repeated_error_count, error
                    );
                    self.store.mark_plan_needs_intervention(plan_id, &reason)?;
                    return Err(anyhow::anyhow!(reason));
                }
            }
        }
        result
    }

    async fn run_vertical_plan_inner(
        &mut self,
        plan_id: &str,
        target: &ProposalTarget,
        recovered_slice_ids: &[String],
        budget: &DagBudget,
        started: std::time::Instant,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        let existing = self.store.vertical_slice_items(plan_id)?;
        let mut answers = Vec::new();
        for item in existing
            .iter()
            .filter(|item| item.status == WorkStatus::Succeeded)
        {
            let contract = Self::slice_contract_for_execution(item, &[])?;
            if let Some(answer) = item
                .result
                .as_ref()
                .and_then(|result| result["answer"].as_str())
            {
                answers.push(format!("{}：{}", contract.title, answer));
            }
        }
        let mut last_work_item = None;
        let mut deferred_errors = Vec::new();
        loop {
            let items = self.store.vertical_slice_items(plan_id)?;
            if items
                .iter()
                .all(|item| item.status == WorkStatus::Succeeded)
            {
                break;
            }
            if let Some(item) = items
                .iter()
                .find(|item| item.status == WorkStatus::NeedsIntervention)
            {
                bail!(
                    "垂直切片 {} 需要人工处理：{}",
                    item.id,
                    item.blocked_reason.as_deref().unwrap_or("未提供原因")
                );
            }
            if let Some(failed) = items.iter().find(|item| item.status == WorkStatus::Failed) {
                let contract = Self::slice_contract_for_execution(failed, &[])?;
                if contract.failure_policy == FailurePolicy::FailFast {
                    self.store.block_failed_dependents(plan_id)?;
                    bail!("垂直切片 {} 执行失败；可从失败切片恢复", failed.id);
                }
            }
            let candidates = self.store.vertical_slice_frontier(plan_id)?;
            if candidates.is_empty() {
                if !deferred_errors.is_empty() {
                    bail!(
                        "独立分支已执行完毕，失败切片仍需恢复：{}",
                        deferred_errors.join("；")
                    );
                }
                bail!("切片 DAG 没有可执行 frontier，但仍有未完成切片");
            }
            let window_size = candidates.len().min(budget.max_parallel);
            let runtime = self
                .store
                .plan_runtime(plan_id)?
                .context("计划运行状态不存在")?;
            let used_attempts = items.iter().map(|item| item.attempt).sum::<u32>();
            let elapsed_ms = runtime
                .elapsed_ms
                .saturating_add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
            let budget_error = if elapsed_ms > budget.max_elapsed_seconds.saturating_mul(1_000) {
                Some(format!(
                    "DAG 累计耗时预算已耗尽：{}ms / {}ms",
                    elapsed_ms,
                    budget.max_elapsed_seconds * 1_000
                ))
            } else if used_attempts.saturating_add(window_size as u32)
                > budget.max_total_slice_attempts
            {
                Some(format!(
                    "DAG 总领取次数将超过预算：{} + {} / {}",
                    used_attempts, window_size, budget.max_total_slice_attempts
                ))
            } else {
                candidates
                    .iter()
                    .take(window_size)
                    .find(|item| item.attempt >= budget.max_slice_attempts)
                    .map(|item| {
                        format!(
                            "切片 {} 的恢复领取次数 {} 已达到预算 {}",
                            item.id, item.attempt, budget.max_slice_attempts
                        )
                    })
            };
            if let Some(reason) = budget_error {
                self.store.mark_plan_needs_intervention(plan_id, &reason)?;
                bail!(reason);
            }
            let frontier = candidates.into_iter().take(window_size).collect::<Vec<_>>();
            debug!(
                parallel_candidates = frontier.len(),
                max_parallel = budget.max_parallel,
                "推进切片 frontier"
            );
            if frontier.len() > 1
                && let Some(background) = self.background.as_ref()
            {
                let mut batch = Vec::new();
                for pending in frontier {
                    let contract =
                        Self::slice_contract_for_execution(&pending, recovered_slice_ids)?;
                    let running = self.store.start_work_item_by_id(&pending.id)?;
                    batch.push((contract, running));
                }
                let requests = batch
                    .iter()
                    .map(|(contract, running)| ParallelLaneRequest {
                        lane_id: running.lane_id.clone(),
                        contract: contract.clone(),
                        target: target.clone(),
                    })
                    .collect::<Vec<_>>();
                let results = background.execute_parallel(requests);
                let mut first_error = None;
                for ((contract, running), result) in batch.into_iter().zip(results) {
                    match result.result {
                        Ok((answer, agent_work_item)) => {
                            self.store.complete_work_item(
                                &running.id,
                                running.version,
                                serde_json::json!({
                                    "answer": answer,
                                    "agent_turn_id": agent_work_item.id,
                                    "slice_id": contract.id,
                                }),
                            )?;
                            answers.push(format!("{}：{}", contract.title, answer));
                            last_work_item = Some(agent_work_item);
                        }
                        Err(error) => {
                            let _ = self.store.transition_work_item(
                                &running.id,
                                running.version,
                                WorkStatus::Failed,
                            );
                            if first_error.is_none() {
                                first_error = Some((error, contract.failure_policy));
                            }
                        }
                    }
                }
                if let Some((error, policy)) = first_error {
                    self.store.block_failed_dependents(plan_id)?;
                    if policy == FailurePolicy::FailFast {
                        return Err(anyhow::anyhow!(error));
                    }
                    deferred_errors.push(error);
                }
                continue;
            }
            for running in frontier {
                let lane_id = running.lane_id.clone();
                let contract = Self::slice_contract_for_execution(&running, recovered_slice_ids)?;
                let running = self.store.start_work_item_by_id(&running.id)?;
                let execution = self
                    .execute_slice_with_repair(&lane_id, &contract, Some(target), on_event)
                    .await;
                match execution {
                    Ok((answer, agent_work_item)) => {
                        self.store.complete_work_item(
                            &running.id,
                            running.version,
                            serde_json::json!({
                                "answer": answer,
                                "agent_turn_id": agent_work_item.id,
                                "slice_id": contract.id,
                            }),
                        )?;
                        answers.push(format!("{}：{}", contract.title, answer));
                        last_work_item = Some(agent_work_item);
                    }
                    Err(error) => {
                        let _ = self.store.transition_work_item(
                            &running.id,
                            running.version,
                            WorkStatus::Failed,
                        );
                        self.store.block_failed_dependents(plan_id)?;
                        if contract.failure_policy == FailurePolicy::FailFast {
                            return Err(error);
                        }
                        deferred_errors.push(format!("{error:#}"));
                    }
                }
            }
        }
        let answer = answers.join("\n");
        let work_item = last_work_item.context("切片计划没有实际执行记录")?;
        Ok((answer, work_item))
    }
}

fn error_fingerprint(error: &str) -> String {
    let mut normalized = String::new();
    let mut previous_space = true;
    for character in error.chars().flat_map(char::to_lowercase) {
        let normalized_character = if character.is_alphanumeric() {
            character
        } else {
            ' '
        };
        if normalized_character == ' ' {
            if !previous_space {
                normalized.push(' ');
            }
            previous_space = true;
        } else {
            normalized.push(if character.is_ascii_digit() {
                '0'
            } else {
                character
            });
            previous_space = false;
        }
    }
    let normalized = normalized.chars().take(512).collect::<String>();
    let digest = sha2::Sha256::digest(normalized.as_bytes());
    format!("sha256:{}", hex::encode(digest))
}

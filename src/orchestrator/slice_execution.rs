//! 垂直切片的验收、有界修复、DAG 执行和恢复。

use super::*;

impl<P: ModelProvider> Orchestrator<P> {
    fn slice_validation_failure(
        &self,
        contract: &SliceContract,
        work_item: &WorkItem,
    ) -> anyhow::Result<Option<String>> {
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
             历史工作单、最后修改前的测试或非最新失败结果均不能作为验收证据",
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
        const MAX_ATTEMPTS: usize = 2;
        let mut feedback = None;
        for attempt in 1..=MAX_ATTEMPTS {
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
                        Some(failure) if attempt < MAX_ATTEMPTS => feedback = Some(failure),
                        Some(failure) => return Err(anyhow::anyhow!(failure)),
                    }
                }
                Err(error) if attempt < MAX_ATTEMPTS => {
                    feedback = Some(format!("{error:#}"));
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("切片修复循环最多执行 MAX_ATTEMPTS 次")
    }

    pub(super) async fn execute_vertical_plan(
        &mut self,
        proposal: &ProposalRecord,
        target: &ProposalTarget,
        plan: SlicePlan,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> anyhow::Result<(String, WorkItem)> {
        let mut work_item_by_slice = std::collections::BTreeMap::new();
        for contract in plan.slices() {
            let lane = self
                .store
                .create_lane(&format!("{} / {}", target.objective, contract.title))?;
            let item = self
                .store
                .create_vertical_slice(&proposal.id, &lane.id, contract)?;
            work_item_by_slice.insert(contract.id.clone(), item.id.clone());
        }
        for contract in plan.slices() {
            let item_id = work_item_by_slice[&contract.id].clone();
            for dependency in &contract.dependencies {
                self.store
                    .add_work_item_dependency(&item_id, &work_item_by_slice[dependency])?;
            }
        }

        self.run_vertical_plan(&proposal.id, target, &[], on_event)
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
            .run_vertical_plan(&plan_id, &target, &recovered_slice_ids, on_event)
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
        loop {
            let items = self.store.vertical_slice_items(plan_id)?;
            if items
                .iter()
                .all(|item| item.status == WorkStatus::Succeeded)
            {
                break;
            }
            if let Some(failed) = items.iter().find(|item| item.status == WorkStatus::Failed) {
                bail!("垂直切片 {} 执行失败；可从失败切片恢复", failed.id);
            }
            let frontier = self.store.vertical_slice_frontier(plan_id)?;
            if frontier.is_empty() {
                bail!("切片 DAG 没有可执行 frontier，但仍有未完成切片");
            }
            debug!(parallel_candidates = frontier.len(), "推进切片 frontier");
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
                                first_error = Some(error);
                            }
                        }
                    }
                }
                if let Some(error) = first_error {
                    return Err(anyhow::anyhow!(error));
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
                        return Err(error);
                    }
                }
            }
        }
        let answer = answers.join("\n");
        let work_item = last_work_item.context("切片计划没有实际执行记录")?;
        Ok((answer, work_item))
    }
}

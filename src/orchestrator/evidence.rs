//! 从真实工具结果生成工作单证据，并判断测试证据时效。

use sha2::{Digest, Sha256};

use super::*;

pub(super) fn start_work_item(
    store: &mut WorkStore,
    lane_id: &str,
    input: &str,
    target: Option<&ProposalTarget>,
) -> anyhow::Result<WorkItem> {
    let item = store.create_work_item(
        lane_id,
        "agent_turn",
        serde_json::json!({
            "input": input,
            "target_version": target.map(|target| target.version),
            "target_hash": target.map(|target| target.content_hash.as_str()),
        }),
    )?;
    let ready = store.transition_work_item(&item.id, item.version, WorkStatus::Ready)?;

    let claimed = store.claim_work_item(
        &ready.id,
        ready.version,
        "lane-executor",
        std::time::Duration::from_secs(300),
    )?;

    debug!(
        work_item_id = %claimed.id,
        lane_id,
        input_chars = input.chars().count(),
        attempt = claimed.attempt,
        "Lane 工作单已领取"
    );

    Ok(claimed)
}

/// 从已经完成的合法消息链中提取工具结果，避免采用模型自述作为证据。
pub(super) fn turn_evidence(
    lane_id: &str,
    messages: &[Message],
) -> anyhow::Result<Vec<NewEvidence>> {
    let mut tool_results = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let Some(calls) = &message.tool_calls else {
            continue;
        };
        for call in calls {
            let output = messages[index + 1..]
                .iter()
                .find(|candidate| {
                    candidate.role == "tool"
                        && candidate.tool_call_id.as_deref() == Some(call.id.as_str())
                })
                .and_then(|message| message.content.as_deref())
                .with_context(|| format!("工具调用缺少结果：{}", call.id))?;
            tool_results.push((call, output));
        }
    }

    let last_mutation = tool_results
        .iter()
        .rposition(|(call, output)| is_successful_source_mutation(call, output));
    let last_test = tool_results
        .iter()
        .rposition(|(call, _)| is_project_test(&call.function.name, &call.function.arguments));
    let mut records = Vec::new();
    for (index, (call, output)) in tool_results.into_iter().enumerate() {
        let digest = Sha256::digest(output.as_bytes());
        records.push(NewEvidence {
            kind: ordered_tool_evidence_kind(
                &call.function.name,
                &call.function.arguments,
                output,
                index,
                last_mutation,
                last_test,
            )
            .to_owned(),
            artifact_location: format!("lane://{lane_id}/tool/{}", call.id),
            content_hash: format!("sha256:{}", hex::encode(digest)),
            description: format!(
                "工具 {} 返回 {} 字节；参数：{}",
                call.function.name,
                output.len(),
                call.function.arguments
            ),
            payload_json: Some(tool_evidence_payload(call, output)?),
        });
    }

    Ok(records)
}

/// 测试证据由宿主根据真实命令和进程首行退出状态分类，模型文本不能伪造。
pub(super) fn tool_evidence_kind(tool_name: &str, arguments: &str, output: &str) -> &'static str {
    if !is_project_test(tool_name, arguments) {
        return "tool_result";
    }
    if tool_name == "run_runbook" {
        return serde_json::from_str::<crate::runbook::RunbookResult>(output)
            .ok()
            .filter(|result| {
                result.verification && result.status == crate::runbook::RunbookStatus::Succeeded
            })
            .map_or("test_failure", |_| "test_success");
    }
    if command_succeeded(output) {
        "test_success"
    } else {
        "test_failure"
    }
}

/// 只有最后一次源码修改后的最后一次测试，才具有当前验收效力。
fn ordered_tool_evidence_kind(
    tool_name: &str,
    arguments: &str,
    output: &str,
    index: usize,
    last_mutation: Option<usize>,
    last_test: Option<usize>,
) -> &'static str {
    let kind = tool_evidence_kind(tool_name, arguments, output);
    if !matches!(kind, "test_success" | "test_failure") {
        return kind;
    }
    let is_current =
        last_test == Some(index) && last_mutation.is_none_or(|mutation| index > mutation);
    if is_current { kind } else { "test_stale" }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
pub(super) struct EvidenceCommand {
    pub program: String,
    pub args: Vec<String>,
}

fn command_from_arguments(arguments: &str) -> Option<EvidenceCommand> {
    let arguments = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let program = arguments.get("program")?.as_str()?.to_owned();
    let args = arguments
        .get("args")?
        .as_array()?
        .iter()
        .map(|argument| argument.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    Some(EvidenceCommand { program, args })
}

fn is_project_test(tool_name: &str, arguments: &str) -> bool {
    if tool_name == "run_runbook" {
        return serde_json::from_str::<crate::runbook::Runbook>(arguments)
            .ok()
            .is_some_and(|book| book.verification());
    }
    if tool_name != "run_command" {
        return false;
    }
    command_from_arguments(arguments)
        .is_some_and(|command| crate::tool::is_project_test(&command.program, &command.args))
}

fn command_exit_code(output: &str) -> Option<i32> {
    output
        .lines()
        .next()?
        .strip_prefix("进程退出状态：")?
        .trim()
        .strip_prefix("exit status: ")?
        .parse()
        .ok()
}

fn command_succeeded(output: &str) -> bool {
    command_exit_code(output) == Some(0)
}

/// 展示文本与业务事实分开保存；命令、退出码和 Runbook 归属不再从描述反解。
fn tool_evidence_payload(call: &crate::model::ToolCall, output: &str) -> anyhow::Result<String> {
    let arguments = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
        .unwrap_or_else(|_| serde_json::Value::String(call.function.arguments.clone()));
    let mut payload = serde_json::json!({
        "schema_version": 1,
        "tool": call.function.name,
        "arguments": arguments,
    });
    match call.function.name.as_str() {
        "run_command" => {
            if let Some(command) = command_from_arguments(&call.function.arguments) {
                payload["command"] = serde_json::to_value(command)?;
            }
            payload["exit_code"] = serde_json::json!(command_exit_code(output));
        }
        "run_runbook" => {
            if let Ok(book) =
                serde_json::from_str::<crate::runbook::Runbook>(&call.function.arguments)
            {
                payload["runbook_id"] = serde_json::json!(book.id);
                if let Some(step) = book.steps.last() {
                    payload["command"] = serde_json::to_value(EvidenceCommand {
                        program: step.program.clone(),
                        args: step.args.clone(),
                    })?;
                }
            }
            if let Ok(result) = serde_json::from_str::<crate::runbook::RunbookResult>(output) {
                payload["run_id"] = serde_json::json!(result.run_id);
                payload["manifest_hash"] = serde_json::json!(result.manifest_hash);
                payload["exit_code"] =
                    serde_json::json!(result.steps.last().and_then(|step| step.exit_code));
            }
        }
        _ => {}
    }
    Ok(serde_json::to_string(&payload)?)
}

fn is_successful_source_mutation(call: &crate::model::ToolCall, output: &str) -> bool {
    if output.starts_with("工具执行失败：") || output.starts_with("内容未变化：") {
        return false;
    }
    match call.function.name.as_str() {
        "write_file" | "patch_file" => true,
        "run_command" => {
            if !command_succeeded(output) {
                return false;
            }
            serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                .ok()
                .is_some_and(|arguments| {
                    if arguments["program"] != "cargo" {
                        return false;
                    }
                    let empty = Vec::new();
                    let args = arguments["args"].as_array().unwrap_or(&empty);
                    match arguments["args"][0].as_str() {
                        Some("fmt") => !args.iter().any(|argument| argument == "--check"),
                        Some("clippy") => args.iter().any(|argument| argument == "--fix"),
                        _ => false,
                    }
                })
        }
        _ => false,
    }
}

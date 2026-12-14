//! 确定性的分层上下文编译：权威历史不变，模型只接收当前请求视图。

use std::collections::BTreeSet;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::model::{Message, ToolCall};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextCompileReport {
    pub original_chars: usize,
    pub compiled_chars: usize,
    pub retained_units: usize,
    pub dropped_units: usize,
    pub compacted_tool_results: usize,
    pub reclaimed_chars: usize,
    pub preserved_notes: usize,
}

#[derive(Clone, Debug)]
pub struct CompiledContext {
    pub messages: Vec<Message>,
    pub report: ContextCompileReport,
}

/// 构造一次模型请求使用的上下文，不修改完整历史。
///
/// 分层优先级为：开头系统规则、最新真实用户目标、最新工具组、近期对话。
/// 只有总预算超限时才压缩较旧的大工具结果；最新工具组始终保留完整输出。
pub fn compile_context(messages: &[Message], max_chars: usize) -> CompiledContext {
    compile_context_with_options(messages, max_chars, true)
}

/// 由 AgentLimits 显式控制是否压缩旧工具结果；默认入口保持开启。
pub fn compile_context_with_options(
    messages: &[Message],
    max_chars: usize,
    compact_tool_results: bool,
) -> CompiledContext {
    let system_end = messages
        .iter()
        .position(|message| message.role != "system")
        .unwrap_or(messages.len());
    let rules = &messages[..system_end];
    let mut units = group_messages(&messages[system_end..]);
    let original_chars = messages.iter().map(message_chars).sum::<usize>();
    let mut report = ContextCompileReport {
        original_chars,
        ..ContextCompileReport::default()
    };
    let latest_user = units.iter().rposition(|unit| {
        unit.iter()
            .any(|message| message.role == "user" && !is_runtime_observation(message))
    });

    if compact_tool_results && original_chars > max_chars {
        let latest_unit = units.len().checked_sub(1);
        for (index, unit) in units.iter_mut().enumerate() {
            if Some(index) == latest_unit || Some(index) == latest_user {
                continue;
            }
            compact_tool_unit(unit, &mut report);
        }
    }

    let mut selected = BTreeSet::new();
    let mut used_chars = rules.iter().map(message_chars).sum::<usize>();
    for (index, unit) in units.iter().enumerate().rev() {
        let unit_chars = unit.iter().map(message_chars).sum::<usize>();
        if used_chars.saturating_add(unit_chars) > max_chars {
            if selected.is_empty() {
                // 当前工具组和真实目标是软预算例外，不能为凑字符数破坏协议或任务。
                selected.insert(index);
            }
            break;
        }
        selected.insert(index);
        used_chars += unit_chars;
    }
    if let Some(index) = latest_user {
        selected.insert(index);
    }
    // 工具同行的短笔记是压缩后的高信号事实来源；最多 8 条、合计 2048 字符。
    let mut note_chars = 0_usize;
    for (index, unit) in units.iter().enumerate().rev() {
        if selected.contains(&index) || !is_high_signal_note(unit) {
            continue;
        }
        let chars = unit.first().map(message_chars).unwrap_or(0);
        if report.preserved_notes >= 8 || note_chars.saturating_add(chars) > 2_048 {
            continue;
        }
        selected.insert(index);
        report.preserved_notes += 1;
        note_chars += chars;
    }

    let mut result = rules.to_vec();
    result.extend(
        units
            .iter()
            .enumerate()
            .filter(|(index, _)| selected.contains(index))
            .flat_map(|(_, unit)| unit.clone()),
    );
    report.retained_units = selected.len();
    report.dropped_units = units.len().saturating_sub(selected.len());
    report.compiled_chars = result.iter().map(message_chars).sum::<usize>();
    CompiledContext {
        messages: result,
        report,
    }
}

/// 兼容现有调用方；需要压缩指标时使用 `compile_context`。
pub fn build_context(messages: &[Message], max_chars: usize) -> Vec<Message> {
    compile_context(messages, max_chars).messages
}

/// 工具同行的短 assistant 笔记用于保留已经核实的事实；长篇回答不属于此类。
fn is_high_signal_note(unit: &[Message]) -> bool {
    let Some(message) = unit.first() else {
        return false;
    };
    message.role == "assistant"
        && message
            .tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty())
        && message.content.as_deref().is_some_and(|content| {
            let length = content.trim().chars().count();
            (1..=320).contains(&length)
        })
}

/// 将 assistant 的工具请求与紧随其后的全部 tool 结果组成不可拆分的整体。
fn group_messages(messages: &[Message]) -> Vec<Vec<Message>> {
    let mut units = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        let starts_tool_group = message.role == "assistant"
            && message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty());
        if starts_tool_group {
            let mut unit = vec![message.clone()];
            index += 1;
            while index < messages.len() && messages[index].role == "tool" {
                unit.push(messages[index].clone());
                index += 1;
            }
            units.push(unit);
        } else {
            units.push(vec![message.clone()]);
            index += 1;
        }
    }
    units
}

fn compact_tool_unit(unit: &mut [Message], report: &mut ContextCompileReport) {
    let calls = unit
        .first()
        .and_then(|message| message.tool_calls.as_deref())
        .unwrap_or_default()
        .to_vec();
    for message in unit.iter_mut().filter(|message| message.role == "tool") {
        let Some(output) = message.content.as_deref() else {
            continue;
        };
        if output.chars().count() < 256 {
            continue;
        }
        let call = calls
            .iter()
            .find(|call| Some(call.id.as_str()) == message.tool_call_id.as_deref());
        let replacement = tool_reference(call, message.tool_call_id.as_deref(), output);
        let saved = output
            .chars()
            .count()
            .saturating_sub(replacement.chars().count());
        if saved == 0 {
            continue;
        }
        message.content = Some(replacement);
        report.compacted_tool_results += 1;
        report.reclaimed_chars = report.reclaimed_chars.saturating_add(saved);
    }
}

/// 旧结果引用包含可重读／重试定位与内容哈希，不把摘要伪装成原始输出。
fn tool_reference(call: Option<&ToolCall>, call_id: Option<&str>, output: &str) -> String {
    let arguments =
        call.and_then(|call| serde_json::from_str::<Value>(&call.function.arguments).ok());
    let tool = call.map_or("unknown", |call| call.function.name.as_str());
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(output.as_bytes())));
    let original_chars = output.chars().count();
    let identity = call_id.unwrap_or("unknown");
    let head = output.chars().take(192).collect::<String>();
    let tail = output
        .chars()
        .rev()
        .take(96)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<String>();
    let action = match tool {
        "read_file" => {
            let path = arguments
                .as_ref()
                .and_then(|value| value.get("path"))
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            format!("path={path}；需要原文时使用 read_file 重新读取该路径")
        }
        "list_dir" | "search_text" => {
            format!(
                "参数={}；需要明细时按原参数重新执行只读查询",
                arguments.unwrap_or(Value::Null)
            )
        }
        "run_command" => {
            format!(
                "参数={}；需要完整输出时重新执行原命令并遵守审批",
                arguments.unwrap_or(Value::Null)
            )
        }
        "run_runbook" => {
            let run_id = serde_json::from_str::<Value>(output)
                .ok()
                .and_then(|value| {
                    value
                        .get("run_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "unknown".to_owned());
            format!("run_id={run_id}；原始步骤状态与日志位置仍保存在 Lane 历史")
        }
        _ => "需要原文时从对应 Lane 的原始工具历史定位，不要把本引用当作执行结果".to_owned(),
    };
    format!(
        "[宿主压缩的旧工具结果] tool={tool}；call_id={identity}；原始字符数={original_chars}；{digest}；{action}\n\
         以下是原输出的首尾原文子集，可作为已观察事实使用；未显示部分不能猜测：\n\
         --- 开头原文 ---\n{head}\n--- 结尾原文 ---\n{tail}"
    )
}

fn is_runtime_observation(message: &Message) -> bool {
    message
        .content
        .as_deref()
        .is_some_and(|content| content.starts_with("宿主观察时间："))
}

/// 粗略估算消息字符量，不冒充精确 Token 计算。
pub(crate) fn message_chars(message: &Message) -> usize {
    let content_chars = message
        .content
        .as_deref()
        .map_or(0, |content| content.chars().count());
    let tool_chars = message
        .tool_calls
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|call| {
            call.function.name.chars().count()
                + call.function.arguments.chars().count()
                + call.id.chars().count()
        })
        .sum::<usize>();
    message.role.chars().count()
        + content_chars
        + tool_chars
        + message
            .tool_call_id
            .as_deref()
            .map_or(0, |id| id.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FunctionCall, ToolCall};

    fn tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            function: FunctionCall {
                name: name.to_owned(),
                arguments: arguments.to_owned(),
            },
        }
    }

    fn tool_unit(id: &str, path: &str, output: String) -> Vec<Message> {
        vec![
            Message {
                role: "assistant".to_owned(),
                content: None,
                tool_calls: Some(vec![tool_call(
                    id,
                    "read_file",
                    &serde_json::json!({"path": path}).to_string(),
                )]),
                tool_call_id: None,
            },
            Message::tool_result(id.to_owned(), output),
        ]
    }

    #[test]
    fn keeps_system_and_latest_message() {
        let messages = vec![
            Message::text("system", "保留系统规则"),
            Message::text("user", "旧消息".repeat(2_000)),
            Message::text("user", "当前问题"),
        ];
        let context = build_context(&messages, 100);
        assert_eq!(context.len(), 2);
        assert_eq!(context[0].role, "system");
        assert_eq!(context[1].content.as_deref(), Some("当前问题"));
    }

    #[test]
    fn small_history_is_not_rewritten() {
        let messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "目标"),
        ];
        let compiled = compile_context(&messages, 1_000);
        assert_eq!(
            serde_json::to_vec(&compiled.messages).unwrap(),
            serde_json::to_vec(&messages).unwrap()
        );
        assert_eq!(compiled.report.compacted_tool_results, 0);
        assert_eq!(compiled.report.reclaimed_chars, 0);
    }

    #[test]
    fn all_leading_system_rules_are_preserved() {
        let messages = vec![
            Message::text("system", "角色规则"),
            Message::text("system", "工程约束".repeat(100)),
            Message::text("user", "当前目标"),
        ];
        let context = build_context(&messages, 50);
        assert_eq!(context.len(), 3);
        assert_eq!(context[0].content.as_deref(), Some("角色规则"));
        assert!(context[1].content.as_deref().unwrap().contains("工程约束"));
        assert_eq!(context[2].content.as_deref(), Some("当前目标"));
    }

    #[test]
    fn tool_call_and_result_are_kept_together() {
        let messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "旧消息".repeat(2_000)),
            Message {
                role: "assistant".to_owned(),
                content: None,
                tool_calls: Some(vec![tool_call(
                    "call_1",
                    "read_file",
                    r#"{"path":"Cargo.toml"}"#,
                )]),
                tool_call_id: None,
            },
            Message::tool_result("call_1".to_owned(), "文件内容".to_owned()),
        ];
        let context = build_context(&messages, 500);
        let roles = context
            .iter()
            .map(|message| message.role.as_str())
            .collect::<Vec<_>>();
        assert_eq!(roles, vec!["system", "user", "assistant", "tool"]);
        assert!(context[2].tool_calls.is_some());
        assert_eq!(context[3].tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn latest_tool_group_never_removes_every_user_message() {
        let messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "当前工程目标"),
            Message {
                role: "assistant".to_owned(),
                content: None,
                tool_calls: Some(vec![tool_call(
                    "call_latest",
                    "read_file",
                    r#"{"path":"large.txt"}"#,
                )]),
                tool_call_id: None,
            },
            Message::tool_result("call_latest".to_owned(), "大结果".repeat(2_000)),
        ];
        let compiled = compile_context(&messages, 100);
        let roles = compiled
            .messages
            .iter()
            .map(|message| message.role.as_str())
            .collect::<Vec<_>>();
        assert_eq!(roles, vec!["system", "user", "assistant", "tool"]);
        assert_eq!(
            compiled.messages[1].content.as_deref(),
            Some("当前工程目标")
        );
        assert_eq!(
            compiled.messages[3].content.as_deref(),
            messages[3].content.as_deref(),
            "最新工具结果必须保持完整"
        );
    }

    #[test]
    fn old_file_results_become_hashed_retrievable_references() {
        let mut messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "依次读取旧报告并回答当前问题"),
        ];
        for index in 0..4 {
            let output = if index == 3 {
                "最新短结果".to_owned()
            } else {
                format!("报告 {index} 的唯一标记 MARKER-{index}。") + &"大段旧输出".repeat(600)
            };
            messages.extend(tool_unit(
                &format!("call_{index}"),
                &format!("reports/{index}.md"),
                output,
            ));
        }
        let original = serde_json::to_vec(&messages).unwrap();
        let compiled = compile_context(&messages, 1_200);
        assert_eq!(serde_json::to_vec(&messages).unwrap(), original);
        assert!(compiled.report.compacted_tool_results >= 2);
        assert!(compiled.report.reclaimed_chars > 1_000);
        assert!(compiled.report.compiled_chars < compiled.report.original_chars);

        let references = compiled
            .messages
            .iter()
            .filter(|message| {
                message
                    .content
                    .as_deref()
                    .is_some_and(|content| content.contains("宿主压缩的旧工具结果"))
            })
            .collect::<Vec<_>>();
        assert!(!references.is_empty());
        assert!(references.iter().any(|message| {
            let content = message.content.as_deref().unwrap();
            content.contains("reports/")
                && content.contains("sha256:")
                && content.contains("read_file")
        }));
        assert!(references.iter().any(|message| {
            let content = message.content.as_deref().unwrap();
            content.contains("唯一标记") && content.contains("开头原文")
        }));
        assert_eq!(
            compiled.messages.last().unwrap().content.as_deref(),
            messages.last().unwrap().content.as_deref(),
            "最后一个工具结果不压缩"
        );

        for message in compiled
            .messages
            .iter()
            .filter(|message| message.role == "tool")
        {
            let id = message.tool_call_id.as_deref().unwrap();
            assert!(compiled.messages.iter().any(|candidate| {
                candidate
                    .tool_calls
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .any(|call| call.id == id)
            }));
        }
    }

    #[test]
    fn run_command_reference_preserves_command_and_hash() {
        let output = "进程退出状态：exit status: 0\n".to_owned() + &"旧测试日志".repeat(500);
        let messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "诊断旧测试"),
            Message {
                role: "assistant".to_owned(),
                content: None,
                tool_calls: Some(vec![tool_call(
                    "command-1",
                    "run_command",
                    r#"{"program":"cargo","args":["test"]}"#,
                )]),
                tool_call_id: None,
            },
            Message::tool_result("command-1".to_owned(), output),
            Message::text("assistant", "继续分析"),
            Message::text("user", "当前问题"),
        ];
        let compiled = compile_context(&messages, 800);
        let reference = compiled
            .messages
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("command-1"))
            .and_then(|message| message.content.as_deref())
            .expect("旧命令引用");
        assert!(reference.contains("cargo"));
        assert!(reference.contains("sha256:"));
        assert!(reference.contains("重新执行"));
    }

    #[test]
    fn short_verified_notes_survive_old_tool_compaction() {
        let mut messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "汇总已核实的四个标记"),
        ];
        for index in 0..4 {
            let mut unit = tool_unit(
                &format!("note-call-{index}"),
                &format!("notes/{index}.txt"),
                "旧输出".repeat(400),
            );
            unit[0].content = Some(format!("已核实 NOTE-{index}"));
            messages.extend(unit);
        }
        messages.push(Message::text("assistant", "现在汇总"));
        let compiled = compile_context(&messages, 100);
        for index in 0..4 {
            assert!(compiled.messages.iter().any(|message| {
                message.content.as_deref() == Some(&format!("已核实 NOTE-{index}"))
            }));
        }
        assert_eq!(compiled.report.preserved_notes, 4);
        assert_eq!(compiled.report.compacted_tool_results, 4);
        assert!(compiled.messages.iter().any(|message| {
            message
                .content
                .as_deref()
                .is_some_and(|content| content.contains("宿主压缩的旧工具结果"))
        }));
    }

    #[test]
    fn preserved_notes_have_a_global_bound() {
        let mut messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "汇总标记"),
        ];
        for index in 0..16 {
            let mut unit = tool_unit(
                &format!("bounded-call-{index}"),
                &format!("notes/{index}.txt"),
                "旧输出".repeat(400),
            );
            unit[0].content = Some(format!("已核实 {index}"));
            messages.extend(unit);
        }
        let compiled = compile_context(&messages, 100);
        assert!(compiled.report.preserved_notes <= 8);
        let note_chars = compiled
            .messages
            .iter()
            .filter(|message| {
                message.role == "assistant"
                    && message
                        .content
                        .as_deref()
                        .is_some_and(|content| content.starts_with("已核实 "))
            })
            .map(message_chars)
            .sum::<usize>();
        assert!(note_chars <= 2_048);
    }

    #[test]
    fn compaction_can_be_explicitly_disabled() {
        let mut messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "读取后回答"),
        ];
        messages.extend(tool_unit(
            "no-compaction",
            "notes/0.txt",
            "旧内容".repeat(500),
        ));
        messages.push(Message::text("assistant", "完成"));
        let original = serde_json::to_vec(&messages).unwrap();
        let compiled = compile_context_with_options(&messages, 100, false);
        assert_eq!(compiled.report.compacted_tool_results, 0);
        assert_eq!(compiled.report.reclaimed_chars, 0);
        assert!(!compiled.messages.iter().any(|message| {
            message
                .content
                .as_deref()
                .is_some_and(|content| content.contains("宿主压缩的旧工具结果"))
        }));
        assert_eq!(serde_json::to_vec(&messages).unwrap(), original);
        assert_eq!(
            compiled.messages.last().unwrap().content.as_deref(),
            Some("完成")
        );
    }
}

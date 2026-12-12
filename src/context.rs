use std::collections::BTreeSet;

use crate::model::Message;

/// 构造一次模型请求使用的上下文。
///
/// messages[0] 按当前程序约定是系统消息，始终保留。
/// 完整历史不被修改，返回值只是本次请求使用的克隆视图。
pub fn build_context(messages: &[Message], max_chars: usize) -> Vec<Message> {
    let Some((system, rest)) = messages.split_first() else {
        return Vec::new();
    };

    let units = group_messages(rest);
    let latest_user = units
        .iter()
        .rposition(|unit| unit.iter().any(|message| message.role == "user"));

    let mut selected = BTreeSet::new();
    let mut used_chars = message_chars(system);

    // 从最新内容向旧内容选择，优先保留当前任务附近的信息。
    for (index, unit) in units.iter().enumerate().rev() {
        let unit_chars = unit.iter().map(message_chars).sum::<usize>();

        let exceeds_budget = used_chars.saturating_add(unit_chars) > max_chars;

        if exceeds_budget {
            if selected.is_empty() {
                // 最新一组消息即使超出预算也保留，
                // 否则可能把用户当前问题完全删掉。
                // 这表示预算是软限制，而不是硬性 token 保证。
                selected.insert(index);
            }
            break;
        }

        selected.insert(index);
        used_chars += unit_chars;
    }
    if let Some(index) = latest_user {
        // 工具循环中最新消息可能只有 assistant/tool；任何请求仍必须包含真实用户目标。
        selected.insert(index);
    }

    let mut result = vec![system.clone()];
    result.extend(
        units
            .into_iter()
            .enumerate()
            .filter(|(index, _)| selected.contains(index))
            .flat_map(|(_, unit)| unit),
    );

    result
}

/// 将 assistant 的工具请求与紧随其后的 tool 结果组成一个整体。
///
/// 如果只留下 tool 消息、删掉 assistant.tool_calls，
/// 模型服务就会收到无法对应的孤立工具结果。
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

            // 一次 assistant 响应可能包含多个工具调用，
            // 因此把所有紧随其后的 tool 消息都纳入同一组。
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

/// 粗略估算消息占用的上下文字符量。
///
/// 这里不是 tokenizer，不用于精确计算 token；
/// 只用于防止历史无限制增长。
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
    fn tool_call_and_result_are_kept_together() {
        let call = ToolCall {
            id: "call_1".to_owned(),
            function: FunctionCall {
                name: "read_file".to_owned(),
                arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
            },
        };

        let messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "旧消息".repeat(2_000)),
            Message {
                role: "assistant".to_owned(),
                content: None,
                tool_calls: Some(vec![call]),
                tool_call_id: None,
            },
            Message::tool_result("call_1".to_owned(), "文件内容".to_owned()),
        ];

        let context = build_context(&messages, 500);

        let roles: Vec<&str> = context
            .iter()
            .map(|message| message.role.as_str())
            .collect();

        assert_eq!(roles, vec!["system", "user", "assistant", "tool"]);
        assert!(context[2].tool_calls.is_some());
        assert_eq!(context[3].tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn latest_tool_group_never_removes_every_user_message() {
        let call = ToolCall {
            id: "call_latest".to_owned(),
            function: FunctionCall {
                name: "read_file".to_owned(),
                arguments: r#"{"path":"large.txt"}"#.to_owned(),
            },
        };
        let messages = vec![
            Message::text("system", "系统规则"),
            Message::text("user", "当前工程目标"),
            Message {
                role: "assistant".to_owned(),
                content: None,
                tool_calls: Some(vec![call]),
                tool_call_id: None,
            },
            Message::tool_result("call_latest".to_owned(), "大结果".repeat(2_000)),
        ];

        let context = build_context(&messages, 100);
        let roles: Vec<&str> = context
            .iter()
            .map(|message| message.role.as_str())
            .collect();
        assert_eq!(roles, vec!["system", "user", "assistant", "tool"]);
        assert!(context[1].content.as_deref() == Some("当前工程目标"));
        assert_eq!(context[3].tool_call_id.as_deref(), Some("call_latest"));
    }
}

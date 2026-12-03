# Agent 提案与多 Lane 体验场景

这个场景用一个隔离的小 Rust 项目体验以下行为：

- 普通交流直接回答。
- 执行任务前先形成提案。
- 拒绝不会派活。
- 确认后才创建 Lane、修改文件并运行测试。
- 跳话题不会被当成确认。
- 后续可以恢复旧 Lane。
- Session 与 Lane、WorkItem、Evidence 分别持久化。

不会修改 `src/` 下的正式 Agent 源码。

## 1. 准备

在项目根目录运行：

```bash
cargo run
```

另开一个终端可查看文件日志：

```bash
tail -f .agent/logs/agent.log.$(date +%F)
```

输入 `/new` 创建一个全新的体验 Session。日志会打印 Session ID 和对应工作库路径。

体验项目故意把加法写成了减法：

```rust
pub fn add(left: i64, right: i64) -> i64 {
    left - right
}
```

可以先用下面的命令确认测试确实失败：

```bash
cargo test --manifest-path experience/calculator/Cargo.toml
```

## 2. 普通交流

输入：

```text
你好，用两句话介绍一下你自己。
```

预期：直接回答，不创建任务 Lane，也不要求确认。

## 3. 第一次提案与拒绝

输入：

```text
我想修复 experience/calculator/src/lib.rs 里的 add 函数，你有什么建议？
```

预期：Agent 形成目标并提出推进建议，要求确认，而不是立即修改文件。

接着输入：

```text
先不做。
```

预期：提案被取消，不创建 Lane，不运行测试，文件仍保持 `left - right`。

## 4. 确认后执行完整修复

重新输入：

```text
再讨论一下这个修复。这次我确认后再改。
```

等 Agent 给出新提案后输入：

```text
确认
```

此时才开始真正执行。根据提示完成审批：

- 如果展示文件 diff，输入 `yes` 批准补丁。
- 如果请求运行 `cargo test --manifest-path experience/calculator/Cargo.toml`，输入 `yes`。

预期流程：

```text
自动路由
→ 创建 Lane 和 WorkItem
→ 搜索、读取文件
→ 展示补丁 diff
→ 用户批准
→ 运行测试
→ 主 Agent 根据 Evidence 验收
```

最终应看到 `left + right`，测试为 `1 passed; 0 failed`。

可以独立复核：

```bash
cargo test --manifest-path experience/calculator/Cargo.toml
```

## 5. 新提案中跳开话题

输入：

```text
再给 add 补一个溢出测试，你觉得有必要吗？
```

如果 Agent 给出执行提案，不要回复“确认”，而是输入：

```text
等等，先聊聊 Rust 的所有权，别的问题。
```

预期：当前话题转为普通讨论，之前的提案失效或暂停，不创建新的执行工作，不修改文件。

## 6. 恢复旧任务

输入：

```text
回到刚才 add 那个问题，再补一个溢出测试。
```

预期：主 Agent 尝试恢复之前的 add Lane，并给出继续历史任务的提案。确认后按需审批。

如果模型把意图判断错了，这正是需要记录的路由问题，可以保留文件日志用于分析，而不是反复重试直到“碰巧正确”。

## 7. 查看持久化结果

### 查看主对话

输入：

```text
/history
```

这里主要显示用户输入与主 Agent 的最终回答，不是 Lane 的全部工具消息。

### 查看工作数据库（可选）

如果本机有 `sqlite3`，将 `<session-id>` 换成 `/new` 输出的 ID：

```bash
sqlite3 .agent/<session-id>/work.db 'select id, objective, status from lanes;'
sqlite3 .agent/<session-id>/work.db 'select kind, status, attempt from work_items;'
sqlite3 .agent/<session-id>/work.db 'select kind, artifact_location, content_hash from evidence;'
sqlite3 .agent/<session-id>/work.db 'select topic, status, summary from discussions;'
```

重点观察：

- 拒绝的提案不应产生 Lane 或 WorkItem。
- 确认执行后才有 Lane 和工具证据。
- WorkItem 应进入 `succeeded` 或 `failed`，而不是由模型口头声称完成。
- Evidence 应有工具类型、逻辑位置和 SHA-256 哈希。

## 8. 重置体验项目

恢复故意写错的版本：

```bash
git checkout -- experience/calculator/src/lib.rs
```

然后可重新开始。嵌套项目的 `target/` 和 `Cargo.lock` 已被 Git 忽略。

## 体验时重点判断

不要只看最终回答是否“听起来正确”，重点看：

1. 未确认前是否真的没有副作用。
2. 拒绝和跳话题是否真的不会派活。
3. 修改是否先展示 diff 并获得批准。
4. 测试是否真实执行，而不是模型声称执行。
5. 恢复旧任务时是否选中了正确 Lane。
6. 日志能否解释每次状态变化。

# Genome 工程守则

本文件面向所有修改本项目的智能体。它只规定高优先级工程约束；设计细节以 `docs/` 为准。修改代码前，先阅读本文件和相关专题文档，不要凭对话记忆代替项目事实。

## 1. 不可破坏的架构不变量

- **主 Agent 负责控制，Lane 负责执行。** 路由、讨论、规划和验收不能虚构工具执行或文件结果。
- **WorkStore 是任务事实来源。** 工作单、DAG、attempt、version、租约和 Evidence 不得只存在 Session 对话或模型记忆中。
- **垂直切片必须交付端到端价值。** 不得把只完成数据库、实现或测试等水平层当成完整功能。
- **宿主是权限与证据的裁决者。** 模型自述不等于文件修改、命令执行、测试通过或验收完成。
- **失败必须恢复原 Lane 和原 DAG。** 不得借“继续”重新创建任务、重跑成功切片或丢失尝试历史。
- **能力按 Lane 隔离。** 不得绕过角色、Skill、MCP、文件根目录、命令白名单和审批边界；后台与前台必须遵守同一配置。
- **服务复用同一执行核心。** 不得用空壳健康检查代替真实服务；审批不得默认通过，更新必须备份并由新二进制验收，失败恢复用户配置和工作数据。

## 2. 证据与验收纪律

- 真实工具结果必须先持久化，再用于验收。
- 测试证据必须属于当前工作单，不得复用同一 Lane 的历史工作单结果。
- 有效成功测试必须发生在最后一次源码修改之后，并且是该修改后的最后一次测试。
- 先测后改的结果过期；先成功后失败时，最后一次失败优先。
- 当前结构化测试成功证据支持 `cargo test`、`go test ./...`、`npm test` / `npm run test`（含 unit/integration 脚本）以及 `python -m pytest` / `pytest`，不得据此宣称其他测试生态已有同等门禁。
- 主 Agent 复核不可用时，必须明确标记“未经二次验收”，不得隐藏降级。
- 自动修复必须有界；不得无限重试或靠重复说明掩盖失败。

## 3. 配置与密钥

- 配置只能按 `config.base.toml → config.advance.toml → config.extends.toml` 固定三层加载，不得新增并行入口或递归继承。
- base 和 advance 入库，不得写入真实密钥、本地绝对路径或私人敏感信息；base 可以包含非秘密的默认模型端点、模型名和限额。
- `config.extends.toml` 仅用于本地扩展和密钥，不得提交。
- 自定义 Lane `prompt` 只替换角色开场；目标、Skill、项目模型和证据约束必须由宿主继续注入。
- 不得把文档中的示例能力写成已实现能力，新增字段必须同步解析、校验、装配和测试。

## 4. 修改实现时

- 先读取相关模块和专题文档，再做最小、可验证的变更。
- 提示词位于 `src/role/`；主流程位于 `src/orchestrator/main_agent.rs`；Lane 执行、切片 DAG 和证据算法分别位于 `src/orchestrator/lane_execution.rs`、`slice_execution.rs`、`evidence.rs`，不要把这些职责重新合并成巨型模块。
- 新增工具必须定义输入输出边界、项目根目录、超时、取消、审批和失败行为。
- 修改证据或恢复逻辑时，必须覆盖串行、并行、启动恢复、历史隔离和时序反例。
- 不修改与本任务无关的文件，不通过放宽测试、删除断言或接受降级文本来制造通过。
- 真实模型测试需要显式运行并会产生 API 调用；默认忽略不得宣称为已验证。

## 5. 每次提交的质量门禁

按实际变更运行：

```bash
cargo fmt
cargo test -- --test-threads=4
cargo clippy --all-targets -- -D warnings
cargo test --test documentation
python3 scripts/check_release.py
git diff --check
```

角色提示词变化必须更新快照；真实执行链路变化还应进行真实模型复验。测试数量以本次实际输出为准。

## 6. 每个提交必须同步文档

- 配置、Lane、Skill、MCP：更新 `docs/configuration.md` 和相关架构说明。
- 主 Agent、模块边界、并发：更新 `docs/architecture.md`。
- 提案、切片、恢复、Evidence：更新 `docs/execution-and-evidence.md` 和 `docs/decisions.md`。
- 工具、测试、开发流程：更新 `docs/development.md`。
- 项目入口或快速开始：更新 `README.md`。
- 本守则变化：同步 `docs/maintenance.md`，保持一页式，不复制整套设计文档。

提交前检查实现、测试、快照和文档是否在同一变更中。详细规则见[文档维护规则](docs/maintenance.md)。

# 执行、恢复与证据

## 1. 提案先于执行

主 Agent 先判断输入是普通回答、继续已有目标还是新目标。需要行动时创建讨论和提案，而不是立即执行。讨论笔记保存原始输入、补充讨论、分析和执行摘要；提案目标包含版本及内容哈希。

只有明确确认才能执行。确认超时、跳话题或含义不清都不会触发工具。

路由和确认意图首次返回无效 JSON 时，各自最多进行一次修复。修复请求保留原输出并反馈真实解析错误，只要求返回紧凑 JSON；第二次仍无效就明确失败。确认修复额外要求无法确定时返回 `unclear`，不得把协议错误、空响应或连续无效输出默认解释为 `confirm`。这两类修复与切片执行修复分别计数，不共享或重置执行预算。

## 2. 垂直切片合同

```json
{
  "id": "slice-1",
  "title": "可独立交付的行为",
  "value": "用户价值",
  "execution_input": "具体执行内容",
  "acceptance_criteria": ["可核验条件的自然语言说明"],
  "acceptance": [
    {"type": "test", "program": "python3", "args": ["-m", "pytest", "-q"]},
    {"type": "artifact", "path": "output.mp4", "min_bytes": 1000},
    {"type": "media", "path": "output.mp4", "width": 1080, "height": 1920, "min_duration_ms": 25000, "max_duration_ms": 35000, "require_audio": true}
  ],
  "test_seam": "项目现有测试接缝",
  "dependencies": [],
  "inputs": ["selection-report"],
  "outputs": ["output.mp4"],
  "exclusive_resources": ["workspace"],
  "retry": {"max_attempts_per_dispatch": 2},
  "failure_policy": "fail_fast",
  "lane_type": "default"
}
```

切片必须形成端到端价值，不能只完成某个技术层。小任务通常只有一个切片，复杂任务先形成最薄但完整的闭环，再扩展。自然语言说明继续保留；`inputs`、`outputs`、独占资源、结构化验收、重试和失败策略由宿主解析。

显式依赖使用切片 ID；`inputs` 匹配其他切片 `outputs` 时自动补产物依赖，共享 `exclusive_resources` 按规划顺序串行化。重复产物、未知依赖、自依赖和环在派单前拒绝。DAG 在单个 WorkStore 事务中创建，存储层再次拒绝跨计划依赖和环。frontier 只包含依赖已经全部成功的待执行切片。

`execution_budget` 是独立于自然语言 `budget` 的数值合同，默认最多 16 片、并行 4 片、单切片跨恢复领取 4 次、全 DAG 领取 32 次、累计 7200 秒、恢复 8 次、相同错误连续 2 次。硬上限分别为 64 片、并行 16、单切片 16 次、总领取 256 次、累计 86400 秒、恢复 32 次、相同错误 8 次。预算计量真实领取和恢复，不把未执行的 `retry` 说明当作事实；全局 Token 预算目前未实现，模型调用仍受现有 Agent 步骤、工具和请求超时限制。

## 3. 工作单状态

```text
pending → ready → running → succeeded
   │        │         ├──────→ failed
   │        │         ├──────→ needs_intervention
   │        │         └──────→ cancelled
   │        └────────→ blocked
   └───────────────→ blocked

failed 在显式恢复时 → ready；blocked 随原 DAG 恢复 → pending
```

`pending` 可以表示等待依赖；`blocked` 只表示上游失败或需要人工处理，并持久化 `blocked_reason`。普通失败仍可恢复；达到领取、耗时、恢复或相同错误预算后，切片转为 `needs_intervention`，不再自动重开。失败切片的所有递归下游标记 `blocked`，独立成功结果保留。`failure_policy = "continue_independent"` 只允许独立分支先执行完毕，失败分支及下游不会被伪装为成功。

人工排除根因后，必须显式执行 `genome resolve-intervention <lane_id> <处理说明>`。宿主把切片恢复为可恢复的 `failed`，保留原阻塞原因和处理说明，并重置错误指纹；累计耗时、恢复次数和真实 attempt 不清零，也不会借此命令直接启动任务。随后仍按原 DAG 确认恢复。

实现中还承担以下不变量：

- `version` 防止过期提交覆盖新状态；
- `attempt` 在真实领取时递增，不能靠重试说明伪造；
- Running 工作单关联执行租约；
- 成功提交消息、证据、Skill 和终态在同一事务中完成；
- 失败的执行保留现场，不留下无应答的工具调用；
- 旧工作库打开时非破坏性增加 `blocked_reason`，运行预算保存在 `plan_runtime`，包括预算 JSON、累计耗时、恢复次数和错误指纹。

## 4. 有界自动修复

切片初次执行失败或验收缺少证据时，诊断反馈会交回同一 Lane，按 `retry.max_attempts_per_dispatch` 有界修复，默认每轮最多两次、上限四次。跨恢复继续受 DAG 数值预算约束；相同错误指纹连续达到阈值后进入 `needs_intervention`，不会因再次“继续”而重置修复循环。

自动修复不是重新开任务。模型被要求诊断根因、最小修改并重新验证；模型仅声称修复或测试通过不算成功。

## 5. 原 DAG 恢复

失败或进程中断后，恢复流程通过切片输入中的 `plan_id` 找回原计划：

1. 检查是否仍有 Running 或 `needs_intervention` 切片，避免并发恢复或绕过人工处理；
2. 原子重开失败或取消的切片，并把旧 `blocked` 下游恢复为 `pending`；
3. 保留 Lane、工作单 ID、依赖、消息和 attempt；
4. 已成功切片不重跑；
5. 从失败切片继续，并推进后续依赖；
6. 启动时把原提案重新打开为 `ContinueLane`，不重新规划整套 DAG；
7. 恢复次数、累计耗时、单切片及总领取预算继续生效。

并行只发生在同一 frontier 的固定窗口内，窗口大小不超过 `max_parallel`。并行批次部分成功时，只恢复失败分支。最终结果会合并此前成功切片的交付摘要。

## 6. Evidence 类型

工具结果由宿主提取并关联到具体 `work_item_id`，同时记录内容哈希和定位信息。

| 类型 | 含义 |
|---|---|
| `tool_result` | 普通工具结果 |
| `test_success` | 当前有效的真实测试成功证据 |
| `test_failure` | 最后一次相关测试失败或没有成功状态 |
| `test_stale` | 被后续源码修改或后续测试取代的过期结果 |
| `acceptance_success` | 宿主结构化验收通过 |
| `acceptance_failure` | 宿主结构化验收失败 |

模型文本不能自行创建这些类型。结构化 `test` 必须匹配当前工作单的真实成功测试；证据表使用独立可空 `payload_json` 保存 schema 版本、工具、结构化 `command.program` / `command.args`、真实 `exit_code` 和 Runbook 归属，验收只读取该载荷并同时要求成功类型与退出码 0。`description` 仅用于展示，不参与业务判断；旧库迁移保留原记录但载荷为 NULL，不会从展示文本反填事实或通过验收。JSON 空白、缩进和字段顺序不影响结构化值比较，不同命令或参数仍被拒绝。`artifact` 核验工作区内文件、大小和内容哈希；`media` 通过最长 10 秒的 `ffprobe` 核验尺寸、时长和音轨。验收产物禁止绝对路径、`..` 和 symlink 逃逸。

## 7. 测试证据时效

有效 `test_success` 必须同时满足：

1. 属于当前工作单，不能来自 Lane 的历史工作单；
2. 是真实的 `cargo test`、`go test ./...`、`npm test` / `npm run test`（含 `test:unit`、`test:integration`）或 `python -m pytest` / `pytest` 调用；
3. 工具结果首行退出状态为 `exit status: 0`；
4. 发生在最后一次成功源码修改之后；
5. 是该修改后的最后一次测试。

`write_file`、`patch_file`、实际修改源码的 `cargo fmt` 和 `cargo clippy --fix` 会使此前测试过期。先成功后失败时，最后一次失败优先。输出后文出现伪造的 `exit status: 0` 不会改变首行真实状态。切片执行提示和验收失败反馈都会明确要求：在当前工作单中按完全一致的 `program/args` 成功执行，并将其保持为最后一次项目测试；恢复或补充读取后仍需重跑。该说明不放宽命令匹配、历史隔离或时效规则。

当前门禁识别 `cargo test`、`go test ./...`、npm 的 `test` / `test:unit` / `test:integration` 脚本和 pytest。其他语言或自定义测试命令需要扩展同样的结构化证据规则。

## 8. 主 Agent 复核

Worker 使用工具后，主 Agent 根据用户目标、Worker 回答、工作单、Evidence 和真实工具输出复核。它应指出路径不一致、证据缺口和未经验证的声明，不能补写结果。

如果复核模型调用失败，系统保留原始 Worker 结果，但明确附加“未经二次验收”，不会把降级结果伪装成完成复核。

## 9. 后台执行与客户端断开

确认提案后，宿主先把提案置为 `accepted`，验证后台工作库可打开，再启动独立后台线程；返回给用户的语义是“已受理”，不是已经完成 Lane 或工作单创建。Socket 写回失败只表示客户端断开，不得取消主请求或后台执行。

`genomed` 统一消费后台完成事件，把成功和失败写回发起任务的 Session。所有入口都在 Orchestrator 边界的 `ExecutionScope` 中收集事件并只提交一次 ExecutionReport；前台、daemon、后台和库调用不再各自保存报告。后台 dispatch 使用提案 ID 作为 execution ID，前台确认请求与后台执行是两份独立报告，不能重复记录子请求。

服务重启或 Session 激活时，已接受但尚未形成 Lane 的提案会重新打开为待确认提案，恢复原提案 ID，不自动重放工具，也不另起任务。服务状态同时暴露 `background_active` 和 `background_stage`，用于区分“进程健康”“后台仍在执行”和最近执行阶段。

## 10. 结构化规划的事实边界

新垂直切片任务在确认前生成 `TaskPlan`，不是把 objective 固定复述给用户。规划包含事实、未决问题、能力缺口、备选方案、选定路径、切片、风险和有界预算。事实只能来自真实项目文件、工具输出或宿主能力清单；缺失能力必须显式列出，不能为了完整外观补写。

规划原始 JSON 是 `AssistantAnalysis` 类型的 Discussion 笔记，参与 ProposalTarget 的版本与内容哈希。执行使用最新确认笔记中的切片，避免重复规划；无效或截断的规划 JSON 最多进行一次紧凑修复，修复后仍无效则明确失败，不静默退化为单切片。只有旧提案缺少该笔记时才使用兼容的一次性规划器。

规划只允许 `read_file`、`list_dir`、`search_text` 和 `probe_capability`。后者只查询 PATH，不启动程序。写工具、命令执行和未知副作用的 MCP 均不进入规划权限边界。

## 11. Runbook 执行与恢复

多步骤工程任务使用结构化 Runbook，一次审批后顺序执行，不让模型逐步陪跑。每个步骤都有明确 argv、资源预算、声明产物、网络和环境白名单；进程在 macOS Seatbelt 中运行，默认拒绝文件和网络访问，只有清单允许的范围被放开。工作区祖先目录只允许读取元数据，允许 pytest 完成父目录检查但不允许读取祖先目录中的 `conftest.py` 或其他文件内容；解释器原始链接与真实路径的祖先目录也只补充元数据权限，以兼容 `realpath`，文件读取范围不变。日志保存在工作区 `.genome/runbooks/<run_id>/`，敏感环境变量在审批和日志中脱敏，工具结果只包含结构化状态、退出码、耗时和日志路径。

`runbook_runs` 保存清单哈希与终态，`runbook_steps` 保存步骤状态、attempt、退出码、耗时和日志。相同 ID 恢复时跳过 `succeeded` 步骤，只执行失败或未完成步骤；清单发生变化必须使用新 ID，避免误用旧产物。Runbook 最后一步是项目测试时，只有整体成功才产生 `test_success`，失败步骤或部分完成不能作为测试 Evidence。

## 12. 上下文编译与请求测量

`ContextCompiler` 按系统规则、真实目标、近期对话和工具组构造请求视图。预算内消息逐字保持；超预算时仅压缩较旧的大工具结果，并保留首尾原文摘录、路径、命令、调用 ID、内容哈希和可重读说明。最新工具结果不压缩，原始历史持久化不变。`max_context_chars` 是模型与根级配置均可覆盖的软字符预算，默认 24000，必须大于零；`AgentLimits::from_config` 将其接入每个 Lane 步骤，配置向导会保留并允许编辑。

## 13. 请求效率账本与前缀稳定性

`model_request_ledger` 按执行报告和请求序号记录角色、阶段、模型、逻辑 profile、重试、失败分类、Token、缓存明细、上下文字符量与前缀指纹。profile 与真实模型名分开，同模型不同路由仍可比较成本；旧库迁移为显式 `default`。主 Agent、Lane、后台执行和失败请求共用 ExecutionReport 汇总链路；`ExecutionScope` 位于 Orchestrator 逻辑执行边界，daemon 的 Prompt 与流式 Prompt 都在响应返回前完成提交，后台 dispatch 在自身完成时提交；执行报告与账本写入使用同一事务，任一方失败都回滚。Session 与计划归属由工作库路径和工作单输入推导，缺失值保持 NULL，不伪造缓存命中。

运行时时间作为尾部附注注入，不写入完整会话，也不插入历史之前。角色、工具、Skill 目录和历史的前缀指纹只用于稳定性比较，不能替代服务商返回的缓存字段。流式请求默认发送 `stream_options.include_usage = true`，SSE 末尾 usage 进入同一账本；服务商以 HTTP 400／422 明确拒绝该字段时，Provider 记忆该兼容性并执行一次额外、有界的无 usage 请求回退，真实 HTTP 尝试计入账本。账本是测量能力，不是全局 Token 预算；`genome report efficiency` 支持按 Session、计划、Lane 和工作单只读汇总。

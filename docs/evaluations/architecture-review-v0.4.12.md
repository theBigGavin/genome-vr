# Genome v0.4.12 总体复盘与下一阶段路线

## 执行摘要

Genome 已经越过“能否做出 Agent”的阶段，进入“如何让长期执行保持一致、可测量、可维护”的阶段。当前系统具备主 Agent／Lane 分工、结构化提案与垂直切片、DAG、租约与恢复、Evidence、Skill／MCP 隔离、TUI／daemon、Runbook 沙箱、安装更新以及 Token／缓存账本；v0.4.12 有 242 项库测试通过，mini1 的 launchd 真实请求也已成功记录 863 Token 和缓存明细。这些不是概念设计，而是已有代码和运行证据支撑的能力。

下一阶段不建议继续横向增加 Agent 类型、自进化规则或分布式能力。**推荐将 v0.5 定义为“统一执行主干”版本：所有入口共享同一 Trace 与 ExecutionReport 生命周期，Evidence 从展示文本中解放为结构化事实，真实工程评测通过 daemon 路径运行，并在不改变行为的前提下拆分 WorkStore 与宿主装配。**随后再做上下文编译器、按角色模型路由和长期目标队列。奖惩、赛马与提示词自进化必须建立在可回放轨迹和冻结验证器之上，而不是直接操纵生产提示词。

![推荐阶段路线](assets/genome-roadmap-v0.5.png)

## 1. 当前状态：已经具备什么

### 1.1 能力成熟度

| 领域 | 当前事实 | 判断 |
|---|---|---|
| 控制面 | 主 Agent 负责路由、讨论、确认、规划和复核，Lane 负责工具执行 | **核心边界成立** |
| 工作事实 | SQLite 持久化 Lane、工作单、DAG、attempt、version、租约、Evidence 和计划预算 | **核心优势** |
| 并发恢复 | frontier 固定窗口、Lane 互斥、跨恢复预算、原 DAG 恢复、成功切片不重跑 | **单宿主下较完整** |
| 工具与安全 | 文件边界、命令白名单、审批、macOS Seatbelt Runbook、MCP／Skill 能力过滤 | **基础扎实，但不是全工具 OS 沙箱** |
| 服务运维 | TUI、Unix Socket daemon、后台续跑、doctor、安装、备份、更新与回滚 | **已具备真实产品形态** |
| 可观测性 | 模型阶段、重试、失败分类、Token、缓存、字符量、请求指纹、工具耗时 | **快速进步，但入口覆盖和 Trace 关联不统一** |
| 真实质量 | 六项合成诊断任务曾在单轮全部通过；mini1 服务、失败账本与流式 usage 已实测 | **可诊断，不等于通用可靠率** |
| 上下文 | 字符预算、系统规则与最新用户目标保留、工具调用配对、Lane 派生摘要 | **仍是初版，不是完整长上下文方案** |
| 模型策略 | 一个全局模型配置，Lane 可配置角色、Skill 和 MCP | **尚无角色／阶段模型路由** |
| 自适应 | 有真实执行数据、Skill 和有界修复 | **尚不具备经过验证的自进化闭环** |

当前源码共 56 个 Rust 文件、约 28,597 行，数字包含源码内单元测试；`tests/` 另有约 1,923 行。最大模块为 TUI、WorkStore、编排测试、模型 Provider 和宿主 `main.rs`。行数不自动等于技术债，但 WorkStore 在生产部分已有 13 类表和约 56 个公开函数，宿主 `main.rs` 约 1,544 行前置代码，说明多个变化原因已经集中在少数文件中。

![代码热点](assets/v0.4.12-code-hotspots.png)

### 1.2 最值得保留的设计

**WorkStore 是事实来源，而不是对话历史。**这是 Genome 最重要的架构选择。它让恢复、验收、并发和成本可以脱离模型自述独立判断，也使后续 Trace、重放和策略优化有稳定基础。SQLite WAL 支持多读单写，适合当前单宿主、本地多连接的部署方式；只有出现真实跨机写入需求时才应重新评估服务数据库。[SQLite WAL](kimi-cite://web?url=https%3A%2F%2Fwww.sqlite.org%2Fwal.html&text=Reading%20and%20writing%20can%20proceed%20concurrently "citation")

**主 Agent 与 Lane 的控制／执行分离也应保留。**问题不在于存在多 Lane，而在于何时值得并行。现有固定 frontier、能力快照和证据门禁比“每个任务都开多个 Agent”更合理。行业实践同样建议从简单可组合模式开始，只有评测证明需要时才增加多 Agent 复杂度。[Anthropic Agent 实践](kimi-cite://web?url=https%3A%2F%2Fwww.anthropic.com%2Fresearch%2Fbuilding-effective-agents&text=finding%20the%20simplest%20solution%20possible "citation")

**Runbook 的确定性执行路径是效率优势。**它已经覆盖结构化 argv、一次审批、步骤恢复、日志脱敏和 macOS 沙箱。短期不应为了追逐 PTC 概念再引入通用 JavaScript 运行时；应先测量 Runbook 能解决多少批量执行问题，再决定是否需要更一般的程序化工具调用。

## 2. 必须优先处理的结构性问题

### 2.1 P0：执行报告仍由不同宿主路径负责

当前 `main.rs`、daemon `run_prompt` 和后台 `BackgroundManager` 分别收集事件并保存 ExecutionReport；直接调用 Orchestrator 的真实工程测试则没有统一保存路径。v0.4.10／v0.4.11 的实机修复分别解决了 daemon 缺失与失败账本缺失，但这些补丁也证明：**把记账责任放在 UI、Socket 或后台外壳上，新增入口就可能再次漏记。**

建议引入统一 `ExecutionScope`／`TurnTrace`，在 Orchestrator 执行边界创建并随 Lane 调用传播。它负责 `trace_id`、父执行、Session、Lane、工作单、阶段和事件收集，成功或失败只提交一次。前台、daemon、后台和库调用都成为同一主干的适配器；后台 DAG 可以拥有父 Trace，但不能重复写入子请求。OpenTelemetry 的 Agent → model chat → tool span 模型可作为语义参考，但本地 WorkStore 仍是事实来源，不必马上引入外部 Collector。[OpenTelemetry GenAI](kimi-cite://web?url=https%3A%2F%2Fopentelemetry.io%2Fblog%2F2026%2Fgenai-observability%2F&text=The%20trace%20viewer%20shows%20the%20%60invoke_agent%60%20span%20as%20the%20top-level "citation")

### 2.2 P0：Evidence 的展示文本仍参与过业务判断

v0.4.9 的 Go 误判来自工具参数 JSON 的空白差异，当前修复已改为解析描述中的 JSON 并结构化比较，但 Evidence 表仍只有 `description` 文本，没有独立的命令载荷字段。只要验收器继续从描述提取数据，显示格式和业务事实就仍然耦合。

建议非破坏性增加 `payload_json`，测试证据保存结构化 `program`、`args`、退出状态、命令哈希和必要的输出定位；`description` 仅用于展示。验收查询 `payload_json`，旧记录只在能够可靠解析时作为只读回退。后续还可把 `work_items.input_json` 中高频查询的 `plan_id` 提升为显式列与索引，减少 JSON 文本扫描和隐含字段约定。

### 2.3 P0：真实测试路径与生产服务路径不完全一致

当前六项冻结任务能发现规划与验收问题，是有效诊断集；其中四个工程任务直接构造 Orchestrator，因此曾出现“功能通过但 usage_coverage 缺失”。此外，mini1 验证曾需要原始 Socket 脚本创建独立 Session，说明 CLI 对自动化服务验收的支持不足。

真实工程评测应迁移到 daemon 驱动路径，或至少让测试与生产共享同一个执行装配器。同步补充 `genome chat --session`、`genome session new/list/use` 等受支持命令，避免评测依赖内部协议。现有六项仍作为快速合成诊断，不应被公开基准替代；随后增加小型真实仓库、长历史、工具失败和独立留出任务，并进行多轮运行。SWE-bench 的价值在真实 GitHub issue、可复现环境和 Fail-to-Pass 测试，而不是单纯追求题库规模。[SWE-bench](kimi-cite://web?url=https%3A%2F%2Fwww.swebench.com%2FSWE-bench%2F&text=Reproducible%20evaluation%20harness "citation")

## 3. 应该重构，但不应重写的部分

| 优先级 | 模块 | 当前问题 | 推荐重构 | 明确不做 |
|---|---|---|---|---|
| P0 | 执行报告 | 三套外壳分别收集和提交 | `ExecutionScope` 统一事件、归属和提交 | 新建平行监控数据库 |
| P0 | Evidence | 展示文本曾参与命令匹配 | 结构化 `payload_json`，描述仅展示 | 继续做字符串清洗补丁 |
| P0 | 评测装配 | 直接 Orchestrator 与服务路径不同 | 共享 daemon 装配与真实服务任务 | 为测试复制另一套宿主 |
| P1 | WorkStore | 13 类表、约 56 个公开函数集中 | 保留 facade，拆 lanes／DAG／recovery／evidence／runbook／telemetry | 换数据库、微服务化 |
| P1 | `main.rs` | TUI、CLI、审批、装配和进程生命周期集中 | 拆 `app`、`cli`、`service_client`、`approvals` | 改用户交互行为 |
| P1 | 模型 Provider | 协议、重试、usage、测量和流式组装同文件 | 保留公开 trait，拆 HTTP、SSE、usage、retry | 同时重写所有协议 |
| P2 | TUI | 呈现、输入、状态和测试规模大 | 在核心稳定后拆视图、输入和状态 | 现在为大修 UI 阻塞执行主干 |
| P2 | 数据保留 | 执行报告保留 50 份、账本上限制 10,000 | 增加导出、归档和保留策略说明 | 默认无限增长 |

WorkStore 拆分应使用兼容 facade 和小步移动测试，不改变 SQL 事务边界。OpenAI 的 Harness 工程实践强调用结构测试、文件边界和持续小步还债控制架构漂移，这与当前 AGENTS.md 的方向一致；应把“执行报告只能由统一主干提交”“验收不得读取展示文本”等规则变成结构测试，而不是只靠口头约束。[OpenAI Harness Engineering](kimi-cite://web?url=https%3A%2F%2Fopenai.com%2Findex%2Fharness-engineering%2F&text=Enforcing%20architecture%20and%20taste "citation")

## 4. 上下文与效率：下一项大优化

### 4.1 从字符裁剪升级为上下文编译器

当前 `build_context` 按字符预算从最近消息向前选择，保留系统消息、最新真实用户目标及工具调用配对。这是安全的初版，但不区分稳定规则、活跃约束、旧工具输出和可检索历史；Lane 的派生摘要主要服务路由索引，并未形成完整的 Lane 执行压缩与按需检索闭环。`prefix_hash` 实际对去除时间附注后的完整消息和工具声明做哈希，更适合称为“请求指纹”，不能直接度量相邻请求的公共前缀长度。

建议新增独立的 Context Compiler，将请求分为：不可变系统与工程规则、当前目标及活跃约束、相关经验、近期对话、工具结果和尾部运行时附注。原始消息与工具输出继续持久化，模型只看到当前需要的高信号片段；旧工具结果可替换为带哈希和定位的引用，需要时通过受控工具重新读取。压缩必须有触发线、输出预算、原始事实可恢复和检索反例，而不是只加一条摘要提示词。Anthropic 对长任务的实践同样优先工具结果清理、结构化笔记和 just-in-time retrieval。[Anthropic Context Engineering](kimi-cite://web?url=https%3A%2F%2Fwww.anthropic.com%2Fresearch%2Feffective-context-engineering-for-ai-agents&text=find%20the%20smallest%20set%20of%20high-signal%20tokens "citation")

### 4.2 先建立基线，再做模型路由

当前 Lane 配置只有角色、prompt、skills 和 mcp，没有模型选择。合理下一步不是立即上自动路由，而是先支持命名模型配置和角色绑定：主 Agent／规划／Worker／Verifier 可独立选择模型与推理强度，所有路由原因和升级原因入账。先用强模型建立质量基线，再在相同冻结与留出任务上测试较小模型，按阶段接受或拒绝降级。

OpenAI 的模型选择建议也是先达到质量目标，再逐步替换为更小模型优化成本；MiniMax 报告则显示协调器与 Worker 的角色非对称性值得利用，但其成本收益依赖具体模型与任务。Genome 应复用这一方法，不照搬“90% Token 应落在 Worker”等外部比例。[OpenAI Agent 模型选择](kimi-cite://web?url=https%3A%2F%2Fopenai.com%2Fbusiness%2Fguides-and-resources%2Fa-practical-guide-to-building-ai-agents%2F&text=Set%20up%20evals%20to%20establish%20a%20performance%20baseline "citation")

### 4.3 安全优化优先于自治扩张

Genome 已有应用层文件边界、审批、能力过滤和 Runbook 沙箱，但普通文件与命令工具并不因此全部变成操作系统沙箱。下一步应定义任务信任等级、默认只读、工作区写入、网络访问和高风险审批策略，并让 Lane／Skill／MCP 的能力快照共享同一策略裁决。OWASP 同样强调最小权限、高影响操作人工确认、不可信上下文和资源熔断。[OWASP Agent Security](kimi-cite://web?url=https%3A%2F%2Fcheatsheetseries.owasp.org%2Fcheatsheets%2FAI_Agent_Security_Cheat_Sheet.html&text=Tool%20Security%20%26%20Least%20Privilege "citation")

## 5. 产品方向： Genome 应成为什么

推荐的长期定位是：**面向个人开发者和小型团队的本地优先、证据驱动、可恢复的长期工程执行内核。**差异化不在“又一个聊天壳”，而在纯 Rust 单二进制、低运维负担、模型可替换、结构化工作事实、真实工具验收和跨重启恢复。Rust 带来部署与运行时控制优势，但是否更省资源仍需持续基准，不能由语言选择直接推导。

长期目标可以定义为：用户给出一个有验收标准的工程目标，Genome 能在多个 Session、多个上下文窗口和多次进程重启中持续推进；每个动作有权限边界，每个完成声明有 Evidence，每次失败能解释和恢复，每项成本能归属到目标。北极星指标是 **通过质量门禁的有效交付工作量／Token、时间和人工干预成本**，而不是对话轮数、Lane 数或提示词复杂度。

奖惩、赛马和自进化应位于这个目标的后期实现层。只有能够回放相同任务、固定验证器、归属全部成本并保留候选版本后，才可以比较提示词、Skill 或模型策略。生产环境不得让 Agent 根据单次奖励直接改写系统提示词；优化结果应是可审查、可回滚、经留出集验证的版本化提案。

## 6. 推荐版本路线

| 阶段 | 主目标 | 核心交付 | 退出门禁 |
|---|---|---|---|
| **v0.5：统一执行主干** | 一个执行事实来源 | ExecutionScope、结构化 Evidence、daemon 真实评测、WorkStore facade 拆分 | 所有入口请求可归属且只记一次；六项真实任务经服务路径运行；无展示文本验收 |
| **v0.6：上下文编译器** | 控制长上下文质量与成本 | 分层请求、工具结果清理、压缩、按需检索、公共前缀测量 | 长历史留出任务质量不降；缓存和未缓存输入可比较；原始事实可恢复 |
| **v0.7：角色与预算** | 在质量门禁下优化模型成本 | 命名模型、角色绑定、显式升级、Token／货币预算 | 相同任务集比较质量与成本；路由可解释、可覆盖、可回滚 |
| **v0.8：长期目标** | 降低人工调度负担 | 跨 Session 目标队列、优先级、进度摘要、通知与人工介入记录 | 多目标任务重启后继续；成功目标不重跑；注意力代理指标可审计 |
| **v1.0：可信本地 Agent** | 稳定产品与运维合同 | 真实任务基准、长稳与资源测试、安全加固、备份恢复、兼容迁移 | 文档、服务、恢复和安装更新均通过实机与长稳验收 |
| **v1.0+：自适应优化** | 版本化策略进化 | 轨迹回放、候选提示词／Skill、离线与在线评测、有界赛马 | 未经审核和留出验证不得进入生产；可完整回滚 |

## 7. 暂时不要做什么

1. **不做全量重写或微服务化。**当前核心问题可通过小步抽主干和结构化数据解决。
2. **不引入 Temporal、Postgres、Kafka 或分布式调度作为默认依赖。**单宿主 SQLite 与现有租约已覆盖当前部署，只有真实跨机需求出现才重新评估。
3. **不默认赛马、多候选或无界反思。**它们会放大 Token 与协调成本，必须有触发条件和预算。
4. **不优先做通用插件市场、向量数据库或 QuickJS PTC。**先测量 Skill、MCP、Runbook 和按需读取的实际瓶颈。
5. **不把单次 6/6、单任务缓存率或 Rust 语言选择当作性能证明。**继续保留多轮、留出集和失败成本。
6. **不让 Agent 无审核自改提示词、权限或验证器。**学习结果必须先成为可回放、可审查的版本。

## 8. 最终建议

**下一步只启动 v0.5，不同时启动上下文、模型路由和自进化。**第一片统一 ExecutionScope 与 daemon 真实评测，第二片结构化 Evidence，第三片拆 WorkStore facade 与宿主装配。这三片完成后，Genome 才能用一套可信数据回答“哪里慢、哪里贵、哪里失败、哪种策略更好”。

如果这一阶段执行正确，后续很多功能会变简单：上下文压缩有完整轨迹可回放，模型路由有真实成本可比较，奖惩有权威结果可计算，长期目标有统一状态可恢复。反之，如果现在跳过主干继续加自治机制，系统只会更快地放大不可见成本和不可解释行为。

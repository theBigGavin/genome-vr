# 架构总览

## 1. 设计目标

Genome 解决的是长期协作问题，而不只是单次提示词补全：

1. 用户不需要为每个任务更换 Session；
2. 主 Agent 的上下文不能被所有执行细节无限占满；
3. 任务不能仅存在于 JSONL 对话里，必须结构化、可跟踪、可恢复；
4. 智能体必须交付真实工程结果，不能靠“已经实现”“测试通过”的自述完成；
5. 并行任务的角色和能力可以不同，但不能相互污染。

## 2. 控制面与执行面

### 宿主形态

```text
本地 TUI / 附着 TUI / genome chat
              │
       Unix Socket 流式事件
              │
         genomed 宿主
    Orchestrator + WorkStore
```

本地 TUI 与附着 TUI 复用同一 Ratatui 呈现层，genomed 持有配置、工具、Skill、MCP、Session、Orchestrator 和恢复逻辑。流式协议发送模型文本、阶段、工具事件、后台事件和完成事件；客户端断开只停止写回，不取消主请求或后台 Lane。服务统一消费后台完成事件，先把成功或失败写入发起任务的 Session，再向附着的客户端广播，不依赖后续对话触发持久化。服务审批通过 broker 投递给客户端，超时或未知审批 ID 均拒绝。服务使用 `LocalSet` 在同一本地执行上下文持有非 `Sync` 的 SQLite / Orchestrator 状态，不把它强行跨线程共享。欢迎页使用内嵌的 Chafa 真彩色 ANSI 素材，`ansi-to-tui` 负责样式转换，并根据终端尺寸选择完整或紧凑图，不引入运行时图片或 Chafa 依赖。安装目录由 `AppPaths` 统一裁决；源码运行保留仓库配置，安装运行使用用户数据目录。

可选的 loopback 网关由 genomed 同生命周期托管。HTTP 层处理认证、版本协商、限流、独立读取／命令超时和分页参数，再通过现有 Unix Socket 调用 genomed；它不直接打开数据库。默认只有只读命令，显式 `command_submission` 才把定向目标与内容绑定提案裁决交给现有 Prompt 主干，并在 WorkStore 持久化幂等记录和原命令状态。独立 `remote_approval` 才开放工具审批详情和内容绑定裁决，批准只唤醒原工具等待者。`read_api` 负责有界摘要；独立 `artifact_download` 与 `artifact_max_bytes` 控制真实验收产物的授权读取，服务端与客户端分别复核哈希。跨机执行仍未开放。

```text
用户 / TUI / 服务客户端
    │
    ▼
主 Agent（Orchestrator）
    ├─ 讨论、笔记、提案、确认
    ├─ 路由：direct / continue / new
    ├─ 垂直切片规划与 Lane 类型目录
    └─ 根据工作单和 Evidence 验收
                    │
                    ▼
             WorkStore（SQLite）
       提案、Lane、工作单、DAG、租约、证据
                    │
                    ▼
        Lane（独立消息历史和工作单）
    ┌───────────────┼────────────────┐
    ▼               ▼                ▼
 内置工具        Skill 注册表      MCP 工具
    └───────────────┼────────────────┘
                    ▼
          真实工具结果与 Evidence
                    │
                    ▼
              主 Agent 复核
```

主 Agent 不通过自述替 Lane 完成工作。路由和直接回答不使用工具；规划仅获得无副作用的读取工具与 PATH 能力探测，验收使用宿主注入的 Session 摘要、讨论笔记、Lane 索引和工作单证据。结构化规划作为 Discussion 笔记进入目标版本哈希，执行采用确认后的切片。Lane 才进入“模型 → 工具 → 工具结果 → 模型”的执行循环。项目扫描具有独立超时，后台状态同时暴露活动数和最近阶段，避免把阻塞线程误报为有效推进。每个 Orchestrator 和后台执行器持有独立工作区工具实例，文件、搜索、命令与审批均绑定同一工作区；切换 Session 不会修改其他执行器的工具根目录，MCP 连接不经过工作区克隆。

## 3. 模块边界

| 模块 | 职责 | 不应承担 |
|---|---|---|
| `src/main.rs` | 进程入口、TUI／附着客户端流程和生命周期命令分发 | 配置装配、具体审批实现、任务路由和验收判断 |
| `src/host.rs`（二进制模块） | 前台与 daemon 共用的配置、Session、工具、Skill、MCP、Orchestrator 装配 | 用户交互、任务状态机 |
| `apps/genome-ios/` | 原生 SwiftUI 多节点与定向提交客户端、Keychain 凭据、草稿和 GoMobile STCP visitor | 在 App 内复制任务状态机、执行工具或绕过节点 API |
| `apps/genome-android/` | 原生 Compose 多节点与定向提交客户端、Android Keystore、独立 JVM 协议核心和 GoMobile AAR | 把宿主测试当作设备验收，或另写不兼容的节点协议 |
| `src/approvals.rs`（二进制模块） | CLI／TUI 的文件、命令和 MCP 人工审批 | 服务审批 broker、权限绕过 |
| `src/bin/genomed.rs` | 后台服务入口，复用主程序的完整宿主装配 | 独立实现另一套执行逻辑 |
| `src/lifecycle.rs` | 安装／开发目录、配置初始化、本地服务协议 | 任务路由、模型验收 |
| `src/lifecycle/config_wizard.rs` | 交互配置向导、脱敏摘要、原子编辑和密钥无回显读取 | 新增第四层配置或明文展示密钥 |
| `src/lifecycle/daemon.rs` | Unix Socket、服务对话、远程命令主干、后台结果写回和审批 broker | 默认批准、跨线程强行共享 SQLite |
| `src/lifecycle/access.rs` | loopback HTTP 适配、认证、版本、限流、独立超时、命令提交与分页参数 | 直接读写 WorkStore、绕过确认或暴露 Unix Socket |
| `src/work/commands.rs` | 远程命令的原子登记、目标绑定、状态持久化和幂等查询 | 自动重放中断命令、绕过 daemon 或复制任务状态机 |
| `src/lifecycle/daemon/read_api.rs` | Session／Lane／工作单／Evidence 的有界摘要和游标读取 | 任务状态修改、完整日志或工具参数外发 |
| `src/lifecycle/doctor.rs` | 目录、配置、权限、WorkStore 和服务健康检查 | 自动删除或改写用户数据 |
| `src/lifecycle/service.rs` | launchd 注册、启停、状态、日志与卸载 | 任务调度与执行 |
| `src/lifecycle/update.rs` | Release 下载校验、备份、替换、验收与回滚 | 无备份覆盖用户配置和工作数据 |
| `src/session.rs` | 主 Session JSONL 事件持久化与事务性提交 | Lane 工作单事实 |
| `src/orchestrator.rs` | 共享状态、提案生命周期和后台装配 | 主 Agent 提示词、Lane 执行和证据算法 |
| `src/execution.rs` | 一次逻辑执行的事件收集、归属与 ExecutionReport 单次提交 | 另建平行统计数据库、UI 展示 |
| `src/orchestrator/main_agent.rs` | 路由、讨论、确认、规划、直接回答、验收 | 工具执行和工作存储细节实现 |
| `src/orchestrator/lane_execution.rs` | Lane 角色能力快照、工具循环和工作单提交 | 主 Agent 路由、切片 DAG |
| `src/orchestrator/slice_execution.rs` | 切片验收、有界修复、DAG 执行与原计划恢复 | Lane 角色提示词、证据分类算法 |
| `src/orchestrator/evidence.rs` | 工具证据提取、测试分类和修改时序判断 | 模型规划、任务路由 |
| `src/orchestrator/tests.rs` | 编排、恢复、能力隔离和证据回归测试 | 产品逻辑 |
| `src/role/` | 主 Agent 与 Lane 角色提示词及快照 | 角色选择和状态迁移 |
| `src/agent.rs` | 通用模型—工具循环、资源限制、时间上下文 | 具体任务分类 |
| `src/background.rs` | 后台派发、并行 frontier、独立运行时和连接 | 角色定义 |
| `src/work.rs` | WorkStore facade、工作单共享类型、状态机、领取与事务 | 直接承担所有领域查询、LLM 提示词 |
| `src/work/` | lanes、DAG／预算、恢复、Evidence、Runbook、执行报告和效率账本的领域实现 | 绕过 facade 另建数据库或改变事务语义 |
| `src/discussion.rs` | 讨论笔记、提案版本、目标哈希和确认 | 工具调用 |
| `src/plan.rs` | 结构化规划、能力缺口、备选方案、预算与可读提案 | 工作单执行和工具权限 |
| `src/slice.rs` | 切片合同、DAG 校验和 frontier | 实际执行 |
| `src/skill.rs` | Skill 发现、调用权限、任务匹配和能力快照 | MCP 协议 |
| `src/tool/` | 内置工具、MCP、注册表、能力过滤和审批 | 任务验收 |
| `src/config.rs` | 固定三层加载、合并、校验和 Lane 配置 | 配置 GUI 或递归继承 |
| `src/model_routing.rs` | 命名模型 profile、继承和 Main／Planning／Worker／Verifier 路由 | 自动猜测模型能力、未经配置的成本降级 |
| `src/project.rs` | 从真实项目文件生成工程模型 | 长期记忆猜测 |

## 4. 数据权属

| 数据 | 权威位置 | 说明 |
|---|---|---|
| 主 Session 对话 | `sessions/*.jsonl` | 用户与主 Agent 的交互历史，不是任务看板 |
| 讨论与笔记 | SQLite | 讨论澄清、用户补充、执行摘要和版本化目标 |
| Lane 历史 | SQLite `lane_messages` | Worker 的目标、工具调用与结果，独立于主 Session |
| 工作单与 DAG | SQLite `work_items` 及依赖表 | 状态、attempt、version、输入、结果和恢复事实 |
| Evidence | SQLite `evidence` | 按工作单关联的宿主生成证据、内容哈希、展示描述及独立结构化 `payload_json` |
| 执行报告 | SQLite `execution_reports` | 模型请求、工具耗时和执行阶段的最近记录 |
| 请求效率账本 | SQLite `model_request_ledger` | 按执行、Session、Lane、工作单记录 Token、缓存、重试、阶段与前缀指纹，不保存原始提示词 |
| 配置 | 三层 TOML | 基础、编排和本地扩展，不进入对话历史 |

安装模式的根目录默认为 `~/Library/Application Support/Genome`；源码模式的根目录为项目仓库。服务 Socket 位于根目录的 `run/`，更新备份位于 `backups/`，两者都不改变 WorkStore 的事实来源地位。

派生摘要可以删除并重建，原始工作单、消息和证据不能被摘要替代。发生状态冲突时，结构化工作存储优先于模型记忆。

根目录 `AGENTS.md` 是修改本项目的工程守则，不是运行时角色配置。`ProjectModel` 每次发现项目时实时读取它并注入 Lane，因此守则变化会直接影响后续工程执行，必须与专题文档保持同步。

## 5. 生命周期

### 讨论到提案

用户输入先经过主 Agent 路由。普通交流可以直接回答；需要行动时形成讨论和执行提案。讨论可以持续修订目标，目标版本和内容哈希随笔记更新。超时、话题跳转和沉默都不能视为确认。路由和确认意图各自最多进行一次携带真实解析错误的 JSON 修复，第二次无效即失败；确认协议错误绝不默认解释为同意。

### 提案到垂直切片

只读规划先于确认：规划器根据项目模型和 `available_lane_types` 生成切片合同。每个合同包含自然语言价值、执行内容和验收说明，以及结构化产物输入输出、独占资源、验收、重试、失败策略、依赖和 `lane_type`。产物引用与共享资源会补充依赖，WorkStore 在单事务中创建并复验整张 DAG。用户确认后直接采用已确认切片执行，不重复规划；无效 TaskPlan 最多进行一次带真实错误的修复，仍失败则明确失败，不静默降级。

### 执行到验收

每个切片使用独立 Lane 和工作单。Worker 的工具结果与 Evidence 先提交，再由主 Agent 复核。涉及测试时，宿主门禁还要求当前工作单在最后一次源码修改后的最后一次测试真实成功。结构化文件验收由宿主检查路径、大小和哈希；媒体验收通过有界 `ffprobe` 检查尺寸、时长和音轨，结果写入 `acceptance_success` 或 `acceptance_failure`。

## 6. 并发与恢复

- 多步骤工程命令通过 `run_runbook` 一次审批并在 macOS Seatbelt 中执行，结构化 argv、超时、写入、网络和环境白名单，日志脱敏，WorkStore 持久化步骤恢复；
- 同一 Lane 通过执行锁和租约互斥；不同 Lane 可以并行；
- 后台 Worker 使用独立 Tokio 运行时和 SQLite 连接；
- 并行只发生在依赖已经满足的 frontier 内，按 `max_parallel` 固定窗口领取，不一次性启动全部候选；
- 工作单使用 `version` 做乐观并发控制，使用 `attempt` 记录真实尝试次数；
- `plan_runtime` 持久化数值预算、累计耗时、恢复次数和相同错误指纹，跨恢复继续计费；
- 普通失败保留 `failed`，预算或重复错误熔断转为 `needs_intervention`，递归下游保存 `blocked + blocked_reason`；
- 进程重启不会自动重放工具，而是把中断状态交还用户确认；
- 恢复通过 `plan_id` 找原 DAG，只重开失败或取消的切片，解除旧阻塞，不重跑成功切片，也不创建新 Lane。

## 7. 能力边界

全局注册表保存全部内置工具、Skill 和 MCP。Lane 显式配置能力限制时，宿主为该次执行创建过滤快照：

- `skills` 省略表示继承，`skills = []` 表示禁用；
- `mcp` 省略表示继承，`mcp = []` 表示禁用；
- `load_skill` 也使用受限注册表，不能靠模型主动调用绕过限制；
- 主 Agent 验收所需的全局 `code-review` 不被某个 Lane 的能力裁剪影响。

## 8. 上下文编译

`src/context.rs` 将完整历史编译为一次请求的独立视图。开头系统规则、最新真实用户目标和最新工具组优先保留；只有原始字符量超过 `max_context_chars` 时才压缩较旧的大工具结果。文件引用保留路径、SHA-256 和首尾原文摘录，可用现有 `read_file` 按需取回；命令与 Runbook 引用保留定位和执行边界，不把引用冒充原输出。原始 Session／Lane 历史不变，工具调用与结果永不拆组。`ContextCompileReport` 记录原始／编译字符、丢弃单元、压缩结果数、回收字符和有界短笔记数，Agent 日志输出实际压缩事件。

软预算允许系统规则、当前目标和最新工具组超限，以保证协议和任务有效；因此该字段不是 Token 硬上限。当前不调用额外模型生成摘要，也不引入向量数据库；非文件工具的完整旧输出仍留在原始 Lane 历史，按需重新执行必须继续遵守审批。

## 9. 当前架构限制

- 各 Genome 节点仍是独立宿主，尚不具备分布式调度和多机租约；[手机 App + frps 组网](scenarios/app-cluster.md) 支持多节点查看、定向提交和独立开启的内容绑定审批，但不提供跨机 DAG、共享工作区或跨 Session 隔离队列；
- 测试证据分类支持 `cargo test`、`go test ./...`、npm 测试脚本和 pytest，其他语言或自定义测试接缝需要扩展同样的结构化证据规则；
- 全局预算覆盖切片领取、恢复、累计耗时、并行和重复错误，不是全局 Token 预算；进程异常退出前的本轮耗时只能在下一次记录时结算；
- 媒体结构化验收依赖系统 `ffprobe`，视觉语义、字幕内容和美观度仍需要额外媒体或人工复核；
- 上下文编译保留开头系统规则、最新真实用户目标、最新工具组及有界短核实笔记；旧文件结果以路径和哈希支持按需重读。非文件旧输出的按需读取仍依赖原始 Lane 历史或受控重试，尚无通用检索 API；角色自定义目前替换开场正文，统一工程约束仍由宿主拼接，尚不是任意完整 Agent DSL；
- 配置数组采用覆盖而非追加语义，组合多个 MCP 列表时需要显式写出完整列表；
- 规划器仍使用 JSON 协议，复杂任务规划质量依赖模型能力和后续验收。

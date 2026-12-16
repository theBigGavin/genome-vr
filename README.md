# Genome

Genome 是一个纯 Rust 编写的长期工程智能体。它面向“同一会话中连续完成多个真实任务”的工作方式：主 Agent 负责理解、讨论、路由和验收，Lane 在独立上下文中执行具体工作，SQLite 工作存储负责任务、依赖、恢复与证据，而不是把一切都塞进 Session 对话历史。

## 核心设计

- **主 Agent 是控制面**：讨论需求、生成提案、规划垂直切片、路由与验收，不替 Lane 伪造执行结果。
- **Lane 是执行面**：按任务合同使用真实工具，拥有独立消息历史和工作单。
- **垂直切片交付真实价值**：每个切片都应形成可独立运行、验证和审查的端到端行为，不按数据库、实现、测试等水平层拆任务。
- **WorkStore 是任务事实来源**：提案、Lane、工作单、DAG、尝试次数、租约和 Evidence 均持久化，可以从失败或进程中断处恢复；核心 facade 与各领域实现分模块维护，SQL 事务边界保持不变。
- **统一执行账本**：前台、daemon、后台和库调用共用 `ExecutionScope`，成功与失败只提交一次 ExecutionReport，Token、缓存、重试和工具耗时可归属到 Session、Lane 与计划。
- **分层上下文编译**：超软预算时压缩旧工具结果并保留路径、调用 ID 和哈希；最新目标与工具组完整保留，原始 Session／Lane 历史不被改写。
- **显式模型路由**：命名 profile 可继承默认连接并覆盖模型与限额；主 Agent、规划、Worker、Verifier 可独立绑定，前台、后台和账本使用同一路由。
- **Runbook 沙箱执行**：多步骤任务使用结构化 Runbook 一次审批，macOS Seatbelt 限制文件与网络，环境白名单和日志脱敏，WorkStore 记录步骤状态并只恢复失败步骤；`genome runbook <清单文件>` 可不经模型直接执行，`--local` 可不经过服务。
- **DAG 有硬边界**：产物依赖、共享资源和结构化验收由宿主解析；切片数、固定并行窗口、领取、恢复、累计耗时及重复错误均有预算，熔断后明确标记人工处理。
- **宿主掌握最终裁决权**：能力过滤、审批、工具执行、测试证据、证据时效和状态迁移由 Rust 实施，模型自述不等于事实；测试验收只读独立结构化载荷，不解析展示文本。
- **能力按 Lane 隔离**：角色、Skill 和 MCP 可按类型配置；过滤快照不会影响其他 Lane。
- **loopback 只读接口**：默认关闭，启用后通过独立 Bearer 凭据、版本协商、稳定游标和限流读取节点状态、Lane、工作单与 Evidence 摘要；不支持远程写入。
- **iOS 与 Android 只读客户端**：SwiftUI／Compose 原生界面、Keychain／Android Keystore 凭据和 GoMobile STCP visitor，共用设计 token；构建、设备 UI、锁屏和功耗分别验收，不互相借用结论。

## 快速开始

### 安装版

Release 包包含 `genome`、`genomed`、默认配置和 Skills，普通用户不需要安装 Rust。正式发布后可运行：

```bash
curl -fsSL https://raw.githubusercontent.com/theBigGavin/genome-vr/master/scripts/install.sh | bash
```

安装器会识别 macOS 架构、校验安装包、引导模型配置、运行 doctor、注册 `launchd` 并复验服务。安装后使用：

```bash
genome config           # 交互式模型配置向导
genome config show      # 查看脱敏后的生效配置
genome doctor
genome service status
genome report efficiency  # 查看真实请求、Token 与缓存汇总
genome chat "你好"
```

垂直切片任务在确认前会通过只读工具生成结构化规划，列出能力缺口、备选方案、风险和有界预算；执行采用已确认切片，不重复规划。工作区可按 Session 配置，项目扫描有超时。需要后台执行时，服务与前台使用同一 Orchestrator 和 WorkStore；附着服务期间退出 TUI 不会取消后台任务，完成或失败结果会写回发起任务的 Session。工具审批通过 `genome approvals` 和 `genome approve` 完成，不会默认批准；DAG 熔断后通过 `genome resolve-intervention <lane_id> <处理说明>` 显式记录人工处理，再按原 DAG 恢复。除构建检查和测试外，`run_command` 可经审批运行工作区内已存在的 Python `.py` 脚本，进程最长 300 秒；脚本执行不构成测试 Evidence。更新与回滚使用 `genome update`、`genome update --rollback`。完整安装、目录、服务和安全边界见[安装、服务与更新](docs/installation.md)。

### 源码开发

需要 Rust 工具链、一个 OpenAI 兼容的模型服务；`search_text` 还需要系统提供 `rg`。在项目根目录创建 `config.extends.toml`：

```toml
[model]
api_key = "replace-with-your-api-key"
```

如需使用其他服务，可在同一节覆盖 `base_url` 和 `model`。该文件已被 `.gitignore` 忽略。启动：

```bash
cargo run
```

启动后可以自然语言讨论需求。主 Agent 形成执行提案后，用户确认才派单；TUI 中按 `F1` 查看菜单，`/help` 查看命令。

## 唯一配置体系

配置由宿主固定按以下顺序加载，不存在其他入口文件或继承指令：

| 顺序 | 文件 | 是否入库 | 职责 |
|---|---|---|---|
| 1 | `config.base.toml` | 是 | 非秘密模型默认值、基础限额、内置工具和 Skill 默认值 |
| 2 | `config.advance.toml` | 是 | 编排、内置 Lane 类型和能力模板 |
| 3 | `config.extends.toml` | 否 | 本地模型、密钥、项目自定义 Lane、Skill 和 MCP |

配置表递归合并，标量和数组由后层整体覆盖。详见[配置设计](docs/configuration.md)。

## 测试与质量门禁

```bash
cargo fmt
cargo test -- --test-threads=4
cargo clippy --all-targets -- -D warnings
python3 scripts/check_release.py
git diff --check
```

默认测试不会访问真实模型服务。真实兼容和工程恢复测试需要有效的本地模型配置，会产生 API 调用：

```bash
cargo test --test model_provider_compat -- --ignored --nocapture
cargo test --test real_vertical_slice -- --ignored --nocapture --test-threads=1
cargo test --test real_holdout -- --ignored --nocapture --test-threads=1
cargo test --test real_context_compiler -- --ignored --nocapture --test-threads=1
cargo test --test real_model_routing -- --ignored --nocapture --test-threads=1

# Python 留出场景还需要 PATH 中可用的 pytest。
# 全量时间序列按场景独立归档每轮 WorkStore 与日志：
python3 scripts/run_evaluation.py --suite real --release v0.13.0 --repeat 2
```

测试约定与新增能力的方法见[开发指南](docs/development.md)。GitHub Actions 会在 push 和 pull request 时自动执行同一套默认质量门禁，真实模型测试不在 CI 中运行。

## 设计文档

- [Genome 总体设计基线](docs/genome-design.md)：产品、概念、目标架构、数据、资源、安全、运维和阶段退出门禁。
- [Genome 工程守则](AGENTS.md)：修改本项目的智能体必须遵守的一页式工程约束。
- [架构总览](docs/architecture.md)：控制面、执行面、数据权属、模块边界和并发模型。
- [loopback 只读节点接口](docs/access.md)：默认关闭的认证只读 API、版本协商、游标、限流、资源和隐私边界。
- [双端移动客户端设计](docs/mobile-clients.md)：iOS／Android 多节点选择、定向提交、命令幂等、内容绑定审批、凭据边界和独立验收要求。
- [Genome iOS 客户端](apps/genome-ios/README.md)：SwiftUI、Keychain、GoMobile visitor 和 iOS 构建说明。
- [Genome Android 客户端](apps/genome-android/README.md)：Compose、Android Keystore、GoMobile AAR、JVM 核心测试和 APK 构建说明。
- [应用场景：手机 App 内嵌 frpc 管理设备集群](docs/scenarios/app-cluster.md)：frps／STCP 组网、定向派单、远程审批和分阶段落地；已有双端源码与宿主 STCP 证据，设备 UI 和跨机能力分别验收。
- [能力、开关与生效值](docs/capabilities.md)：用户可读的默认行为、配置入口、查看方法和安全边界。
- [配置设计](docs/configuration.md)：固定三层、合并规则、Lane 角色、Skill、MCP 与安全边界。
- [安装、服务与更新](docs/installation.md)：Release、安装目录、doctor、launchd、审批客户端、更新与回滚。
- [执行、恢复与证据](docs/execution-and-evidence.md)：提案、垂直切片、工作单状态、失败恢复和证据时效。
- [开发指南](docs/development.md)：代码地图、测试方法以及新增角色、工具、Skill 和 MCP 的步骤。
- [评测方法与任务集](docs/evaluation.md)：双速评测、真实模型任务、成本指标与证据归档。
- [架构决策](docs/decisions.md)：关键选择、被否决方案及其代价。
- [文档维护规则](docs/maintenance.md)：每个提交必须同步更新的文档和检查清单。

## 当前边界

- 结构化测试成功证据目前支持 `cargo test`、`go test ./...`、`npm test` / `npm run test`（含 unit/integration 脚本）以及 `python -m pytest` / `pytest`，其他测试接缝仍需扩展；
- 文件与媒体参数可由宿主结构化验收，但字幕、视觉语义和美观度仍需专门复核；DAG 全局预算不是 Token 预算；
- 模型 TaskPlan 无效时只允许一次带真实错误的修复，仍失败则明确失败；只有旧提案的一次性规划兼容路径允许单切片降级，不能把降级描述为普遍质量能力；
- 当前是单宿主 SQLite 架构，不是分布式多机调度系统；
- `config.extends.toml` 是本地明文配置，生产环境需要额外的密钥管理方式。

# 评测方法与任务集

## 1. 目标与边界

Genome 采用“快速离线内环 + 真实模型诊断外环”的双速评测。离线套件验证宿主状态机、权限、工具、DAG、恢复、文档和发布隔离；真实模型套件验证固定模型与固定 Harness 组合下的端到端交付及资源成本。MiniMax Code 技术报告提供了“有效交付工作量／稀缺资源”、失败成本不得剔除、前缀缓存实测和双速迭代等方法参考，但本任务集不是 MiniMax、Claude Code 或其他 Harness 的横向复现。

单次小样本运行用于发现缺陷和建立时间序列，不用于声称统计优效或非劣效。没有同一模型检查点、相同任务、冻结验证器和配对重复运行时，不比较其他产品的分数或 Token。模型服务商、模型版本、代理、缓存状态和负载都可能改变真实结果，报告必须保留版本、源码、运行时间和原始日志。

## 2. 任务矩阵

| 场景 | 类型 | 真实行为 | 核心验收 |
|---|---|---|---|
| `provider-tools` | 工具协议 | 模型调用 `read_file`，随后处理带调用 ID 的工具结果 | 调用正确工具，第二轮识别项目名；两次请求进入账本 |
| `provider-efficiency` | Token／缓存 | 对相同消息连续发出两次真实请求 | 测量、Token、缓存可空字段和稳定指纹入库 |
| `rust-repair` | 代码修复 | 复现失败 Rust 测试，最小修改实现并重新测试 | 宿主独立复验通过，原测试不变，产生当前工作单证据 |
| `rust-recovery` | 失败恢复 | 用真实步骤上限制造失败，重新打开同一 WorkStore 并恢复 | 保留原 Lane、切片、attempt 和失败历史，成功切片不重跑 |
| `node-repair` | 跨语言交付 | 修复 Node 项目并运行真实 npm 测试 | 宿主复验通过，形成 npm 测试 Evidence |
| `go-repair` | 跨语言交付 | 修复 Go 项目并运行真实 Go 测试及质量命令 | 宿主复验通过，形成 Go 测试 Evidence |
| `python-holdout` | Python 留出 | 在未参与此前调优的 pytest 夹具中修复加法实现 | 只允许修改 `calculator.py` 和运行 pytest；当前工作单有 `test_success`，原测试逐字不变，宿主独立复验通过 |
| `context-long-history` | 长上下文 | 顺序读取四份带唯一标记的报告，再运行现有 Cargo 测试 | 压缩事件真实发生、四个标记完整、当前工作单测试成功且宿主复验通过 |
| `model-routing` | 模型路由 | 四个角色绑定同一真实模型的命名 profile，读取项目并运行 Cargo 测试 | 账本只有目标 profile 且有 Token，真实项目名正确，宿主独立复验通过 |
| 默认完整测试 | 离线内环 | 运行库、二进制、生命周期、MCP、文档和发布检查 | 全部通过；真实模型测试仍显式忽略 |

真实任务使用项目已有 `tests/model_provider_compat.rs`、`tests/real_vertical_slice.rs`、`tests/real_holdout.rs`、`tests/real_context_compiler.rs` 与 `tests/real_model_routing.rs`。五个工程场景启动隔离的真实 `genomed`，通过 Unix Socket 走完规划、确认、审批和后台执行，并归档 daemon 实际使用的 WorkStore；审批器只接受夹具根目录内的预期文件和命令。模型选择 Runbook 时，还会解析并校验完整清单，只批准步骤程序均属于该场景白名单且未声明网络的请求，夹具额外的 git 等步骤仍拒绝。它们不是任意命令放行，也不会访问用户真实服务。Python 留出场景要求 PATH 中存在可用的 `pytest`，不复用其他场景的证据目录。

## 3. 指标与判读

- **采纳数 W**：满足场景验证器的任务或垂直切片数；执行失败计零分。
- **资源总量**：输入、输出、总 Token，逻辑请求、HTTP 重试、失败请求、模型累计耗时和测试墙钟时间。所有成功与失败逻辑执行统一经过 ExecutionScope 保存；若场景有执行事实却没有请求账本，标为“账本缺失”，不得冒充零消耗。
- **单位有效交付成本**：全套总 Token／通过任务数；若通过数为零，结果是不可计算，不得写成零成本。
- **缓存**：只有服务商返回 `prompt_tokens_details.cached_tokens` 才进入覆盖率；字段缺失与命中零严格区分。前缀指纹只用于请求布局比较，不是缓存命中证明。
- **恢复与证据**：原工作单 ID、attempt、状态、Evidence 数量和宿主复验共同判断，不接受模型自述。
- **注意力代理指标**：本轮只记录自动审批和是否需要人工介入，没有真人计时，不能声称已经测得注意力分钟数或杠杆回报率。

SQLite 指标从每个场景归档的 `work.db` 只读提取。归档前先执行 WAL checkpoint，避免只复制主库而遗漏最后完成的请求；`archive.json` 标明数据库是否成功归档，缺失数据库不会被补成零。逐场景日志保存模型输出、工具结果和测试错误，分享前必须检查敏感信息。

## 4. 运行与产物

```bash
# 快速内环，不访问真实模型
python3 scripts/run_evaluation.py --suite offline

# 显式运行全部离线门禁和真实模型场景
python3 scripts/run_evaluation.py --suite all --release v0.8.0

# 每个真实场景独立运行两轮，保留逐轮波动和失败成本
python3 scripts/run_evaluation.py --suite real --release v0.8.0 --repeat 2

# 指定证据目录，便于与既有结果比较
python3 scripts/run_evaluation.py \
  --suite real --release v0.8.0 --output .agent/evaluation/manual-run
```

`--repeat N` 默认是 1，小于 1 会直接拒绝。第 N 轮使用独立的 `evidence/r<N>/` 和带 `-r<N>` 后缀的日志；`results.json` 为每条结果保存 `scenario` 与 `iteration`，每轮结束后立即提取数据库指标，测试失败也保留本轮请求、Token、缓存和失败成本。重复运行仍是有界小样本，不用均值或单次最好值宣称性能优效。

默认产物位于 `.agent/evaluation/<版本>-<UTC时间>/`，其中 `results.json` 保存机器可读指标，`summary.md` 保存逐轮结果表，`logs/` 保存逐命令输出，`evidence/` 保存各测试退出时归档的 WorkStore。脚本默认只运行离线套件；真实调用必须显式选择 `real` 或 `all`，并使用本地 `config.extends.toml`。

运行结果写入 `docs/evaluations/` 前，应复核原始证据、失败场景、模型名称、版本与结论边界。更新验证器或任务时新增报告，不覆盖历史结果。

## 5. 已归档报告

- [Genome v0.4.9 多维评估](evaluations/v0.4.9.md)：六项真实模型任务、最终离线门禁、缓存与耗时、结构化验收缺陷和后续优先级。
- [v0.4.9 + P0 验收修复回归](evaluations/v0.4.9-p0-fix.md)：JSON 语义比较修复、直接回归证据，以及规划阻断下的真实对照结果。
- [v0.4.9 + 规划合同修复回归](evaluations/v0.4.9-planning-fix.md)：真实错误反馈与合同约束修复，同一冻结任务集六项全部通过的证据及成本边界。
- [v0.4.12 总体复盘与 v0.5 路线](evaluations/architecture-review-v0.4.12.md)：能力现状、结构性问题、重构优先级与后续版本边界。
- [v0.5.0 统一执行主干验证](evaluations/v0.5.0.md)：ExecutionScope、daemon 工程评测、原 DAG 恢复和六项完整 Token 账本。
- [v0.5.1 结构化 Evidence 验证](evaluations/v0.5.1.md)：独立命令载荷、旧库迁移、严格验收反例和六项真实回归。
- [v0.5.2 WorkStore facade 与宿主拆分](evaluations/v0.5.2.md)：领域模块边界、结构防回归、服务生命周期与六项真实验收。
- [v0.6.0 上下文编译器验证](evaluations/v0.6.0.md)：分层编译、可恢复引用、长历史质量修正与七项真实验收。
- [v0.7.0 模型路由与能力面板](evaluations/v0.7.0.md)：命名模型、四角色路由、配置可见性和八项真实验收。
- [v0.8.0 核心稳定、隐私与双轮评测](evaluations/v0.8.0.md)：模型内容日志、有界协议修复、Python 留出、三轮候选失败证据和最终九场景双轮结果。
- [v0.9.0 loopback 只读节点接口](evaluations/v0.9.0.md)：认证、版本协商、稳定游标、限流、访问层集成证据和九场景双轮回归。
- [v0.10.3 原生 iOS、稳定游标与更新验收](evaluations/v0.10.3.md)：SwiftUI、Keychain、GoMobile、独立 frps 认证、高精度游标、服务就绪等待和 mini1 更新边界。
- [v0.11.0 双端移动客户端验证](evaluations/v0.11.0.md)：Android Compose、独立 JVM 核心、Android Keystore、双端设计 token、APK 与设备验收边界。
- [v0.11.1 双端展示与真机连接验证](evaluations/v0.11.1.md)：状态语义、精简时间、长任务展开、双端构建和 Android 真机首屏证据。
- [v0.11.5 Android 真机验收与启动图标](evaluations/v0.11.5.md)：launcher 图标、Android 时间解析、真实配置、Keystore、交互、锁屏、frpc 恢复和稳定 Release 运行器。
- [v0.12.0 多节点只读管理验收](evaluations/v0.12.0.md)：双端注册表、旧配置迁移、冲突防护、真实双节点往返切换及首次 Release 失败。
- [v0.12.1 发布修复与多节点只读管理](evaluations/v0.12.1.md)：并行窗口 Barrier 同步、重复与全量门禁、最终 Release 和 mini1 验收。
- [v0.12.2 定向提交与幂等验收](evaluations/v0.12.2.md)：显式命令开关、WorkStore 幂等、双端草稿和真实双节点原提案复用。
- [v0.12.3 内容绑定远程审批验收](evaluations/v0.12.3.md)：独立审批开关、内容哈希、原子裁决和真实工具产物。
- [v0.12.4 授权产物下载验收](evaluations/v0.12.4.md)：真实验收 Evidence、工作区边界、双端哈希复核和私有保存。
- [v0.12.5 设备级凭据撤销验收](evaluations/v0.12.5.md)：独立签发、单设备吊销、owner 轮换和双端失效提示。
- [v0.13.0 手机任务闭环与 UI 实用性验收](evaluations/v0.13.0.md)：待我处理、提案确认、原命令状态和真实产物闭环。
- [v0.13.1 任务详情与原 Lane 追问验收](evaluations/v0.13.1.md)：真实时间线、显式继续、二次确认和第二命令状态。
- [v0.13.2 追问草稿与断网恢复验收](evaluations/v0.13.2.md)：按节点和 Lane 持久化命令、失败重试原 ID 与重开恢复。

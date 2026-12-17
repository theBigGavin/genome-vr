# 开发指南

## 0. 先读工程守则

修改本项目前必须先阅读根目录 `AGENTS.md`。它规定任务事实、证据时效、能力隔离、配置边界、质量门禁和每个提交的文档义务；本指南提供更具体的开发操作。

## 1. 本地质量门禁

```bash
cargo fmt
cargo test -- --test-threads=4
cargo clippy --all-targets -- -D warnings
git diff --check
```

在本机开发环境可给不同测试进程使用独立临时目录，避免共享临时目录的权限干扰：

```bash
mkdir -p .agent/test-tmp/default
TMPDIR="$PWD/.agent/test-tmp/default" cargo test -- --test-threads=4
```

默认测试不访问真实模型服务。文档测试显示 0 项只表示当前没有 Rust doc-test，不代表单元测试或集成测试没有运行。

非全屏 TUI 只使用行式终端，不初始化 Ratatui 真实终端后端；只有全屏模式才访问 TTY。无 TTY 的 Linux 环境也必须能构造非全屏 TUI，并运行其状态、输入和布局测试。

安装并启动 Docker 后，可在 macOS 或 Linux 主机上复验同一环境：

```bash
# 运行全部 TUI 测试
scripts/check_tui_linux.sh

# 只运行指定过滤器匹配的测试
scripts/check_tui_linux.sh tui::tests::plain_tui_does_not_initialize_a_terminal_backend
```

脚本使用 `rust:bookworm`，不分配 TTY，以只读方式挂载源码，并以当前用户身份运行。可选参数直接作为 `cargo test` 的测试过滤器；省略时默认为 `tui::`。Cargo 依赖和编译产物分别缓存到 `.agent/test-tmp/docker-cargo` 与 `.agent/test-tmp/docker-target`，不会写入源码目录；首次运行需要下载镜像和依赖。

设计文档和唯一配置入口也有结构测试：

```bash
cargo test --test documentation
```

它会检查必需文档、README 相对链接、入库配置层和本地扩展的忽略规则，以及 CI 单行 `run` 命令中的 YAML 映射冒号是否整体加引号。包含 `tool::` 等过滤器的命令不能直接写成未加引号的 `run: ... tool:: ...`，否则 GitHub 会在创建 Job 前判定工作流解析失败。

### 欢迎页标志素材

`assets/genome.png` 是欢迎页源图。安装 Chafa 后运行 `scripts/generate_logo.sh`，按固定的 sextant、dot、quad 参数重新生成 45×19 的 `genome-hero.ansi` 和 24×9 的 `genome-hero-compact.ansi`。脚本显式使用 `--colors full`，避免重定向输出时 Chafa 自动降为 8 色；`--polite on` 只去掉光标控制，不改变图形。

两套 ANSI 素材通过 `include_str!` 嵌入二进制，由 `ansi-to-tui` 转成 Ratatui 样式。运行和发布不要求安装 Chafa，也不依赖源图的本地绝对路径；小终端自动使用紧凑图。

## 2. 真实模型测试

真实测试需要 `config.extends.toml` 中的有效模型配置，会产生 API 调用：

```bash
cargo test --test model_provider_compat -- --ignored --nocapture

# 只验证真实请求指标、缓存明细与临时 WorkStore 账本（两次调用）
cargo test --test model_provider_compat \
  request_efficiency_is_persisted_from_the_real_provider \
  -- --ignored --nocapture --test-threads=1

cargo test --test real_vertical_slice \
  repairs_a_failing_project_and_persists_real_test_evidence \
  -- --ignored --nocapture --test-threads=1

cargo test --test real_vertical_slice \
  real_failure_resumes_same_slice_after_restart \
  -- --ignored --nocapture --test-threads=1

cargo test --test real_vertical_slice \
  real_node_slice_generates_npm_test_evidence \
  -- --ignored --nocapture --test-threads=1

cargo test --test real_vertical_slice \
  real_go_slice_generates_go_test_evidence \
  -- --ignored --nocapture --test-threads=1

# 未参与此前调优的 Python 留出场景；需要 PATH 中可用的 pytest
cargo test --test real_holdout \
  repairs_a_python_project_without_prior_tuning \
  -- --ignored --nocapture --test-threads=1

cargo test --test real_context_compiler -- --ignored --nocapture --test-threads=1

cargo test --test real_model_routing -- --ignored --nocapture --test-threads=1
```

工程测试在独立临时项目中启动真实 `genomed`，通过 Unix Socket 完成规划、确认、审批和后台执行，并限制可写文件和命令工作目录。测试直接复用服务生产装配，归档服务实际使用的 WorkStore；宿主会独立复验，不能只根据 Agent 的回答判断通过。Go 场景还会实际运行 `go vet ./...`、`go build ./...` 和只读 `gofmt -l .`，覆盖项目模型推荐的工程质量命令。Python 留出场景只批准 `calculator.py` 和 pytest，原测试按完整文本比较。

`python3 scripts/run_evaluation.py --suite real --release <版本> --repeat 2` 可建立重复时间序列。每轮使用 `evidence/r<N>/` 独立归档，日志带 `-r<N>`，结果记录场景和轮次；失败轮次的 Token、缓存和请求成本同样保留。该脚本不会安装 pytest，运行前需自行准备隔离环境并把它加入 PATH。调用方 PATH 保持优先，`/opt/homebrew/bin` 与 `/usr/local/bin` 仅作后备，避免 `python3 -m pytest` 落到没有 pytest 的另一套解释器。

## 3. 执行模块代码地图

- `src/orchestrator.rs`：共享状态、提案生命周期和后台装配，不应重新塞入所有执行细节；
- `src/orchestrator/main_agent.rs`：主 Agent 的路由、讨论、规划和验收流程；
- `src/orchestrator/lane_execution.rs`：Lane 的角色能力快照、工具执行循环和工作单提交；
- `src/orchestrator/slice_execution.rs`：切片验收、有界修复、DAG 执行和原计划恢复；
- `src/orchestrator/evidence.rs`：真实工具证据提取、结构化 `payload_json`、测试分类与修改时序判断；
- `src/orchestrator/tests.rs`：以上模块的编排级回归测试；
- `src/work.rs`：WorkStore facade、共享工作单类型、状态机、领取和事务边界；
- `src/work/lanes.rs`：Lane 历史、派生摘要和执行租约；
- `src/work/dag.rs`：垂直切片 DAG、frontier、预算和人工介入；
- `src/work/recovery.rs`：启动中断恢复与原提案重开；
- `src/work/evidence.rs`：Evidence 与结构化载荷持久化；
- `src/work/runbook.rs`：Runbook 运行与步骤恢复事实；
- `src/work/telemetry.rs`、`src/work/efficiency.rs`：执行报告、请求账本和效率聚合；
- `src/host.rs`、`src/approvals.rs`：主二进制的共享宿主装配与人工审批，不属于库公开 API。

修改执行行为时应先进入对应模块，避免把角色提示词、DAG、Lane 工具循环和证据算法重新合并成巨型文件。

## 4. 修改角色提示词

1. 主 Agent 提示词位于 `src/role/main_agent.rs`，Lane 提示词位于 `src/role/lane.rs`；
2. 修改对应 `.snap` 快照；
3. 保持目标、Skill、项目模型和证据约束的注入顺序；
4. 运行 `cargo test role::` 和完整回归；
5. 同步 `docs/architecture.md` 与必要的 `docs/configuration.md`。

## 5. 新增 Lane 类型

1. 在 `config.advance.toml` 添加入库模板，或让项目在自己的 `config.extends.toml` 中定义；
2. 选择内置 `role`，必要时增加自定义 `prompt`；
3. 配置 `skills` 和 `mcp` 白名单；
4. 确认规划请求中的 `available_lane_types` 包含该类型；
5. 添加前台和后台执行测试，验证能力过滤不影响全局注册表；
6. 更新配置文档和角色快照。

## 6. 新增 Skill

创建 `skills/<name>/SKILL.md`：

```markdown
---
name: example-skill
description: 清楚说明何时应该使用
---

给出具体、可执行、可验证的工程指令。
```

- 目录名必须与 `name` 一致；
- 正文不能为空且文件有大小限制；
- 使用 `invocation` 或 `disable-model-invocation` 控制模型权限；
- 如果任务应自动匹配，更新 `src/skill.rs` 的选择规则并补测试；
- 如需 Lane 使用，加入对应 Lane 的 `skills` 白名单。

## 7. 新增内置工具

1. 在 `src/tool/` 实现 `Tool`；
2. 在 `src/tool/builtin.rs` 注册名称与构造方法；
3. 在 `config.base.toml` 的 `tools.builtin` 中加入默认名称；
4. 明确项目根目录、输入大小、输出大小、超时和取消语义；
5. 涉及写入或命令时接入宿主审批，不能由模型自行提升权限；
6. 添加成功、失败、越界和并发测试；
7. 更新配置、架构和开发文档。

## 8. 新增或修改 MCP

MCP Server 在 `config.extends.toml` 的 `[[mcp.servers]]` 中声明。`src/tool/mcp.rs` 负责连接、发现、调用和热重载，所有工具最终进入共享 `ToolRegistry`。

修改 MCP 行为时至少验证：

- stdio 和 Streamable HTTP；
- Bearer Token；
- Server 工具白名单；
- `allow / ask / deny` 审批；
- Lane 级 Server 过滤；
- 初始化失败、超时和输出截断；
- 热重载失败保留旧工具表。

## 9. 修改证据或恢复逻辑

这类改动属于架构不变量变化，不能只做一个“ happy path ”测试：

- 当前工作单与历史工作单隔离；
- 最后修改前测试失效；
- 较早成功、最后失败；
- 有界自动修复次数；
- 串行和并行 DAG 恢复；
- 工作单 ID、Lane ID 和 attempt 保持；
- 启动恢复不重新创建 DAG；
- 产物依赖、共享资源、重复产物、自依赖、未知依赖和环；
- 固定并行窗口、单切片及总领取预算、恢复和累计耗时预算；
- 相同错误跨恢复熔断、`needs_intervention`、递归 `blocked_reason` 及恢复解除；
- 人工处理显式解除、原因审计、错误指纹重置且累计预算不清零；
- 上下文裁剪后仍至少保留一条真实用户消息，assistant 工具调用与结果不拆组；
- 旧工作库 `blocked_reason`、Evidence `payload_json` 迁移和 `plan_runtime` 持久化；旧展示文本不得反填为业务事实；
- 结构化 test／artifact／media 验收的成功、失败、路径逃逸和外部命令上限；测试命令比较只读结构化载荷，覆盖退出码、JSON 等价形式、不同参数和无载荷反例；
- 规划器与一次 JSON 修复必须给出 test 的 program／args 及其他验收必填字段；切片执行提示与失败反馈必须要求在当前工作单按精确参数运行，并保持为最后一次项目测试；
- 真实模型端到端复验；
- `cargo test`、`go test ./...`、npm `test` / `test:unit` / `test:integration`、`python -m pytest` / `pytest` 的命令白名单与 Evidence 分类必须共用 `src/tool/test_command.rs` 的判定，新增测试接缝时同步验证可执行性和证据有效性。工作区内 Python `.py` 脚本只作为经审批的工程入口，最长运行 300 秒，不得加入该测试判定；新增此类入口时必须覆盖真实执行、缺失文件、绝对路径、`..` 和 symlink 逃逸。

同步更新 `docs/execution-and-evidence.md` 和 `docs/decisions.md`。

## 10. 提交流程

每次提交前：

1. 格式化并运行完整测试和 Clippy；
2. 检查真实行为、日志和错误文本，不把模型自述作为验证；
3. 按[文档维护规则](maintenance.md)更新 README 和对应设计文档；
4. 运行 `git diff --check`，检查工作区只包含本任务文件；
5. 提交信息说明实际行为变化，提交后核对状态。


## 11. 发布构建与测试隔离

`src/**` 内的单元测试、Mock 和测试专用辅助逻辑必须位于 `#[cfg(test)]` 下；集成测试位于 `tests/**`。`cargo build` 和 `cargo build --release` 不会编译这些测试模块，只有 `cargo test` 才会包含它们。不要以“发布时剔除源码目录”替代正确的条件编译隔离。

发布前运行：

```bash
python3 scripts/check_release.py
```

脚本会执行 `cargo build --release`，并检查二进制中是否出现已知测试专用符号。该检查用于发现测试隔离被意外破坏，不能替代完整测试和人工审查。

`src/tool/test_command.rs` 等名称中带 test 的文件可能是生产代码，判断依据应是它是否被正常执行路径依赖，而不是文件名。


## 12. 生命周期与发布测试

安装、服务、更新相关代码位于 `src/lifecycle/`，主 Session 已迁入库模块 `src/session.rs`，`src/bin/genomed.rs` 只是服务入口，不复制执行逻辑。

```bash
cargo test --locked lifecycle:: -- --test-threads=1
cargo test --locked --test lifecycle_e2e -- --test-threads=1
scripts/package_release.sh v0.1.7
scripts/verify_installed_service.sh /absolute/path/to/runbook.json
```

`tests/lifecycle_e2e.rs` 使用真实二进制和临时目录验证服务 Socket、SSE 流式模型事件、会话命令、客户端断开后后台续跑、跨 Session 结果写回、失败留痕、daemon 失败请求及全部 HTTP 尝试入账、launchd plist、正常更新、手动回滚和损坏包自动恢复，不访问真实模型。编排测试覆盖只读结构化规划、规划持久化、执行不重复规划、截断后一次修复和连续无效拒绝；配置与项目测试覆盖 Session 工作区映射及扫描超时；工具测试还覆盖同名文件在不同工作区独立读取、快照不会修改原工具根目录，以及审批等待不会被普通工具超时提前取消。启动恢复还覆盖 accepted 提案尚未形成 Lane 的反例。launchd 测试通过隔离目录与虚假 `launchctl` 验证命令和文件，不操作用户真实服务。MCP HTTP 测试服务器的 SSE keepalive 使用间隔等待以降低资源占用；本地初始化预算为 30 秒，覆盖完整套件并发调度下的慢启动，两个用例仍并行执行且验收断言保持不变。

`scripts/verify_installed_service.sh` 是发布后的实机验收入口：等待真实 launchd 健康状态，只审批指定 Runbook ID，执行服务测试并复核 doctor；修改服务启动、审批 broker 或 Runbook 服务路径后必须在安装环境运行，不能只依赖隔离单元测试。每次运行都在 `acceptance/` 下保存结构化摘要、退出码、Runbook 输出和脱敏日志，形成可追溯的发布证据。

Runbook 实现位于 `src/runbook.rs`、`src/tool/run_runbook.rs`，恢复记录位于 `runbook_runs` / `runbook_steps`。`genome runbook <清单文件>` 通过 DaemonRequest 直接复用同一执行器，不经过模型；`--local` 则不经过服务，使用同一执行器和人工审批。修改执行或沙箱规则时，必须覆盖真实 Seatbelt 多步执行、一次审批、敏感日志脱敏、成功步骤跳过、失败步骤恢复、越界写入、未声明网络、无 Seatbelt 明确失败、`say` 宿主 TTS 适配器的真实音频、pytest 只读祖先目录元数据且不能加载工作区外 `conftest.py`、解释器符号链接与真实路径的祖先元数据规则，以及最后一步 pytest 的 `test_success` / `test_failure` 分类。

本地 Release 包安装与更新方法见[安装、服务与更新](installation.md)。修改包结构时必须同步打包脚本、安装器、更新器、端到端测试和安装文档。修改 PATH 安装逻辑时，还需用临时 HOME 和真实 Release 包验证重复安装、非交互 zsh 的 Genome 与 Homebrew 路径，不得只做字符串检查。

## 13. 请求效率与缓存测量

请求测量位于 `src/efficiency.rs`，Provider 通过 `ModelMeasured`、`ModelAttempt`、`ModelFailed` 和 `WorkItem` 事件携带真实指标，`ExecutionReport` 统一汇总，`src/execution.rs` 在 Orchestrator 边界负责收集和单次提交，WorkStore 在 `src/work/efficiency.rs` 中持久化。流式请求通过 `stream_options.include_usage` 请求 Token；协议回退、普通重试和最终 usage 都有单元测试。新增指标必须先明确字段是否可为空，服务商没有返回缓存明细时不得写成 0。

修改请求布局时，必须覆盖时间变化、历史增长、工具调用配对、角色归属和旧报告兼容反例。`genome report efficiency` 使用真实工作库只读聚合，不接受硬编码示例。实机验证应检查服务商返回的缓存字段是否进入账本，而不是把前缀指纹当作缓存命中证明。

## 14. 持续集成

`.github/workflows/ci.yml` 中的 `quality` 工作流在 push 和 pull request 时执行：

1. `cargo fmt --check`；
2. 按 `tool`、`orchestrator` 和其他库模块，以及二进制、生命周期端到端、MCP 和测试发现分别检查，便于直接定位失败目标；其余库测试按顶层模块循环执行，失败时通过 GitHub 注解报告模块名和从真实测试输出中提取的失败用例名；
3. `cargo clippy --all-targets -- -D warnings`；
4. `cargo test --test documentation`；
5. `python3 scripts/check_release.py`；
6. `git diff --check`。

CI 使用 Ubuntu，并安装 Rust stable、Go、Node.js 和 ripgrep，以覆盖 Go、npm 的真实项目命令测试。默认测试不会访问真实模型服务，也不应在工作流中加入 `--ignored` 测试或模型密钥。

修改本地质量门禁时，必须在同一提交中同步 CI 工作流和 `tests/documentation.rs` 的结构检查，避免本地与 CI 规则漂移。

## 15. 双速评测与证据归档

完整任务矩阵、指标口径和限制见[评测方法与任务集](evaluation.md)。`scripts/run_evaluation.py` 默认只运行离线门禁；只有显式传入 `--suite real` 或 `--suite all` 才访问真实模型。每个真实测试通过 `tests/common/mod.rs` 在退出时归档 WorkStore，失败也会保留已经发生的请求成本。

```bash
python3 scripts/run_evaluation.py --suite offline
python3 scripts/run_evaluation.py --suite all --release v0.4.9
```

采集器输出 `results.json`、原始 `summary.md`、逐场景日志和数据库。它不会生成统计优效或非劣效结论；跨版本比较必须保持任务、模型、验证器和运行轮次一致。

## 16. loopback 只读网关测试

实现位于 `src/lifecycle/access.rs` 和 `src/lifecycle/daemon/read_api.rs`；前者只做 HTTP 安全与协议适配，后者只从 genomed 事实生成有界摘要。WorkStore 的 keyset 查询位于 `work/lanes.rs` 与 `work/evidence.rs`，Session 事件续拉位于 `session.rs`。

```bash
cargo test --locked --test lifecycle_e2e loopback_ -- --test-threads=1 --nocapture
```

真实集成测试使用临时 genomed、独立 loopback 端口和本地 WorkStore，不访问真实模型。覆盖未认证拒绝、协议协商、Session 多页与事件续拉、Lane／工作单／Evidence 游标、非法参数、日志元数据、POST 405、doctor 网关检查，以及独立低额度实例的 429。配置测试还覆盖缺失／短 token、非 loopback 绑定、配置编辑保留和 token 不进入摘要。不要把只读接口测试写成远程执行或手机验收。

## 17. iOS 与 STCP 验证

原生客户端位于 `apps/genome-ios/`。Swift 核心测试直接编译真实模型、HTTP 客户端、NodeStore 和配置持久化，不依赖模拟器：

```bash
xcrun swiftc -swift-version 5 -o .agent/ios-tests/core \
  apps/genome-ios/Genome/Models.swift \
  apps/genome-ios/Genome/NodeClient.swift \
  apps/genome-ios/Genome/NodeClient+Artifacts.swift \
  apps/genome-ios/Genome/NodeStore.swift \
  apps/genome-ios/Genome/Persistence.swift \
  apps/genome-ios/Genome/LanePresentation.swift \
  apps/genome-ios/Genome/ArtifactSaver.swift \
  apps/genome-ios/Genome/FrpVisitor.swift \
  apps/genome-ios/Genome/AppModel.swift \
  apps/genome-ios/Genome/TaskDetailModel.swift \
  apps/genome-ios/Tests/CoreTests.swift
.agent/ios-tests/core
```

Go visitor 在 `apps/genome-ios/frp-mobile/` 运行 `go test -tags noweb ./...`。生成 XCFramework 需要项目隔离的 GoMobile／gobind 工具，并使用 `-tags noweb`；App 的 Xcode 构建设置按 SDK 选择模拟器或设备框架，并链接 `libresolv`。生成的框架和 `.ios-build/` 不入库。

`python3 scripts/test_stcp_local.py` 创建任务自有的 frps、mini1 frpc 代理和宿主 Go visitor，通过真实 `/v1/status` 验收并清理进程。它使用测试 SSH 反向端口解决两端 loopback 的可达性，不把 SSH 或 Tailscale 当作 App 的组网方案。该脚本不包含真机 UI、后台或功耗验收。

CI 的 `quality` 增加 Go visitor 测试，`ios-core` 在 macOS 上运行 Swift 核心测试。真实模拟器／真机预览仍需要匹配 Xcode 的 CoreSimulator 和已安装 runtime。

`apps/genome-ios/GenomeUITests/NodeFlowUITests.swift` 是真实节点 UI 验收，工程中对应 `GenomeUITests` target。测试实际填写节点、frps 和 STCP visitor，点击保存，并等待真实同步或把界面错误作为失败输出。独立凭据通过 `app.launchEnvironment` 传给 DEBUG 构建，由 `NodeSettingsView` 中编译期隔离的测试接缝预填；Release 不包含该行为。运行前通过本机 `.xctestplan` 的 `defaultOptions.environmentVariableEntries` 注入 `GENOME_TEST_GATEWAY`、`GENOME_TEST_FRPC_SECRET` 和 `GENOME_TEST_FRPS_TOKEN`；测试计划和含绝对路径的用户 scheme 均留在忽略目录，不入库、不打印秘密。缺少变量必须失败，不得跳过。

```bash
xcodebuild -project apps/genome-ios/Genome.xcodeproj \
  -scheme GenomeAcceptance \
  -destination 'platform=iOS Simulator,id=<任务自有模拟器 UDID>' \
  test
```

普通字段按实际旧值清空。安全字段在本机 iOS 27 模拟器上的逐字输入、剪贴板与快捷键均出现过间歇失败，因此可重复回归使用 DEBUG 预填，不把该路径作为键盘输入证据，也不把掩码字符数当作 token 内容。测试结束后还要观察真实界面；`TEST SUCCEEDED`、进程启动回执和截图文件存在本身都不是节点连接证据。主界面必须同时呈现 `NodeStore.phase.failed` 的错误，不能把请求失败隐藏成空闲状态。

生命周期验收可用 `-only-testing:GenomeUITests/NodeFlowUITests/testForegroundBackgroundRefresh` 单独运行；它通过 `XCUIDevice.home` 实际进入后台，再激活并比较刷新前后的更新时间。frpc 重启验收先重启 mini1 的 `ai.genome.frpc` 用户服务，再单独运行 `testRefreshSavedRealNode`；它验证重新启动 App 后的连接和刷新，不应写成 App 驻留期间的无缝恢复。没有真实 iPhone 时，不得把这两个模拟器结果扩展成真机、锁屏或功耗结论。

多节点核心测试分别位于 iOS `Tests/CoreTests.swift` 与 Android `:core` 的 `NodeRegistryTest.kt`，覆盖迁移、多节点持久化、显式选择及 `serverName`／visitor 端口冲突。真实双节点 UI 验收分别为 iOS `testSecondRealNodeAndSwitchBack` 和 Android `registersSecondRealNodeAndSwitchesBothWays`：第二节点必须是独立隔离的真实 genomed 与 frpc 代理，核对其 `local-test-model`，提交后等待真实待确认提案，再用同一 ID 重复调用并比较原提案，最后切回 mini1。第二节点秘密使用独立测试参数或 `GENOME_TEST_LOCAL_*` 注入，不写入源码。受控 SSE 只负责确定性地生成提案，不代替真实节点或证明模型质量。

节点命令测试包括 `work::commands::` 和 `cargo test --locked --test lifecycle_e2e command_submission_ -- --test-threads=1`。覆盖默认关闭、原子登记、相同 ID 不重复调用模型、目标冲突 409、状态查询、原提案返回、服务中断后失败且不重放。新增并发时序测试应使用 `tokio::sync::Barrier` 等确定性同步，不用短睡眠碰运气。

远程审批核心测试为 `lifecycle::tests::remote_approval_binds_content_and_never_repeats_a_decision`，提案核心测试为 `remote_proposal_binds_current_hash_and_never_repeats_decision`。真实双节点用例沿用 `testSecondRealNodeAndSwitchBack`／`registersSecondRealNodeAndSwitchesBothWays`：测试编排不再用电脑端 `chat 确认`，而是先以错误提案哈希验证拒绝，再由手机确认当前提案；受控模型随后请求真实 `write_file`，双端先验证错误工具哈希被拒绝，再批准并验证重复裁决失败。任务规划包含 `outputs = ["remote-approval.txt"]` 和结构化 `artifact` 验收，宿主根据实际文件生成 `acceptance_success` 后，双端从 Lane 展开产物页、下载并复核内容。最终必须查询原命令为 `succeeded`，不能只验证提案按钮消失。测试不手工插入成功 Evidence，也不证明外部模型质量。

设备凭据测试为 `cargo test --locked gateway_access:: --lib` 和 `lifecycle::access::tests::`：覆盖签发、哈希落盘、列表不泄露、单设备吊销、重新签发、owner 轮换、非法 ID，以及“目标设备失效而 owner 和其他设备不受影响”。双端核心测试覆盖 401 的吊销提示。mini1 实机验收应使用独立探测设备完成“签发成功 → 吊销后 401”，同时确认 owner 与正式设备仍可用；不得为了测试吊销用户正在使用的正式设备。

时间线与继续任务测试包括 `work::lanes::tests::lane_message_events_resume_by_sequence` 和 `explicit_lane_follow_up_keeps_confirmation_and_target`：覆盖序号续页、`has_more`、显式目标、补充内容、确认后原 Lane 执行。双端核心测试覆盖 Lane 事件解码、继续请求中的 `lane_id`、新旧节点能力门控与状态清理；超过 100 页必须明确失败。真实双节点验收在原有闭环后打开详情、读取真实消息、提交“不再修改文件”的补充要求，确认 `continue_lane` 提案并等待第二个命令 `succeeded`；同 ID 同 Lane 重试返回原提案，改绑其他 Lane 必须冲突。不能只检查输入框或提交回执。

追问恢复另有双端逻辑与设备侧回归。Android `FollowUpDraftTest` 在真实 SharedPreferences 上注入一次确定性网络失败，关闭并重开详情后恢复原命令 ID，重试成功且受理后清除；iOS `testFollowUpPersistence` 直接覆盖 AppModel 与 UserDefaults 的同一流程。该错误注入不冒充物理断网或长期后台证据。

## 18. Android 与双端设计验证

Android 工程位于 `apps/genome-android/`，使用 Kotlin、Compose、OkHttp 和 GoMobile AAR。`:core` 是不依赖 Android 设备或 AAR 的 JVM 模块，运行 `./gradlew :core:test --no-daemon` 即可验证真实 HTTP、模型、分页、游标和配置校验。完整 APK 通过共享 `native-build.sh` 构建，使用 JDK 21、SDK 35 和 Build Tools 35.0.1。

双端颜色、间距、圆角和组件尺寸以 `apps/design-tokens.json` 为基线；文档测试同时检查 iOS／Android 实现数值，防止漂移。CI 的 `android-core` 在 Ubuntu 上使用 JDK 21 运行 JVM 核心测试。

设备验收优先使用任务自有的 Android 模拟器；实体手机必须由用户明确指定。本次用户指定 ZTE A2023P 后，使用 `app/src/androidTest/.../NodeFlowTest.kt` 驱动真实 Compose 控件，避免键盘遮挡下的坐标误点。测试通过 instrumentation 参数读取网关 token、STCP secretKey 和 frps token，输出不得打印这些值。构建测试 APK 后使用 `adb -s <序列号> install` 和 `am instrument` 显式限定设备，不使用会安装到所有设备的 Gradle install 任务。

`PortConflictTest.kt` 在 ZTE 上真实占用 `127.0.0.1:28080`，验证 App 显示“连接需要处理”，释放端口后通过“重试连接”恢复同步。切网测试关闭并恢复蜂窝数据，保留失败状态和后续更新时间的证据。飞行模式广播若被厂商系统拒绝，不得把该路径冒充已验证。

APK 构建、截图文件存在和启动回执都不能替代界面观察与交互。锁屏、前后台、frpc 重启、切网、长期后台、图标视觉和功耗分别记录。

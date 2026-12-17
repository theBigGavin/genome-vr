# 配置设计

## 1. 唯一入口

应用通过 `AppPaths::load_config()` 或源码测试中的 `Config::load()` 固定加载三层：

```text
config.base.toml → config.advance.toml → config.extends.toml
```

- `config.base.toml`：必须存在，入库或由 Release 安装到 `GENOME_HOME/config/`，不放密钥；
- `config.advance.toml`：必须存在，入库或由 Release 安装，描述高级编排和内置 Lane；
- `config.extends.toml`：可选，本地文件，包含模型、密钥和项目扩展，不提交到 Git。

源码运行时三层仍位于项目根目录；安装运行时三层统一位于 `GENOME_HOME/config/`。早期安装放在 `GENOME_HOME/config.extends.toml` 的本地扩展会在加载或安装时自动移动到 `GENOME_HOME/config/config.extends.toml`，不会同时加载两个入口。设置 `GENOME_HOME` 会显式选择安装模式。无论目录如何变化，都没有第四层配置、独立示例入口或递归继承指令。配置中的旧继承指令会被明确拒绝，避免同一设置从多个位置隐式生效。

## 2. 合并规则

1. 按固定顺序读取；
2. TOML 表递归合并；
3. 标量由后层覆盖；
4. 数组由后层整体替换，不做隐式追加；
5. 合并后再反序列化并校验必填项、限额和角色配置。

数组覆盖尤其影响 `tools.builtin`、`skills.paths`、`mcp.servers`、Lane 的 `skills` 和 `mcp`。如果项目需要完整 MCP 列表，应在本地扩展中明确写出。

## 3. 最小本地配置

base 已包含非秘密的默认模型服务、模型名和限额，本地通常只需提供密钥：

```toml
[model]
api_key = "replace-with-your-api-key"
```

如需更换 OpenAI 兼容服务，可在同一节覆盖 `base_url` 和 `model`。缺少模型字段时，错误信息会指向 `config.extends.toml`。`api_key` 不实现 `Debug` 输出，避免被意外打印。

安装版可执行 `genome config` 打开交互向导。向导支持默认服务、OpenAI 和自定义 OpenAI 兼容服务，依次配置地址、模型、API Key、`max_tokens`、`max_steps`、`max_tool_calls`、`max_context_chars` 和模型内容日志开关，展示脱敏摘要后原子保存，并可立即检查模型连通性。`genome config edit` 保留现有值，留空 API Key 表示不修改；编辑前会在 `backups/` 创建备份。

`genome config show` 查看三层合并后的生效值和配置路径，但隐藏 API Key 与 MCP 密钥。非交互环境可执行 `genome config init`，它读取 base 的模型默认值、写入本地扩展并设置 `0600` 权限；已有本地扩展时拒绝覆盖。`--base-url`、`--model` 和 `--api-key` 可用于显式配置，密钥也可通过 `GENOME_API_KEY` 提供。

## 4. 基础层

`config.base.toml` 负责模型及工具的稳定默认值：

```toml
[model]
base_url = "https://your-openai-compatible-endpoint/v1"
model = "your-model-name"
max_tokens = 4096
max_steps = 16
max_tool_calls = 32
max_context_chars = 24000
compact_tool_results = true
request_timeout_ms = 180000

[tools]
builtin = ["read_file", "list_dir", "write_file", "patch_file", "run_command", "run_runbook", "search_text", "load_skill"]

[skills]
enabled = true
paths = ["skills"]
```

入库配置只包含非秘密端点和模型名，不包含 `api_key`。这些值都可以由本地扩展覆盖，限额必须大于零。`model.max_context_chars` 是单次请求的软字符预算，默认 24000；超限后由 Context Compiler 压缩旧工具结果，但不保证精确 Token 数。`model.compact_tool_results` 默认 `true`；设为 `false` 时仍保留预算和工具配对，但不生成压缩引用。`model.request_timeout_ms` 是单次 HTTP 请求超时，默认 180000ms；它不会改变整体模型步骤和重试上限，配置向导会显示并允许调整这些值。

### 模型内容日志

```toml
[logging]
model_content = false
```

`logging.model_content` 默认 `false`。关闭时，模型日志只记录请求与回答的消息数、字符量、工具数、推理长度和 SHA-256 指纹，不写入提示词全文、工具定义全文、回答全文或推理增量。显式设为 `true` 后，相应 DEBUG 日志才会记录这些内容；其中可能包含源码、密钥或其他敏感信息，应只在明确接受风险并完成日志保护后开启。

该开关与 `RUST_LOG` 是两个独立维度：前者决定内容是否进入日志，后者决定哪些级别的日志实际输出。`genome config` / `genome config edit` 会展示并允许修改此开关，`genome config show` 显示生效值。关闭内容日志不会删除 Session 对话、WorkStore 任务事实或既有日志，也不是匿名化机制。

### 命名模型与角色路由

可在任意层声明命名 profile，并在本地扩展中绑定执行角色：

```toml
[models.fast]
model = "fast-model"
max_context_chars = 12000

[models.strong]
base_url = "https://strong.example/v1"
api_key = "replace-with-your-key"
model = "strong-model"
max_steps = 8
max_context_chars = 64000

[routing]
main = "fast"
planning = "strong"
worker = "fast"
verifier = "strong"
```

profile 省略的字段继承默认模型，包括端点、密钥、代理和限额。`main` 覆盖路由、讨论、确认与直接回答，`planning` 覆盖结构化规划，`worker` 覆盖 Lane，`verifier` 覆盖结果复核；省略角色则使用默认模型。相同 profile 在多个角色间复用客户端。未定义 profile、空模型／密钥／地址或零值限额会在启动时拒绝，不静默降级。模型编辑只替换本地 `model`、`proxy` 和 `logging` 表，保留 profiles、routing 及其他扩展。

## 5. 高级编排层

```toml
[orchestration]
vertical_slicing = true
```

`vertical_slicing` 控制确认后是否进入垂直切片规划。Lane 默认角色为 `worker`，默认类型为 `default`。

## 6. Lane 类型与角色

```toml
[lanes.review]
role = "review"
skills = ["code-review"]
mcp = []
```

内置角色为：

| `role` | 用途 |
|---|---|
| `worker` | 通用工程执行 |
| `research` | 调研型执行 |
| `review` | 证据驱动的代码审查 |

Lane 类型名是配置键，规划器通过 `available_lane_types` 看到当前类型目录。`default` 始终存在，旧合同未写 `lane_type` 时也使用它。

### 自定义角色正文

```toml
[lanes.docs]
role = "research"
prompt = "你是 Genome 的项目文档调研智能体，只依据真实项目文件形成回答。"
skills = ["research"]
mcp = []
```

`prompt` 只替换角色开场。目标、目标版本、Skill 目录、项目模型和证据要求仍由宿主注入，防止自定义角色绕过工程约束。空字符串会在加载时拒绝，省略则使用内置角色。

## 7. Skill 能力

```toml
[skills]
enabled = true
paths = ["skills"]
```

每个 Skill 是目录下的 `SKILL.md`，包含 YAML frontmatter 和正文。`invocation` 或 `disable-model-invocation` 控制模型是否可调用。

Lane 级规则：

| 配置 | 含义 |
|---|---|
| 不写 `skills` | 继承全局 Skill 注册表 |
| `skills = ["research"]` | 只暴露指定 Skill |
| `skills = []` | 禁用该 Lane 的 Skill |

限制同时作用于宿主自动注入、目录展示和模型主动 `load_skill`。配置不存在的 Skill 会在执行该 Lane 时明确失败。

## 8. MCP 能力

本地扩展可声明 stdio 或 Streamable HTTP Server：

```toml
[[mcp.servers]]
name = "remote"
transport = "http"
url = "http://127.0.0.1:8000/mcp"
bearer_token = "replace-with-your-token"
enabled = false
approval = "ask"
tools = []
request_timeout_ms = 10000
max_output_chars = 12000
```

- `enabled` 控制是否连接；
- `approval = allow / ask / deny` 控制调用审批；
- `tools = []` 在 Server 级表示允许发现全部工具，非空时是指定白名单；
- 模型看到的工具名为 `mcp__<server>__<tool>`。

Lane 级 `mcp` 是 Server 名称白名单：省略表示继承，`mcp = ["remote"]` 只开放指定 Server，`mcp = []` 禁用 MCP。内置工具不受该字段影响。

`localhost` 和 loopback IP 的 HTTP MCP 使用独立直连客户端，不初始化系统代理；远程 MCP 保持原系统代理行为。rmcp 的 reqwest 0.13 客户端通过 `reqwest_mcp` 别名显式匹配，不能与主模型客户端的 reqwest 0.12 混用。

## 9. 模型代理

`[proxy]` 显式控制模型请求的网络代理，不改变 GitHub Release 更新或 MCP 的代理行为：

```toml
[proxy]
mode = "system"
# url = "http://127.0.0.1:7890"
no_proxy = [
  "localhost",
  ".local",
  "127.0.0.0/8",
  "10.0.0.0/8",
  "172.16.0.0/12",
  "192.168.0.0/16",
  "169.254.0.0/16",
  "::1/128",
  "fe80::/10",
]
```

- `mode = "system"`：使用系统代理，命中 `no_proxy` 的模型地址直连；
- `mode = "off"`：所有模型请求直连，不读取系统代理；
- `mode = "url"`：使用 `url` 指定的 HTTP／HTTPS 代理，命中 `no_proxy` 的地址仍直连；
- `no_proxy` 支持精确 host、以点开头的域名后缀和 IPv4／IPv6 CIDR，空数组表示没有例外；
- 配置向导可修改模式、代理地址和绕过列表，`config show` 会显示生效值并隐藏代理 URL 中的认证信息。

## 10. 安全与本地文件

`run_command` 开放受控 Cargo 命令、只读 Git 操作，以及 `go build` / `go test` / `go vet`、只读 `gofmt -l`、`npm test` / `npm run test`（含 unit/integration 脚本）和 `python -m pytest` / `pytest`。此外，经真实用户审批后，`python` / `python3` 可运行当前工作区内已存在的 `.py` 入口文件及其参数，进程默认 30 秒、最长 300 秒；入口不得是绝对路径或包含 `..`，canonicalize 后的文件及 symlink 目标必须仍位于工作区。`python -c`、非 pytest 的 `python -m` 和 Shell 命令仍被拒绝。Python 脚本不是结构化测试命令，不能借脚本中的测试文本产生成功 Evidence。命令白名单与 Evidence 继续共用 `src/tool/test_command.rs` 的测试判定。审批型写入、补丁和命令工具使用与审批 broker 一致的 600 秒等待上限，普通工具仍使用默认 10 秒超时，避免人工审批尚未完成就被工具超时取消。

`run_runbook` 接收结构化 `id`、`goal` 和最多 16 个步骤，每个步骤包含 argv、超时、声明写入、`host:port` 网络白名单和环境变量。整份清单只审批一次，默认清空环境，审批文本和日志对敏感变量脱敏。macOS 使用 `sandbox-exec` 与 `system.sb`，默认拒绝，开放必要进程与系统只读、工作区及 `/private/tmp` 写入、显式网络端点；解释器真实路径的父目录按需只读开放。工作区祖先目录，以及解释器原始链接与真实路径的祖先目录，仅开放 `file-read-metadata`，供 pytest 和解释器 `realpath` 完成检查，不因此开放祖先目录中的文件内容。其他系统没有 Seatbelt 时明确失败，不降级为非沙箱执行。单步最长 600 秒，总预算最长 3600 秒。运行清单哈希、步骤状态、attempt、退出码、耗时和脱敏日志路径存入 `runbook_runs` / `runbook_steps`，相同 ID 只恢复失败步骤，修改清单必须使用新 ID。最后一步为标准项目测试时，Runbook 整体成功才产生 `test_success`。`genome runbook <清单文件>` 直接通过本地服务执行同一路径，不调用模型；追加 `--local` 时不经过服务，复用同一执行器、工作库和人工审批。macOS `say` 的 Speech Synthesis 扩展与 Seatbelt 不兼容，因此仅 `say` 作为经审批的宿主 TTS 适配器运行，保留环境清空、参数白名单和超时；其他步骤继续在 Seatbelt 中执行，不扩大文件或网络权限。

`.gitignore` 忽略 `config.extends.toml`，本地密钥不得写入入库的 base 或 advance。配置文件权限、环境变量密钥注入或 Secret Manager 可作为后续增强，但不能以文档承诺代替实际实现。

## 11. 工作区与规划

```toml
[workspace]
root = ""
scan_timeout_ms = 5000

[workspace.roots]
default = "/path/to/your/project"
```

- `root` 为默认工作区；空值在源码模式使用当前项目目录，在安装模式使用 `GENOME_HOME/workspace`；
- `roots` 以 Session ID 为键，可覆盖该 Session 的工作区，切换或新建 Session 会同步切换 Orchestrator、内置工具和后台执行器的工作区；不同执行器使用独立工具实例，不共享或互相改写根目录；
- 相对路径解析到上述默认根目录，绝对路径直接使用；
- `scan_timeout_ms` 必须大于零。项目扫描在独立阻塞线程中执行，超时后当前任务明确失败，不会永久占用 `background_active`；操作系统目录调用不能被安全强杀，因此不承诺底层 I/O 被强制取消。

启用 `vertical_slicing` 时，新任务在确认前生成结构化 `TaskPlan`，包含任务类型、事实、未决问题、能力缺口、备选方案、选定路径、切片、风险、自然语言预算和数值 `execution_budget`。切片同时保留散文说明与产物输入输出、独占资源、结构化验收、重试及失败策略。规划只开放 `read_file`、`list_dir`、`search_text` 和无副作用的 `probe_capability`，不开放写文件、命令执行或未知副作用的 MCP。规划原始 JSON 作为 Discussion 笔记保存并参与目标版本哈希，执行直接采用已确认切片，不重复调用规划模型；讨论后会更新规划，旧提案没有结构化笔记时保留原有一次性切片规划路径。无效或截断的规划 JSON 最多进行一次紧凑修复，修复请求包含实际解析或宿主校验错误、受支持测试形式及 `inputs`／`outputs` 禁交集要求；修复后仍无效则明确失败，不静默退化为单切片。校验错误包含具体的非法测试程序和参数，便于定位。预算默认值、硬上限、并行窗口、熔断及结构化验收见[执行、恢复与证据](execution-and-evidence.md)。

能力过滤不是操作系统沙箱。文件路径 canonicalize 检查、命令白名单和 TUI 审批共同构成应用层边界；执行不受信任项目时仍应使用操作系统级隔离。

## 12. loopback 节点网关

`[gateway]` 控制可选的节点 HTTP 接口，默认 `enabled = false`，不监听 TCP。`bind` 只接受数字 loopback `IP:端口`，默认 `127.0.0.1:18080`；启用时必须在本地扩展中设置至少 16 字符的独立 `auth_token`，不得写入入库配置。

`request_timeout_ms`、`requests_per_second`、`burst` 和 `command_timeout_ms` 必须大于零；`max_page_size` 必须在 1–500，默认 100。`command_submission` 默认 `false`，只有显式 `true` 才允许当前 Session 的定向任务提交与命令状态查询。`remote_approval` 也默认 `false`，独立控制审批详情和裁决，不继承提交开关。`artifact_download` 默认 `false`，独立控制真实验收产物下载；`artifact_max_bytes` 默认 16 MiB，允许 1 字节至 64 MiB，超限文件拒绝读取。`command_timeout_ms` 独立控制命令路由，默认 600,000 ms；普通读取仍使用 `request_timeout_ms`。HTTP 命令超时不等于节点取消，客户端用同一 ID 查询或重试。

`[gateway.clients.<设备 ID>]` 保存设备凭据的 SHA-256 哈希、`issued_at`、`revoked` 和可选 `revoked_at`。使用 `genome gateway issue <设备 ID>` 签发、`revoke` 吊销、`list` 查看状态；`rotate-owner` 只轮换本机管理 token，不影响设备。命令自动备份并校验配置，若服务正在运行会重启加载新凭据。不要把 owner token 配到手机上。

模型配置向导会保留该表，`config show` 显示生效值、提交／审批／产物开关、产物大小上限、设备有效／吊销数量和两类超时，token 与哈希只显示“已配置（隐藏）”或不展示。手工修改后需要重启服务，doctor 会检查已启用网关的真实认证读取。

完整端点、命令幂等、游标、错误、摘要裁剪和安全边界见[loopback 节点接口](access.md)。

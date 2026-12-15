# 安装、服务与更新

本文描述 Genome 的真实发布和运维路径。源码开发与安装运行使用相同的 Orchestrator、WorkStore、工具和审批边界，不存在只报告状态的假服务。

## 1. 安装包内容

`scripts/package_release.sh` 生成当前 macOS 架构的 tar.gz：

```bash
scripts/package_release.sh v0.1.7
```

产物位于 `dist/`：

```text
bin/genome-vr
bin/genomed
config/config.base.toml
config/config.advance.toml
skills/
README.md
```

同时生成 `SHA256SUMS`。GitHub Actions 的 `release` 工作流在推送 `v*` 标签时分别使用 `macos-26`（Apple Silicon）和 `macos-15-intel`（Intel）构建安装包，运行默认测试，汇总校验文件并创建 Release。

配置仓库变量 `MACOS_SIGNING_ENABLED=true` 以及相应 Apple 证书、公证密钥后，工作流还会执行 codesign 和 notarytool。未配置签名凭据的包只有 SHA256 完整性校验，不能声称已经 Apple 签名或公证。

本机已安装 Developer ID 证书时，可直接使用同一脚本签名和公证：

```bash
# 先在钥匙串中保存公证凭证，不要把密码写入脚本或 Git。
xcrun notarytool store-credentials "genome-notary" \
  --apple-id "你的 Apple ID" --team-id "你的 Team ID" --password "你的 App 专用密码"

CODESIGN_IDENTITY="Developer ID Application: 你的团队" \
NOTARY_PROFILE="genome-notary" \
scripts/package_release.sh v0.1.7
```

脚本先验证代码签名，再将相同内容打成临时 ZIP 提交公证，并用 `spctl` 验证。公证 ZIP 不会混入 Release 资产；最终下载包仍为 tar.gz。只设置 `CODESIGN_IDENTITY` 时会明确警告“已签名但未公证”。

## 2. 在线安装

正式发布后，全新 Mac 可执行：

```bash
curl -fsSL https://raw.githubusercontent.com/theBigGavin/genome-vr/master/scripts/install.sh | bash
```

指定版本或 fork：

```bash
export GENOME_VERSION=v0.1.7
export GENOME_REPOSITORY=owner/repository
curl -fsSL https://raw.githubusercontent.com/$GENOME_REPOSITORY/master/scripts/install.sh | bash
```

安装器识别当前 CPU，使用 HTTP/1.1 和有界重试下载对应包并验证 SHA256，安装程序、默认配置和 Skills。首次安装会引导输入 API Key；非交互环境应先设置 `GENOME_API_KEY`。

安装器在程序落盘后立即把 `GENOME_PREFIX/bin` 和当前架构的 Homebrew `bin` 写入 PATH 配置，后续模型或服务失败不会跳过这一步。zsh 使用 `~/.zshenv` 覆盖非交互与自动化环境，同时使用 `~/.zprofile` 和 `~/.zshrc` 覆盖交互环境；bash 使用 `~/.bash_profile` 和 `~/.bashrc`，其他 shell 使用 `~/.profile`。Apple Silicon 的 Homebrew 路径为 `/opt/homebrew/bin`，Intel 为 `/usr/local/bin`。配置使用 `Genome PATH` 标记块，重复安装不会重复追加；设置 `GENOME_NO_PATH=1` 可禁止修改 shell 配置。

安装程序无法修改父 shell 的当前环境，因此安装后先执行输出中给出的 `source` 命令，或打开新终端：

```bash
source "$HOME/.zshenv"
genome doctor
```

如果不希望修改 shell 配置，也可临时执行 `export PATH="$HOME/.local/bin:$PATH"`。

## 3. 本地包安装

无需 Release 服务器即可验证同一流程：

```bash
scripts/package_release.sh v0.1.7

export GENOME_ARCHIVE="$PWD/dist/genome-v0.1.7-darwin-arm64.tar.gz"
export GENOME_CHECKSUMS="$PWD/dist/SHA256SUMS"
export GENOME_API_KEY="替换为真实密钥"
scripts/install.sh
```

Intel Mac 使用 `darwin-x86_64` 包。仅验证安装而不注册服务时设置 `GENOME_NO_SERVICE=1`。

可覆盖目录：

- `GENOME_PREFIX`：程序安装根目录，默认 `~/.local`；
- `GENOME_HOME`：数据根目录，默认 `~/Library/Application Support/Genome`。

重复安装不会覆盖已有的 `config/config.extends.toml`。早期位于 `Genome/config.extends.toml` 的文件会在安装或加载时自动迁移到统一 `config/` 目录，保留模型和密钥配置。

## 4. 安装目录与配置

```text
~/.local/bin/genome-vr       # 主程序
~/.local/bin/genomed         # 服务入口
~/.local/bin/genome          # genome-vr 的命令别名

~/Library/Application Support/Genome/
  config/                    # 三层配置的统一目录
    config.base.toml         # Release 管理
    config.advance.toml      # Release 管理
    config.extends.toml      # 用户模型与密钥，升级保留
  skills/                    # Release 管理的内置 Skill
  sessions/                  # 主 Session JSONL
  .agent/                    # 工作数据库、证据与恢复状态
  logs/                      # 应用与服务日志
  run/genomed.sock           # 仅限本机的服务 Socket
  backups/                   # 更新前备份
```

安装运行仍固定按 `base → advance → extends` 合并配置。源码目录运行时保留仓库内配置，便于开发；设置 `GENOME_HOME` 会显式切换到安装目录模式。安装模式的默认工作区为 `GENOME_HOME/workspace`，可在本地扩展的 `[workspace]` 中设置 `root`，或在 `[workspace.roots]` 中按 Session ID 指定项目目录，避免把用户主目录当成项目扫描入口。

交互式配置向导：

```bash
genome config
```

向导依次引导服务类型、地址、模型、API Key、限额和单次请求超时，密钥无回显，保存前显示脱敏摘要，编辑已有配置前自动备份。可选立即执行模型连通性检查。常用配套命令：

```bash
genome config edit       # 修改现有配置，留空密钥表示保留
genome config show       # 查看生效配置，隐藏密钥
```

非交互环境使用 `config init`：

```bash
genome config init \
  --base-url "https://你的服务地址/v1" \
  --model "你的模型名"
```

API Key 从无回显输入或 `GENOME_API_KEY` 读取。配置文件会设置为 `0600`，当前仍是本地明文密钥，不要分享或提交。

## 5. Doctor

```bash
genome doctor
genome doctor --fix
genome doctor --json
genome doctor --model
genome doctor --require-service
genome doctor --offline
```

检查目录、三层配置、合并结果、配置权限、现有 WorkStore、`rg` 和服务健康状态。`--model` 会向 `/chat/completions` 发送一个最多 8 tokens 的真实推理请求，直接验证 Agent 使用的模型接口；随后通过 `/models` 检查模型目录和配置的模型 ID。默认不访问模型服务。

模型检查失败时会显示请求 URL、HTTP 状态码、服务端响应体和网络错误链。响应体最多保留 4000 字符，并隐藏 API Key。401／403 检查密钥和模型权限，404 检查 `/v1` 路径或 `/chat/completions` 兼容性，429 检查限流和额度，5xx 检查服务商及网关上游状态。HTTP 200 但缺少 `choices` 也会判定为协议不兼容。相同诊断也会出现在配置向导的连通性检查中。真实推理通过但 `/models` 失败或目录未列出模型时，只记为警告并保留目录诊断，不误判整个模型服务不可用。

`--fix` 只创建缺失目录和收紧密钥文件权限，不删除数据、不改模型配置。存在失败项时命令返回非零；`rg` 缺失和服务未运行在未强制要求服务时是警告。`--offline` 用于服务未运行时的本地验收：仍检查配置、权限和 WorkStore，但将启用的网关网络探测明确记为警告；`--model` 若同时指定仍会访问模型服务。

## 6. 后台服务

macOS 使用 `launchd`：

```bash
genome service install
genome service status
genome service stop
genome service start
genome service restart
genome service logs
genome service uninstall
```

`install` 把当前项目目录写入服务的 `WorkingDirectory`，并配置 `KeepAlive` 与异常重启间隔。重复安装会先校验 plist；服务已注册时使用新配置重启，不再重复 bootstrap。更新或安装后，doctor 会比较服务进程与当前二进制的版本，版本不一致会明确提示 `genome service restart`，避免旧进程被误报为健康。`uninstall` 只移除服务注册，不删除配置、Session 或工作数据。

服务与 TUI 使用同一执行核心，支持：

```bash
genome chat "继续刚才的任务"
genome service status
genome approvals
genome approve <请求ID> yes
genome approve <请求ID> no
genome resolve-intervention <lane_id> <处理说明>
```

`chat` 通过本地 Unix Socket 提交一轮请求并返回最终回答。需要工具审批时，服务把请求放入 broker；客户端可查询并明确批准或拒绝。十分钟无人处理、审批 ID 不存在或连接失败都不会被解释为批准。多步骤 `run_runbook` 使用同一份脱敏清单一次审批，macOS 通过 Seatbelt 限制文件和网络；其他系统不会降级为非沙箱执行。`genome runbook <清单文件>` 不经模型直接执行同一路径，在独立阻塞线程中运行，审批和其他服务请求仍可响应；客户端响应上限与审批同为 600 秒。`genome runbook <清单文件> --local` 不经过服务，复用同一工具、工作库、沙箱和人工审批，便于隔离服务故障。

发布实机验收可在源码目录执行：

```bash
scripts/verify_installed_service.sh /absolute/path/to/runbook.json
```

脚本通过 `service install` 启动或更新 launchd 服务，最多等待真实 `doctor --require-service` 健康检查通过 30 秒（旧 Socket 文件存在不代表服务已就绪），再提交指定 Runbook。它只批准详情中包含该 Runbook ID 的审批请求，不批准其他待审批项；审批请求最多等待 60 秒，最后再次检查服务健康。使用参数传入清单即表示批准这一份清单，不适用于未经审查的任意命令。

每次验收都会创建 `$GENOME_HOME/acceptance/<UTC时间>-<RunbookID>-<随机后缀>/`，保存 `acceptance.json`、初始与最终 doctor、Runbook 输出和脱敏步骤日志；成功与失败都记录退出码。摘要包含版本、Runbook ID、清单哈希和验证状态，不复制可能包含密钥的原始清单。可用 `GENOME_ACCEPTANCE_DIR` 覆盖归档根目录，目录权限为 700，文件权限为 600。

安装模式下，无参数执行 `genome` 且服务已运行时会自动附着为完整 Ratatui TUI，保留欢迎页、输入区、状态栏、滚动区、快捷键和审批界面。服务通过流式事件发送模型文本、阶段、工具事件和后台进度，支持 `/status`、`/sessions`、`/new`、`/use`、`/history`、`/approvals`、`/approve` 和 `/exit`，不会启动第二个写数据的宿主；服务未运行时仍启动本地 TUI。`/exit` 只断开客户端，不取消后台任务；后台完成或失败都会写回发起任务的 Session，状态中的 `background_active` 表示实际后台执行数。客户端输入层处理退格、中文和历史输入，未知 `/` 命令在本地报错，不会发送给模型。`chat` 用于非交互式单次请求，空输入会在客户端直接提示用法。

## 7. 更新与回滚

检查 GitHub Release：

```bash
genome update --check
```

更新到最新版或指定版本：

```bash
genome update
genome update --version v0.2.0
```

更新会下载当前平台包和 `SHA256SUMS`，验证后停止运行中的服务，备份程序、配置、Session 与工作数据库，原子替换程序和资源。原服务运行时，先启动新服务并等待真实状态就绪，再执行**新二进制的** `doctor --json --require-service`，最多用 30 秒完成服务与网关验收；原服务未运行时使用 `doctor --json --offline`，不伪装在线成功。服务启动同样采用最多 30 秒的真实状态轮询，不再依赖固定 500ms 睡眠。验收或重启失败会恢复更新前程序和数据，并尝试重启原服务；备份本身失败则不会修改现有安装。

本地包走完全相同的更新路径：

```bash
genome update \
  --archive /path/genome-v0.2.0-darwin-arm64.tar.gz \
  --checksums /path/SHA256SUMS
```

回滚到最近备份：

```bash
genome update --rollback
```

备份按时间保存在 `backups/`。当前回滚策略选择最新备份，重要数据仍应另有系统级备份。源码目录运行不会被 `update` 替换。

## 8. 故障排查顺序

```bash
genome doctor --json
genome service status
genome service logs
```

- 配置错误：检查 `config/config.extends.toml`；
- 升级后仍是旧版本：执行 `genome service restart` 和 `genome doctor --require-service`，不要重复以 root 运行 launchctl；
- 模型鉴权失败：运行 `genome doctor --model`；
- curl 正常但 Genome 返回代理 502：通过 `genome config` 检查 `[proxy]` 的 `mode`、`url` 和 `no_proxy`；默认规则包含 localhost、`.local` 和私有网段，可按需改成 `off` 或显式代理；
- 服务 Socket 不存在：检查服务是否安装、是否异常退出；
- 待审批任务：运行 `genome approvals`，不要重复提交相同任务；
- 更新失败：查看 `backups/` 和自动恢复输出，必要时执行 `genome update --rollback`。

## 9. 可选 loopback 只读网关

默认安装不监听 TCP。需要本机工具或后续 STCP 节点通道时，在 `config/config.extends.toml` 配置 `[gateway]`，设置 `enabled = true`、loopback `bind` 和独立 `auth_token`，然后执行：

```bash
genome service restart
genome doctor --require-service
genome config show
```

doctor 在启用状态下使用 Bearer 凭据直接读取 `/v1/status`，不经过系统代理；`config show` 不显示 token。接口不支持远程派单、审批、写文件或日志正文。字段和本地 curl 示例见[loopback 只读节点接口](access.md)。

## 10. iOS 客户端当前交付方式

当前 iOS 客户端以 `apps/genome-ios/` 的原生源码提供，不包含在节点 Release 的 macOS 命令行安装包中，也不生成可冒充 iPhone 安装的模拟器 ZIP。构建需要 Xcode；实际运行还需要匹配的 CoreSimulator／iOS runtime 或真机。节点侧只需启用并验收 loopback 只读网关，不需要在节点上安装 GoMobile。

App 内嵌 frpc 的生成和当前 STCP 验收范围见[开发指南](development.md)与[Genome iOS](../apps/genome-ios/README.md)。没有真机验收前，不提供面向普通用户的手机安装承诺。

# 能力、开关与生效值

这份面板回答“功能由什么控制、默认是否启用、在哪里看实际值”。设计细节仍见架构与配置专题文档。

## 1. 先查看实际运行配置

```bash
genome config show
genome doctor
genome report efficiency
```

`config show` 显示三层合并后的模型、限额、压缩开关、模型内容日志开关、垂直切片、工作区、Skill、MCP、命名 profiles 和角色绑定，不显示 API Key。安装版编辑本地 `config/config.extends.toml`；源码版使用仓库根目录的 `config.extends.toml`。固定加载顺序仍是 base → advance → extends。

## 2. 能力控制表

| 能力 | 配置或操作入口 | 默认行为 | 如何调整或停用 |
|---|---|---|---|
| 默认模型 | `[model]` 的 `base_url`、`model`、`api_key` | 使用 base 的非秘密默认值，密钥来自本地扩展 | 修改 `model`，或运行 `genome config` |
| 命名模型 | `[models.<name>]` | 不声明则没有额外 profile | 添加 profile；省略字段继承默认模型 |
| 角色路由 | `[routing]` 的 `main`、`planning`、`worker`、`verifier` | 未绑定角色都使用默认模型 | 显式绑定或删除对应字段；未知 profile 启动即拒绝 |
| 模型内容日志 | `logging.model_content` | `false`，只记录消息数量、字符量、工具数和 SHA-256 摘要 | 仅在明确接受敏感内容风险时设为 `true`；日志级别仍由 `RUST_LOG` 控制 |
| 垂直切片 | `orchestration.vertical_slicing` | `true`，先规划端到端切片 | 设为 `false` 时使用单 Lane 直接执行路径 |
| 上下文预算 | `model.max_context_chars` | `24000` 字符软预算 | 调大保留更多近期历史；不是精确 Token 硬上限 |
| 旧工具结果压缩 | `model.compact_tool_results` | `true`，超预算后保留引用、哈希和首尾摘录 | 设为 `false` 则只裁剪旧单元，不生成压缩引用 |
| Skill | `skills.enabled`、`skills.paths`、Lane 的 `skills` | 启用入库 Skills，Lane 可按白名单隔离 | 全局禁用或给 Lane 配置空数组 |
| MCP | `mcp.servers` 的 `enabled`、`approval`、`tools` | 未配置则不连接；具体 Server 可禁用 | 配置 Server、白名单和审批策略 |
| Runbook | `tools.builtin` 中的 `run_runbook` | 默认注册，但执行仍需审批 | 从数组移除则不向模型注册该工具 |
| 文件与命令审批 | 宿主审批器；服务使用 `approvals` / `approve` | 写入和命令默认需要明确批准 | 只能批准或拒绝具体请求，没有全局“关闭审批” |
| 后台执行 | 安装并运行 `genomed`；确认提案后由服务接管 | 退出客户端不取消后台任务 | 停止服务会停止新执行；恢复仍按原 DAG 和确认进行 |
| Evidence 与证据时效 | WorkStore 和宿主验收器 | 始终启用 | 不提供关闭开关；不能绕过当前工作单、真实结果或时序要求 |
| loopback 节点网关 | `[gateway]` 的 `enabled`、`bind`、`auth_token`、`clients`、提交／审批／产物开关、大小上限与两类超时 | 默认关闭且只读 | 仅在 loopback 启用；owner 与设备 token 分离；`gateway revoke` 只吊销目标设备；三种能力分别显式开启，审批绑定原请求，产物绑定真实验收 Evidence 与哈希 |
| iOS 多节点客户端 | `apps/genome-ios/`；节点配置在 App 内，凭据在 Keychain，草稿本地持久化 | 多节点、定向提交、远程审批与授权产物下载 | iPhone 真机、长期后台和功耗仍待验收；模拟器证据不外推 |
| Android 多节点客户端 | `apps/genome-android/`；凭据由 Android Keystore 加密，草稿按节点保存 | 多节点、定向提交、远程审批与授权产物下载；JVM 核心测试覆盖协议和本地哈希 | 不把模拟器或 iOS 结果移植为 Android 真机证据 |
| 双端设计 token | `apps/design-tokens.json` 与双端 `DesignTokens` | 颜色、间距、圆角和组件尺寸同源 | 字体使用原生动态层级；一致不等于强迫导航控件相同 |
| 代理 | `proxy.mode`、`proxy.url`、`proxy.no_proxy` | 默认跟随系统代理 | 可设为 `off` 或显式 `url`，并配置排除规则 |

## 3. 不应混淆的边界

- **模型 profile 不是模型能力证明**：只表示用户选择的路由和成本配置，不自动判断强弱。
- **压缩引用不是原始全文**：摘录可以证明已观察内容，未显示部分仍需重读或受控重试。
- **服务健康不代表任务成功**：任务状态以 WorkStore、Evidence 和宿主验收为准。
- **关闭压缩不等于关闭裁剪**：为避免历史无限增长，预算、最新目标和工具配对仍生效。
- **不提供安全总开关**：审批、工作区边界和证据门禁不能通过配置一次性绕过。

完整字段语义见[配置设计](configuration.md)，执行与恢复约束见[执行、恢复与证据](execution-and-evidence.md)。

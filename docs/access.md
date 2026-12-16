# loopback 节点接口

## 1. 当前边界

Genome 提供版本化 HTTP/1.1 接口，供本机工具和手机 App 使用。接口由 genomed 同生命周期托管，只把 HTTP 请求翻译为现有 Unix Socket 命令；不直接打开 WorkStore，不复制执行逻辑。

默认能力仍是只读。定向任务提交必须单独设置 `gateway.command_submission = true`，不会因为网关已开启或升级版本而自动开放。提交进入当前 Session 的原有路由、规划、提案与确认主干，不是绕过审批的执行接口。远程审批与验收产物下载各有独立开关；任意文件读取、WebSocket 和跨机 DAG 仍未提供。

## 2. 启用与配置

默认不监听任何 TCP 端口。在本地 `config/config.extends.toml` 中添加：

```toml
[gateway]
enabled = true
bind = "127.0.0.1:18080"
auth_token = "replace-with-a-random-token-of-at-least-16-chars"
request_timeout_ms = 5000
requests_per_second = 20
burst = 40
max_page_size = 100
command_submission = false
remote_approval = false
artifact_download = false
artifact_max_bytes = 16777216
command_timeout_ms = 600000
```

- `enabled`：默认 `false`，只有 `true` 才启动网关；
- `bind`：必须是明确的数字 `IP:端口`，仅接受 loopback 地址；不得使用 `0.0.0.0`、局域网地址或公网地址；
- `auth_token`：启用时必填，至少 16 个字符，建议独立生成高熵随机凭据；不要与 frp `secretKey`、模型 API Key 或其他节点共用；
- `request_timeout_ms`：普通读取 HTTP 超时，默认 5000；
- `requests_per_second` / `burst`：所有受保护请求的共享令牌桶速率与突发额度，未认证和版本错误也计数；
- `max_page_size`：每页上限，允许范围为 1–500，默认 100；
- `command_submission`：默认 `false`，只有显式 `true` 才允许提交和查询远程命令；
- `remote_approval`：默认 `false`，只有显式 `true` 才允许读取审批详情和批准／拒绝；不继承提交开关；
- `artifact_download`：默认 `false`，只有显式 `true` 才允许下载真实验收 Evidence 绑定的产物；不继承提交或审批开关；
- `artifact_max_bytes`：单产物下载上限，默认 16 MiB，允许 1 字节至 64 MiB；
- `command_timeout_ms`：命令路由的独立超时，默认 600,000 ms。HTTP 超时不等于节点取消；客户端可使用相同 ID 查询或重试。

修改后执行 `genome service restart`，再运行 `genome doctor --require-service`。启用状态下 doctor 会直连 `/v1/status`，校验 Bearer 凭据和节点版本，不经过系统代理。`config show` 显示提交开关和超时，但隐藏 token。

## 3. 认证与版本协商

除 `/v1/version` 外，所有接口要求：

```http
Authorization: Bearer <gateway.auth_token>
X-Genome-Protocol: 1
```

缺少或错误凭据返回 401。省略版本头暂时按 1 处理；显式传入不支持的版本返回 400。`/v1/version` 无需凭据，返回节点版本、协议、能力清单以及 `command_submission`、`remote_approval`、`artifact_download` 布尔值。旧节点缺少任一字段时，客户端必须按 `false` 处理对应能力，保持只读。

```bash
curl -s http://127.0.0.1:18080/v1/version

curl -s http://127.0.0.1:18080/v1/status \
  -H "authorization: Bearer $GENOME_GATEWAY_TOKEN" \
  -H 'x-genome-protocol: 1'
```

## 4. 只读资源

| 方法 | 路径 | 返回内容 |
|---|---|---|
| GET | `/v1/version` | 节点版本、协议版本、只读与命令能力 |
| GET | `/v1/status` | 现有 daemon 状态、模型、Session、后台和审批计数；提案最多 2,000 字符，不返回审批详情数组 |
| GET | `/v1/sessions` | Session ID、当前 Session 和分页游标 |
| GET | `/v1/sessions/{id}/events` | 序号、时间、角色、正文字符数、最多 512 字符摘要和工具调用数 |
| GET | `/v1/lanes` | Lane ID、目标、摘要、更新时间和最新工作状态 |
| GET | `/v1/lanes/{id}/work-items` | 工作单 ID、类型、状态、attempt、version、时间和有界结果摘要 |
| GET | `/v1/work-items/{id}/evidence` | Evidence 类型、定位、内容哈希、有界描述、是否存在结构化载荷 |
| GET | `/v1/logs/summary` | 最多 32 个 `agent.log*` 的文件名、大小、修改时间；不包含日志正文 |

Session 不返回完整消息或工具参数；工作单不返回完整输入；Evidence 不返回 `payload_json` 原文；日志摘要不包含正文。认证后的短摘要仍可能包含敏感内容，调用方必须按需保护。哈希只用于核对，不是匿名化。

## 5. 定向命令与幂等

开启 `command_submission` 后：

| 方法 | 路径 | 语义 |
|---|---|---|
| POST | `/v1/commands` | 向当前节点的当前 Session 提交目标；仍经过原路由与提案确认 |
| GET | `/v1/commands/{id}` | 查询同一 WorkStore 中持久化的命令状态 |

请求示例：

```json
{
  "command_id": "8f2b0ca8-0f8d-4b59-9f2a-9e5a1a3a0b01",
  "objective": "修复当前项目并运行真实测试"
}
```

- 命令 ID 为 8–128 位字母、数字、短横线或下划线；目标为 1–8,000 个非空字符；
- 节点先以命令 ID 原子写入 `remote_commands`，再由 daemon 调用现有 Prompt 主干；
- 同一 ID、同一 Session 和同一目标只处理一次，重复请求返回已有记录，不重复调用模型；
- 同一 ID 绑定不同 Session、目标或显式 Lane 返回 409 `command_conflict`；普通新命令重试不携带 `lane_id`，沿用原绑定；
- 状态包括 `running`、`waiting_confirmation`、`succeeded`、`failed`，并包含可选 `lane_id`、`proposal_id` 与消息；
- 服务在命令完成前重启时，恢复流程把 `running` 标记为 `failed`，保留记录但不自动重放；
- 客户端在网络请求前持久化 ID 与目标。明确受理后才清除草稿；网络失败使用同 ID 重试，不自动重复提交。

这是当前 Session 的命令提交，不是跨 Session 隔离队列。需要指定其他 Session 或工作区时，必须另行设计显式语义，不能通过全局切换静默影响其他客户端。

## 6. 远程审批

只有显式设置 `remote_approval = true` 才开放；未开启时返回 403 `approvals_disabled`：

| 方法 | 路径 | 语义 |
|---|---|---|
| GET | `/v1/approvals` | 返回当前待审批请求的 ID、类型、详情和内容哈希 |
| POST | `/v1/approvals/{id}` | 用原请求 ID、批准布尔值和内容哈希裁决 |

裁决正文：

```json
{
  "approved": true,
  "content_hash": "sha256:实际请求返回的完整哈希"
}
```

哈希由 broker 使用请求类型和详情的长度前缀字节计算。客户端必须展示详情，不得由 frps 或模型自动批准。错误哈希返回 409，已处理或不存在的请求返回 404／409；重复裁决不会再次唤醒工具。批准或拒绝只通知原来的 Condvar 等待者，不创建新工具调用。

审批内容可能是敏感差异或命令，未开启时不提供详情数组。远程审批不修改提案确认语义，也不提供任意命令执行。

## 7. 验收产物下载

只有显式设置 `artifact_download = true` 才开放 `GET /v1/artifacts/{id}`；未开启时返回 403 `artifacts_disabled`。`id` 必须是当前 WorkStore 中真实的 `acceptance_success` Evidence ID，不能传文件路径代替。

| 结果 | 语义 |
|---|---|
| 200 | 返回 `id`、`work_item_id`、`file_name`、`size`、`content_hash`、`content_base64` |
| 403 `artifact_forbidden` | Evidence 类型或文件路径不属于可下载边界 |
| 404 `artifact_not_found` | Evidence 或文件不存在 |
| 409 `artifact_hash_mismatch` | 当前文件与验收哈希不一致，不返回内容 |
| 413 `artifact_too_large` | 文件超过 `artifact_max_bytes` |

服务端只读取当前 Session 工作区内的相对普通文件，canonicalize 后检查边界，拒绝绝对路径、协议位置、目录和 symlink 逃逸。读取前有大小上限，传输前重新计算文件 SHA-256。Base64 仅用于 JSON 编码，不提供加密或授权。

双端先完整分页读取 Lane 的工作单及 Evidence，再按 ID 下载；`has_more = true` 时必须续拉。手机重新计算 SHA-256，匹配后才写入应用私有目录。该接口不是任意文件读取，不支持跨 Session、撤销或跨机 DAG。

## 8. 分页与事件游标

分页响应统一包含 `items`、`next_cursor` 和 `has_more`：

- Session 列表按 ID 升序，`cursor` 是上一页最后一个 ID；
- Session 事件按持久化 `seq` 升序，用 `after=<上一页最后的 seq>` 续拉；
- Lane 按 `updated_at DESC, id DESC` 排序；
- 工作单和 Evidence 按 `created_at ASC, id ASC` 排序；
- Lane、工作单和 Evidence 的游标由宿主生成，调用方应视为不透明字符串，不自行构造；游标保留 RFC3339 原始精度，避免数据库时间文本与截断时间比较造成重复；
- 单条 Session 记录超过 2 MB 会明确失败，不静默截断损坏记录。

`has_more = true` 时使用返回的游标继续；不要假设时间戳唯一。游标分页减少插入时重复／遗漏，但这不是跨资源快照或分布式事务。

## 9. 错误与资源边界

错误正文统一为 `{"error":{"code":"...","message":"..."}}`。常见状态为：400 参数／游标／版本错误，401 未认证，403 命令、审批或产物能力未开启，404 命令／审批／产物不存在，405 方法不允许，409 命令、审批或产物哈希冲突，413 产物超限，429 限流，502 本机 daemon 不可达，504 请求超时。429 带 `Retry-After: 1`。

普通读取请求体上限为 1 KiB，命令提交、审批裁决和产物下载为 16 KiB。读取与命令使用各自配置的超时。读取结果有页大小、摘要长度、日志文件数和 Session 单行上限；产物响应受 `artifact_max_bytes` 和客户端响应上限共同约束。它们控制访问层资源，不是全局 Token、磁盘或长期队列预算。

## 10. 与手机场景的关系

本接口是 STCP visitor 的节点端目标，不包含 frpc。iOS 与 Android 支持多节点、定向提交及显式开启的远程审批与产物下载。iPhone 真机、长期后台和功耗仍未完成，跨机执行仍是后续阶段。完整边界见[手机 App 内嵌 frpc 管理设备集群](scenarios/app-cluster.md)。


## 11. 设备凭据签发与撤销

手机应使用节点本机签发的独立设备 token，不再共用 `gateway.auth_token`。后者是 owner 管理凭据，只保留在节点本机。

```bash
# 在节点本机执行；明文只显示一次
 genome gateway issue zte
 genome gateway list

# 吊销指定设备并重启正在运行的服务，立即加载新权限
 genome gateway revoke zte

# 只轮换 owner；现有有效设备不受影响
 genome gateway rotate-owner
```

签发、吊销和 owner 轮换通过原子配置替换完成，保留原配置备份并先校验新配置。`list` 只返回设备 ID、签发时间、吊销状态和时间，不返回明文或哈希。重新签发已吊销设备会生成新的随机 token，不恢复旧值。

- 所有受保护端点使用同一认证入口；设备被吊销后，读取、提交、审批和产物下载均返回 401；
- 吊销一个设备不影响 owner 或其他有效设备；owner 轮换不影响设备凭据；
- 服务运行中执行命令会自动重启加载；未运行时只保存配置，不擅自启动服务；
- 删除 App、删除节点配置或关闭 frpc 都不是服务端撤销；本地凭据删除也不能替代吊销；
- 这是节点本地的设备授权，不是多用户身份系统，也不提供跨机撤销广播。


## 12. 提案读取与内容绑定裁决

`GET /v1/proposals` 是受保护的读取接口，返回当前待确认提案的 ID、目标、执行内容、动作、版本、内容哈希和时间。读取不要求 `command_submission`，但确认与拒绝需要该开关显式开启。

```http
POST /v1/proposals/{id}
Authorization: Bearer <设备 token>
X-Genome-Protocol: 1
Content-Type: application/json

{"approved":true,"content_hash":"sha256:当前提案返回的完整哈希"}
```

裁决只调用原提案确认与执行主干。内容或版本变化返回 409 `proposal_conflict`；不存在返回 404 `proposal_not_found`；已处理或不再等待确认返回 409 `proposal_not_pending`。不得根据按钮已点击就宣称执行成功。

确认后，原远程命令从 `waiting_confirmation` 进入 `running`，后台完成写回 `succeeded`／`failed`；拒绝写回 `rejected`，过期写回 `expired`。后台完成事件携带原提案 ID，终态不得被重复覆盖。该接口不提供跨 Session 隔离，也不把提案确认等同于工具自动审批。


## 13. Lane 时间线与显式继续任务

`GET /v1/lanes/{id}/events` 按 `lane_messages.sequence` 升序返回真实记录。参数为 `after=<上一页最后 seq>` 和 `limit`，响应沿用 `items`、`next_cursor`、`has_more`。每项只包含序号、时间、角色、正文字符数、最多 512 字符摘要和工具调用数，不直接外发完整工具参数、日志正文或完整历史。

`POST /v1/commands` 在原有 `command_id`、`objective` 外接受可选 `lane_id`。提供时必须非空且目标 Lane 真实存在，调用原主干的显式继续入口，生成 `continue_lane` 提案；仍须查看当前内容哈希并确认，不能因来自详情页就自动执行。等待确认时保留目标 Lane，后续状态仍由原提案与后台完成事件推进。

该能力不提供跨 Session 队列，不允许用客户端伪造执行结果，也不把消息摘要当成完整审计导出。

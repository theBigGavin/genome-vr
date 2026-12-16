# loopback 只读节点接口

## 1. 当前边界

Genome 提供版本化 HTTP/1.1 只读接口，供本机工具和未来手机 App 使用。接口由 genomed 同生命周期托管，只把 HTTP 请求翻译为现有 Unix Socket 读取命令；不直接打开 WorkStore，不复制执行逻辑。

当前没有远程派单、审批、写文件、日志正文下载、WebSocket、frp 组网或手机 App。POST 等写入方法返回 405，不存在“只读模式下的执行接口”。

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
```

- `enabled`：默认 `false`，只有 `true` 才启动网关；
- `bind`：必须是明确的数字 `IP:端口`，仅接受 loopback 地址；不得使用 `0.0.0.0`、局域网地址或公网地址；
- `auth_token`：启用时必填，至少 16 个字符，建议独立生成高熵随机凭据；不要与 frp `secretKey`、模型 API Key 或其他节点共用；
- `request_timeout_ms`：单次读取 HTTP 超时，默认 5000；
- `requests_per_second` / `burst`：所有受保护请求的共享令牌桶速率与突发额度，未认证和版本错误也计数；
- `max_page_size`：每页上限，允许范围为 1–500，默认 100。

修改后执行 `genome service restart`，再运行 `genome doctor --require-service`。启用状态下 doctor 会直连 `/v1/status`，校验 Bearer 凭据和节点版本，不经过系统代理。`config show` 只显示认证是否已配置，不显示 token。

## 3. 认证与版本协商

除 `/v1/version` 外，所有接口要求：

```http
Authorization: Bearer <gateway.auth_token>
X-Genome-Protocol: 1
```

缺少或错误凭据返回 401。省略版本头暂时按 1 处理；显式传入不支持的版本返回 400。`/v1/version` 无需凭据，只返回节点版本、当前协议、支持协议和只读能力清单，可用于首次协商。

```bash
curl -s http://127.0.0.1:18080/v1/version

curl -s http://127.0.0.1:18080/v1/status \
  -H "authorization: Bearer $GENOME_GATEWAY_TOKEN" \
  -H 'x-genome-protocol: 1'
```

## 4. 只读资源

| 方法 | 路径 | 返回内容 |
|---|---|---|
| GET | `/v1/version` | 节点版本、协议版本、只读能力 |
| GET | `/v1/status` | 现有 daemon 状态、模型、Session、后台和审批计数；提案最多 2,000 字符，不返回审批详情数组 |
| GET | `/v1/sessions` | Session ID、当前 Session 和分页游标 |
| GET | `/v1/sessions/{id}/events` | 序号、时间、角色、正文字符数、最多 512 字符摘要和工具调用数 |
| GET | `/v1/lanes` | Lane ID、目标、摘要、更新时间和最新工作状态 |
| GET | `/v1/lanes/{id}/work-items` | 工作单 ID、类型、状态、attempt、version、时间和有界结果摘要 |
| GET | `/v1/work-items/{id}/evidence` | Evidence 类型、定位、内容哈希、有界描述、是否存在结构化载荷 |
| GET | `/v1/logs/summary` | 最多 32 个 `agent.log*` 的文件名、大小、修改时间；不包含日志正文 |

Session 不返回完整消息或工具参数；工作单不返回完整输入；Evidence 不返回 `payload_json` 原文；日志摘要不包含正文。认证后的短摘要仍可能包含敏感内容，调用方必须按需保护。哈希只用于核对，不是匿名化。

## 5. 分页与事件游标

分页响应统一包含 `items`、`next_cursor` 和 `has_more`：

- Session 列表按 ID 升序，`cursor` 是上一页最后一个 ID；
- Session 事件按持久化 `seq` 升序，用 `after=<上一页最后的 seq>` 续拉；
- Lane 按 `updated_at DESC, id DESC` 排序；
- 工作单和 Evidence 按 `created_at ASC, id ASC` 排序；
- Lane、工作单和 Evidence 的游标由宿主生成，调用方应视为不透明字符串，不自行构造；游标保留 RFC3339 原始精度，避免数据库时间文本与截断时间比较造成重复；
- 单条 Session 记录超过 2 MB 会明确失败，不静默截断损坏记录。

示例：

```bash
curl -s 'http://127.0.0.1:18080/v1/sessions/default/events?after=41&limit=50' \
  -H "authorization: Bearer $GENOME_GATEWAY_TOKEN" \
  -H 'x-genome-protocol: 1'
```

`has_more = true` 时使用返回的游标继续；不要假设时间戳唯一。游标分页减少插入时重复／遗漏，但这不是跨资源快照或分布式事务。

## 6. 错误与资源边界

错误正文统一为 `{"error":{"code":"...","message":"..."}}`。常见状态为：400 参数／游标／版本错误，401 未认证，405 方法不允许，429 限流，502 本机 daemon 不可达，504 读取超时。429 带 `Retry-After: 1`。

HTTP 请求体上限为 1 KiB；默认请求超时为 5 秒。读取结果有页大小、摘要长度、日志文件数和 Session 单行上限。它们控制访问层资源，不是全局 Token、磁盘或长期队列预算。

## 7. 与手机场景的关系

本接口是 STCP visitor 的节点端目标，不包含 frpc。已有[原生 iOS 只读客户端](../apps/genome-ios/README.md)与 Android 客户端，双端均已通过 mini1 加本机隔离节点的多节点只读验收；iPhone 真机、长期后台和功耗仍未完成。远程写入、审批和跨机 DAG 仍是后续阶段，不得因为只读多节点可用就宣称分布式执行已经可用。完整边界见[手机 App 内嵌 frpc 管理设备集群](scenarios/app-cluster.md)。

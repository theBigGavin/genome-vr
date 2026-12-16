# 双端移动客户端设计

## 目标与边界

Genome iOS 与 Android 都是原生多节点客户端：iOS 使用 SwiftUI，Android 使用 Kotlin／Jetpack Compose。两端均内嵌同一个 GoMobile frp visitor，经 frps STCP 连接节点 loopback 网关。它们不复制任务状态机，不直接访问 WorkStore。只读能力默认可用；定向任务提交仅在节点显式开启 `command_submission` 后显示，仍走原提案确认，不提供远程审批或跨机执行。

## 统一设计来源

`apps/design-tokens.json` 是双端设计基线；`DesignTokens.swift` 与 Android `DesignTokens.kt` 使用相同语义和数值：

- 颜色：accent、accentSoft、background、surface、surfaceSubtle、text、textSecondary、success、warning、warningSoft、error；
- 间距：small 8、medium 12、row 14、screen 16、section 18；
- 圆角：metric 12、row 14、card 18；
- 组件尺寸：状态点 10、连接图标容器 42；
- 字体采用原生动态层级和相同字重语义，不用固定像素破坏平台可访问性。

一致的是信息层级、状态和视觉语义，不是强迫两个平台拥有相同的导航控件。iOS 使用 NavigationStack、Sheet 和 SF Symbols；Android 使用 Scaffold、全屏 Dialog、Material 3 和测试标签。

## 多节点注册与切换

双端使用语义一致的 `NodeRegistry` 保存节点列表和明确的 `selectedNodeID`。节点 ID 是更新键，不同节点不得共用 `serverName` 或 visitor 端口；未知节点 ID 不改变当前选择。旧单节点配置读取时迁移，凭据继续按节点 ID 隔离保存。节点菜单支持添加、选择和编辑；同一时间只激活选中节点的 visitor。切换会取消旧请求并清空旧状态、Lane 与更新时间，连接成功后只能显示当前节点的新响应。该能力不提供跨机调度。

## 定向任务提交

节点返回 `command_submission = true` 后，顶部才启用提交入口。提交页显示当前节点、完整命令 ID、多行目标、结果和草稿清除。双端都先在本地持久化 `CommandDraft`，再调用 `POST /v1/commands`；网络错误保留原 ID 和目标，明确受理后清除草稿。`running` 状态保留草稿以便查询，其他终态不自动重试。切换节点会关闭旧提交页并清除旧结果，迟到的响应不得写入另一节点。

节点支持 `GET /v1/commands/{id}` 查询同一记录。重复提交返回原提案；客户端不能为了“重试”生成新 ID。当前命令使用节点当前 Session，不实现跨 Session 隔离或自动执行已等待确认的提案。

## 远程审批

`remote_approval = true` 时启用审批入口。双端审批页展示请求 ID、类型、详情和完整内容哈希，并显式提供批准／拒绝。裁决使用原 ID 与哈希；错误内容、已处理请求和重复裁决保留错误，不从界面伪装成功。成功后只移除原请求并通知原工具等待者。审批列表只保存在内存，切换节点时清空，不能把旧节点请求带到另一节点。

真实验收由受控模型发起 `write_file` 工具请求，先以错误哈希验证拒绝，再由手机批准，最后确认重复裁决失败且真实 `remote-approval.txt` 已写入。测试端只确认原任务提案，不代替手机批准工具。ZTE 证据为 `.agent/dual-node/run-ef8fc071/`，iOS 模拟器证据为 `.agent/dual-node/run-90688d31/`。

## 共同页面与状态

1. 顶部为 Genome、远程审批与定向提交（分别按能力开启）、节点列表、刷新和当前节点设置；
2. 连接头部显示节点名称、STCP 状态及成功／警告状态点；
3. 节点概览包含 Lane、后台执行、待确认和待审批四个指标；
4. Lane 卡片显示语义化状态、精简本地时间、目标和摘要；目标默认最多 3 行、摘要最多 2 行，点击卡片展开／收起；
5. 空配置、加载、空 Lane、错误重试和正常状态均有独立表达；
6. 设置包含节点、frps、STCP visitor 和独立凭据，表单规则一致。

## 凭据边界

两端都区分网关 Bearer token、STCP secretKey 和可选 frps 认证 token。iOS 分别存入 Keychain；Android 使用 Android Keystore 管理的 AES-GCM 密钥加密后存入应用私有 SharedPreferences。非秘密节点配置才进入普通偏好存储。日志和预览数据不包含真实凭据。

## 验收边界

桌面编译、单元测试和宿主 Go STCP 连通不证明手机 UI 或生命周期可用。Android 已在用户明确指定的 ZTE A2023P 上完成真实配置保存、Keystore 写入、节点连接、软件键盘、Lane 展开／收起、强制停止恢复、前后台切换、锁屏唤醒、蜂窝数据断开／恢复，以及 mini1 frpc 重启后的重新读取。真实占用 `28080` 会显示错误，释放后重试恢复。启动图标资源与 launcher Activity 已验证；图标在应用列表中的视觉效果仍由用户确认。

iOS 已在任务自有的 iPhone 18 Pro 模拟器上完成安装、真实表单填写、Keychain 凭据写入、内嵌 frpc、正式 frps STCP、网关认证、状态与 Lane 读取；`GenomeUITests` 连续两次完成干净安装回归。另已验证后台停留后恢复前台并刷新，以及 mini1 用户级 frpc 重启后重新启动 App 并刷新，两次都实际比较了更新时间。可重复回归中的独立凭据由 DEBUG 环境预填，安全字段键盘输入只有过一次完整成功、后续并不稳定，因此不列为稳定证据。验收同时修复了节点请求失败只写入 `NodeStore.phase`、主界面却不显示错误的问题。模拟器结果不是 iPhone 真机证据，也未覆盖切网、锁屏、长期后台或功耗；frpc 结果不表示 App 驻留期间的隧道无缝恢复。

长期后台、功耗和图标视觉仍待验收。任何一端缺少证据时，都不能把另一端的结果移植过来。

定向提交验收使用真实 genomed、frpc 和手机 visitor，模型端以受控 SSE 响应固定生成待确认提案。ZTE 在 `.agent/dual-node/run-08e4458b/`、iOS 模拟器在 `.agent/dual-node/run-343b6779/` 完成提交和同一 ID 的两次重复调用，均返回同一非空提案 ID。该证据不表示外部模型质量、远程审批或长期执行已验收。

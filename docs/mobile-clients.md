# 双端移动客户端设计

## 目标与边界

Genome iOS 与 Android 都是原生只读客户端：iOS 使用 SwiftUI，Android 使用 Kotlin／Jetpack Compose。两端均内嵌同一个 GoMobile frp visitor，经 frps STCP 连接节点 loopback 网关。它们不复制任务状态机，不直接访问 WorkStore，不提供派单、审批或远程写入。

## 统一设计来源

`apps/design-tokens.json` 是双端设计基线；`DesignTokens.swift` 与 Android `DesignTokens.kt` 使用相同语义和数值：

- 颜色：accent、accentSoft、background、surface、surfaceSubtle、text、textSecondary、success、warning、warningSoft、error；
- 间距：small 8、medium 12、row 14、screen 16、section 18；
- 圆角：metric 12、row 14、card 18；
- 组件尺寸：状态点 10、连接图标容器 42；
- 字体采用原生动态层级和相同字重语义，不用固定像素破坏平台可访问性。

一致的是信息层级、状态和视觉语义，不是强迫两个平台拥有相同的导航控件。iOS 使用 NavigationStack、Sheet 和 SF Symbols；Android 使用 Scaffold、全屏 Dialog、Material 3 和测试标签。

## 共同页面与状态

1. 顶部为 Genome、刷新和节点设置；
2. 连接头部显示节点名称、STCP 状态及成功／警告状态点；
3. 节点概览包含 Lane、后台执行、待确认和待审批四个指标；
4. Lane 卡片显示语义化状态、精简本地时间、目标和摘要；目标默认最多 3 行、摘要最多 2 行，点击卡片展开／收起；
5. 空配置、加载、空 Lane、错误重试和正常状态均有独立表达；
6. 设置包含节点、frps、STCP visitor 和独立凭据，表单规则一致。

## 凭据边界

两端都区分网关 Bearer token、STCP secretKey 和可选 frps 认证 token。iOS 分别存入 Keychain；Android 使用 Android Keystore 管理的 AES-GCM 密钥加密后存入应用私有 SharedPreferences。非秘密节点配置才进入普通偏好存储。日志和预览数据不包含真实凭据。

## 验收边界

桌面编译、单元测试和宿主 Go STCP 连通不证明手机 UI 或生命周期可用。用户提供的 Android 真机截图与连接结果已经证明首屏 UI 和真实节点读取；iOS 仍没有同等证据。双端仍分别需要验证设置保存、软件键盘、锁屏、挂起、切网、frps 重启、端口冲突、后台和功耗。任何一端缺少这些证据时，都不能把另一端的结果移植过来。

# Genome iOS

这是 Genome 的原生 SwiftUI 多节点客户端。可注册多个 Genome 节点并显式选择当前节点，通过 App 内嵌 frpc STCP visitor 连接其 loopback 网关，展示真实状态和 Lane 摘要。同一时间只激活一个 visitor，切换节点会清除旧状态并取消过期请求。节点显式开启 `command_submission` 后，还可定向提交任务并查询命令；草稿在请求前持久化，重试沿用原命令 ID，提案仍需确认。

## 源码结构

- `Models.swift`：节点配置、状态、Lane、Session 事件和分页模型；
- `NodeClient.swift`：只读 HTTP 客户端、Bearer／协议头和防重复分页；
- `NodeStore.swift`：加载、刷新、取消和过期响应隔离；
- `Persistence.swift`：UserDefaults 多节点注册表、旧单节点配置读取迁移与 Keychain 独立凭据；
- `FrpVisitor.swift`：frpc 生命周期接缝；
- `AppModel.swift`：配置、连接和保存流程；
- `ContentView.swift` / `NodeSettingsView.swift`：原生节点概览、任务和设置界面；
- `frp-mobile/`：固定 frp 版本的 GoMobile STCP visitor 包装与 Go 测试。

## 构建

需要 Xcode 16+；运行模拟器还需要与 Xcode 匹配的 CoreSimulator 和已安装 iOS runtime。

```bash
cd apps/genome-ios
xcodebuild -project Genome.xcodeproj \
  -scheme Genome -configuration Debug \
  -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO build
```

frp 固定为 `v0.72.1`，使用官方 `noweb` 标签，不嵌入 Web Dashboard。生成框架需要 Go、GoMobile 和模块中登记的 gobind 工具。不要把生成的 `.xcframework`、真实 token 或 secretKey 提交到仓库。

## 凭据边界

App 使用三种独立凭据：网关 Bearer token 用于访问 Genome `/v1`，STCP `secretKey` 用于校验访客与节点代理，可选的 frps 认证 token 用于登录启用了 `auth.token` 的 frps。三者分别保存在 Keychain；节点 ID、地址和端口等非秘密配置才进入 UserDefaults。frps token 留空表示不修改已有值，未配置时不会向 visitor 传递认证字段。

## 当前边界

App 不提供跨机 DAG 或任意文件写入。远程审批由节点 `remote_approval` 独立开启，展示详情与内容哈希，批准／拒绝绑定原请求。预览数据只在 DEBUG 使用合成内容，不访问真实节点。真实手机上的后台行为、锁屏、切网、功耗和 frp 嵌入必须单独验收，不能由桌面编译或模拟器推断。

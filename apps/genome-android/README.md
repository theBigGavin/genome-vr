# Genome Android

这是 Genome 的原生 Kotlin／Jetpack Compose 多节点客户端，与 iOS 共用节点协议、信息架构和 `apps/design-tokens.json` 的设计语义。App 可注册多个节点并显式切换，内嵌 GoMobile frpc STCP visitor 只监听手机 `127.0.0.1`，通过 frps 连接当前节点的 loopback 网关。节点显式开启 `command_submission` 后可定向提交和查询命令；目标与命令 ID 先持久化，重复提交使用同一 ID。

## 结构

- `core/`：独立 JVM 协议模块，包含与 iOS 对应的模型、OkHttp 只读客户端、Bearer／协议头、1 MiB 响应上限和防重复分页；
- `Persistence.kt`：SharedPreferences 节点配置，以及 Android Keystore AES-GCM 独立凭据；
- `FrpVisitor.kt`：GoMobile visitor 生命周期与有界就绪等待；
- `AppViewModel.kt`：连接、刷新、保存和过期响应隔离；
- `MainScreen.kt` / `NodeSettingsDialog.kt`：Compose 节点概览、Lane 和设置；
- `app/src/test/`：真实 HTTP MockWebServer、游标、防重和配置校验测试。

## 生成 frpc AAR

需要 Go、GoMobile 和 Android SDK。frp 固定使用 `apps/genome-ios/frp-mobile` 中登记的 v0.72.1 与 `noweb` 标签：

```bash
cd apps/genome-ios/frp-mobile
gomobile bind -target=android -androidapi 26 -tags noweb \
  -o ../../genome-android/app/libs/FrpMobile.aar .
```

AAR 和构建产物不提交仓库。真实 token、secretKey 和节点配置也不进入源码。

## 构建与测试

Gradle 8.11.1 使用 JDK 17–21；本机可使用 Android Studio 自带的 JDK 21。需要 SDK 35 和 Build Tools 35.0.1。

```bash
export JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"
export ANDROID_HOME="$HOME/Library/Android/sdk"
cd apps/genome-android
./gradlew :core:test
./gradlew assembleDebug
```

App 只允许 `127.0.0.1`／`localhost` 的明文 HTTP，其他域名仍禁止明文。定向提交和远程审批分别由节点显式开启；审批展示详情并绑定原 ID 与内容哈希。App 不提供任意写文件、完整日志或 Evidence payload 下载。

`app/src/androidTest/.../NodeFlowTest.kt` 在指定真机上驱动真实配置、Keystore、frpc 和节点读取，并验证 Android 运行时的纳秒时间解析。运行时使用 instrumentation 参数 `gateway`、`frpSecret`、`frpsToken` 传入秘密，不得打印参数值；构建与执行均通过 `adb -s <序列号>` 显式限定设备。双节点用例另需 `localGateway`、`localFrpSecret`、`localServerName`，验证本机隔离节点的独立模型标识和往返切换。启动图标、Lane 交互、锁屏、切网、后台和功耗分别验收，不能由编译或宿主 STCP 结果推断。

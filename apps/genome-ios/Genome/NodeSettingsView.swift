import SwiftUI

struct NodeSettingsView: View {
    let model: AppModel
    @State private var draft: NodeProfile
    @State private var gatewayToken = ""
    @State private var frpSecret = ""
    @State private var frpsToken = ""

    init(model: AppModel) {
        self.model = model
        _draft = State(initialValue: model.editingProfile ?? .initial)
        #if DEBUG
        let environment = ProcessInfo.processInfo.environment
        _gatewayToken = State(initialValue: environment["GENOME_TEST_GATEWAY"] ?? "")
        _frpSecret = State(initialValue: environment["GENOME_TEST_FRPC_SECRET"] ?? "")
        _frpsToken = State(initialValue: environment["GENOME_TEST_FRPS_TOKEN"] ?? "")
        #endif
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("节点") {
                    TextField("名称", text: $draft.name)
                        .accessibilityIdentifier("node-name-field")
                    TextField("节点 ID", text: $draft.id)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("node-id-field")
                }
                Section("frps 与 STCP visitor") {
                    TextField("frps 地址", text: $draft.frpsHost)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                        .accessibilityIdentifier("frps-host-field")
                    TextField("frps 端口", value: $draft.frpsPort, format: .number)
                        .keyboardType(.numberPad)
                        .accessibilityIdentifier("frps-port-field")
                    TextField("serverName", text: $draft.serverName)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("server-name-field")
                    TextField("手机本机 visitor 端口", value: $draft.visitorPort, format: .number)
                        .keyboardType(.numberPad)
                        .accessibilityIdentifier("visitor-port-field")
                    Text("visitor 只绑定 127.0.0.1，不开放局域网端口。")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                Section("独立凭据") {
                    SecureField("网关 token（留空则保留已有）", text: $gatewayToken)
                        .textContentType(.password)
                        .accessibilityIdentifier("gateway-token-field")
                    SecureField("frp secretKey（留空则保留已有）", text: $frpSecret)
                        .textContentType(.password)
                        .accessibilityIdentifier("frp-secret-field")
                    SecureField("frps 认证 token（可选，留空则保留已有）", text: $frpsToken)
                        .textContentType(.password)
                        .accessibilityIdentifier("frps-token-field")
                    Text("这些凭据分别保存在 Keychain，不写入节点配置或预览数据。frps token 仅在服务端启用认证时填写。")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                if let error = model.connectionError {
                    Text(error)
                        .font(.footnote)
                        .foregroundStyle(.red)
                        .accessibilityIdentifier("settings-error")
                }
            }
            .navigationTitle("节点设置")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { model.showingSettings = false }
                        .accessibilityIdentifier("cancel-settings-button")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("保存并连接") {
                        Task {
                            await model.saveProfile(
                                draft,
                                gatewayToken: gatewayToken,
                                frpSecret: frpSecret,
                                frpsToken: frpsToken
                            )
                        }
                    }
                    .accessibilityIdentifier("save-node-button")
                    .disabled(model.isConnecting || !isValid)
                }
            }
        }
    }

    private var isValid: Bool {
        !draft.id.trimmingCharacters(in: .whitespaces).isEmpty
            && !draft.name.trimmingCharacters(in: .whitespaces).isEmpty
            && !draft.frpsHost.trimmingCharacters(in: .whitespaces).isEmpty
            && !draft.serverName.trimmingCharacters(in: .whitespaces).isEmpty
            && (1...65535).contains(draft.frpsPort)
            && (1...65535).contains(draft.visitorPort)
    }
}

import SwiftUI

struct ApprovalsView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            Group {
                if model.approvals.isEmpty && !model.isLoadingApprovals {
                    ContentUnavailableView(
                        "没有待审批请求",
                        systemImage: "checkmark.shield",
                        description: Text("节点当前没有等待中的工具审批")
                    )
                } else {
                    List {
                        ForEach(model.approvals) { approval in
                            Section {
                                VStack(alignment: .leading, spacing: DesignTokens.smallSpacing) {
                                    Text(approval.kind)
                                        .font(.headline)
                                    Text("请求 ID：\(approval.id)")
                                        .font(.caption.monospaced())
                                        .foregroundStyle(.secondary)
                                        .textSelection(.enabled)
                                    Text("内容哈希：\(approval.contentHash)")
                                        .font(.caption2.monospaced())
                                        .foregroundStyle(.secondary)
                                        .lineLimit(2)
                                    Text(approval.detail)
                                        .font(.callout)
                                        .foregroundStyle(DesignTokens.text)
                                        .textSelection(.enabled)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                    HStack(spacing: DesignTokens.mediumSpacing) {
                                        Button("拒绝") {
                                            Task { await model.resolveApproval(approval, approved: false) }
                                        }
                                        .foregroundStyle(DesignTokens.error)
                                        .accessibilityIdentifier("reject-\(approval.id)")
                                        Button("批准") {
                                            Task { await model.resolveApproval(approval, approved: true) }
                                        }
                                        .buttonStyle(.borderedProminent)
                                        .accessibilityIdentifier("approve-\(approval.id)")
                                    }
                                    .disabled(model.isLoadingApprovals)
                                }
                            }
                        }
                    }
                }
            }
            .navigationTitle("远程审批")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { model.dismissApprovals() }
                        .accessibilityIdentifier("close-approvals")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button {
                        Task { await model.refreshApprovals() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .accessibilityLabel("刷新审批")
                    .accessibilityIdentifier("refresh-approvals")
                    .disabled(model.isLoadingApprovals)
                }
            }
            .safeAreaInset(edge: .bottom) {
                if let message = model.approvalMessage {
                    Text(message)
                        .font(.callout)
                        .padding(DesignTokens.screenPadding)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(DesignTokens.warningSoft)
                        .accessibilityIdentifier("approval-message")
                }
            }
        }
        .tint(DesignTokens.accent)
    }
}

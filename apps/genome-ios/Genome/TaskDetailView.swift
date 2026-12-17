import SwiftUI

struct TaskDetailView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if let lane = model.detailLane {
                    Text(lane.objective)
                        .font(.headline)
                        .foregroundStyle(DesignTokens.text)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(DesignTokens.screenPadding)
                        .accessibilityIdentifier("lane-detail-title")
                    Divider()
                    List(model.laneEvents) { event in
                        VStack(alignment: .leading, spacing: DesignTokens.smallSpacing) {
                            HStack {
                                Text(roleName(event.role))
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(DesignTokens.accent)
                                Spacer()
                                Text("#\(event.seq)")
                                    .font(.caption2.monospaced())
                                    .foregroundStyle(DesignTokens.textSecondary)
                            }
                            if !event.contentPreview.isEmpty {
                                Text(event.contentPreview)
                                    .font(.callout)
                                    .foregroundStyle(DesignTokens.text)
                                    .textSelection(.enabled)
                            }
                            if event.toolCallCount > 0 {
                                Text("包含 \(event.toolCallCount) 次工具调用")
                                    .font(.caption)
                                    .foregroundStyle(DesignTokens.textSecondary)
                            }
                        }
                        .accessibilityIdentifier("lane-event-\(event.seq)")
                    }
                    .listStyle(.plain)
                }
                VStack(alignment: .leading, spacing: DesignTokens.smallSpacing) {
                    if let message = model.laneDetailMessage {
                        Text(message)
                            .font(.callout)
                            .foregroundStyle(DesignTokens.text)
                            .accessibilityIdentifier("task-detail-message")
                    }
                    if let id = model.lastFollowUpCommandID {
                        Text(id)
                            .font(.caption2.monospaced())
                            .foregroundStyle(DesignTokens.textSecondary)
                            .accessibilityIdentifier("follow-up-command-id")
                    }
                    TextEditor(text: Binding(
                        get: { model.followUpDraft },
                        set: { model.updateFollowUp($0) }
                    ))
                    .frame(minHeight: 72, maxHeight: 120)
                    .accessibilityIdentifier("follow-up-input")
                    Button(model.isSendingFollowUp ? "正在提交…" : "提交补充要求") {
                        Task { await model.sendFollowUp() }
                    }
                    .buttonStyle(.borderedProminent)
                    .accessibilityIdentifier("send-follow-up")
                    .disabled(model.isSendingFollowUp || !model.nodes.laneContinueSupport)
                }
                .padding(DesignTokens.screenPadding)
                .background(DesignTokens.surface)
            }
            .navigationTitle("任务详情")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { model.dismissTaskDetail() }
                        .accessibilityIdentifier("close-lane-detail")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button {
                        Task { await model.refreshLaneEvents() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .accessibilityLabel("刷新执行记录")
                    .accessibilityIdentifier("refresh-lane-events")
                    .disabled(model.isLoadingLaneEvents)
                }
            }
        }
        .tint(DesignTokens.accent)
    }

    private func roleName(_ role: String) -> String {
        switch role {
        case "user": "我"
        case "assistant": "Genome"
        case "tool": "工具结果"
        default: role
        }
    }
}

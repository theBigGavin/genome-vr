import SwiftUI

struct CommandView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            Form {
                Section("目标节点") {
                    Text(model.profile?.name ?? "未选择节点")
                        .font(.headline)
                    if let draft = model.commandDraft {
                        Text("命令 ID：\(draft.id)")
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .accessibilityIdentifier("command-id")
                            .textSelection(.enabled)
                    }
                }
                Section("任务目标") {
                    TextEditor(text: Binding(
                        get: { model.commandDraft?.objective ?? "" },
                        set: { model.updateCommandObjective($0) }
                    ))
                    .frame(minHeight: 180)
                    .accessibilityIdentifier("command-objective")
                    .disabled(model.isSubmitting)
                    Text("提交后仍由节点执行原有路由、规划和确认流程；重试使用同一命令 ID。")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                if let message = model.commandMessage {
                    Section("结果") {
                        Text(message)
                            .foregroundStyle(DesignTokens.text)
                            .accessibilityIdentifier("command-message")
                    }
                }
                Section {
                    Button("清除草稿") { model.clearCommandDraft() }
                        .foregroundStyle(DesignTokens.error)
                        .disabled(model.isSubmitting)
                }
            }
            .navigationTitle("定向提交任务")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { model.dismissCommand() }
                        .disabled(model.isSubmitting)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("提交") {
                        Task { await model.submitCommand() }
                    }
                    .accessibilityIdentifier("submit-command-button")
                    .disabled(
                        model.isSubmitting
                            || model.commandDraft?.objective.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty != false
                    )
                }
            }
        }
        .tint(DesignTokens.accent)
    }
}

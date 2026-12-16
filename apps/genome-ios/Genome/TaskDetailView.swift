import SwiftUI

extension AppModel {
    func showTaskDetail(_ lane: LaneSummary) {
        guard nodes.laneEventSupport else { return }
        detailLane = lane
        laneEvents = []
        laneDetailMessage = nil
        followUpDraft = ""
        lastFollowUpCommandID = nil
        Task { await refreshLaneEvents() }
    }

    func dismissTaskDetail() {
        detailLane = nil
        isSendingFollowUp = false
    }

    func refreshLaneEvents() async {
        guard let profile, let lane = detailLane else { return }
        isLoadingLaneEvents = true
        do {
            var after: UInt64?
            var records: [SessionEventSummary] = []
            var identifiers = Set<UInt64>()
            var completed = false
            for _ in 0..<100 {
                let page = try await nodes.laneEvents(id: lane.id, after: after, limit: 100)
                for event in page.items {
                    guard identifiers.insert(event.seq).inserted else { throw AppError.duplicateRecord }
                    records.append(event)
                }
                if !page.hasMore {
                    completed = true
                    break
                }
                guard let next = page.nextCursor, next != after else { throw AppError.invalidCursor }
                after = next
            }
            guard completed else { throw AppError.paginationLimit }
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            laneEvents = records
            laneDetailMessage = records.isEmpty ? "还没有执行记录" : nil
        } catch {
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            laneDetailMessage = error.localizedDescription
        }
        isLoadingLaneEvents = false
    }

    func updateFollowUp(_ text: String) {
        followUpDraft = text
    }

    func sendFollowUp() async {
        guard let profile, let lane = detailLane, nodes.laneContinueSupport, !isSendingFollowUp else { return }
        let objective = followUpDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !objective.isEmpty else {
            laneDetailMessage = "请输入要补充或追问的内容"
            return
        }
        isSendingFollowUp = true
        laneDetailMessage = nil
        let id = UUID().uuidString.lowercased()
        do {
            let command = try await nodes.continueLane(id: id, laneID: lane.id, objective: objective)
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            lastFollowUpCommandID = command.id
            followUpDraft = ""
            laneDetailMessage = command.status == "waiting_confirmation"
                ? "补充要求已形成新提案，请到“待我处理”确认后执行"
                : command.message
            nodes.refresh()
        } catch {
            guard profile.id == self.profile?.id, lane.id == detailLane?.id else { return }
            laneDetailMessage = error.localizedDescription
        }
        isSendingFollowUp = false
    }
}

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

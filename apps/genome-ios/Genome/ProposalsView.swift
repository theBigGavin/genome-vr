import SwiftUI

extension AppModel {
    func showProposals() {
        showingProposals = true
        Task { await refreshProposals() }
    }

    func dismissProposals() {
        showingProposals = false
    }

    func refreshProposals() async {
        guard let profile else { return }
        isLoadingProposals = true
        do {
            let records = try await nodes.proposals()
            guard profile.id == self.profile?.id else { return }
            proposals = records
            proposalMessage = nil
        } catch {
            guard profile.id == self.profile?.id else { return }
            proposalMessage = error.localizedDescription
        }
        isLoadingProposals = false
    }

    func resolveProposal(_ proposal: NodeProposal, approved: Bool) async {
        guard let profile, resolvingProposalID == nil else { return }
        resolvingProposalID = proposal.id
        proposalMessage = nil
        do {
            let decision = try await nodes.resolveProposal(
                id: proposal.id,
                approved: approved,
                contentHash: proposal.contentHash
            )
            guard profile.id == self.profile?.id else { return }
            proposals.removeAll { $0.id == proposal.id }
            proposalMessage = approved ? "已确认，任务状态：\(decision.status)" : "已拒绝该提案"
            nodes.refresh()
        } catch {
            guard profile.id == self.profile?.id else { return }
            proposalMessage = error.localizedDescription
        }
        resolvingProposalID = nil
    }
}

struct ProposalsView: View {
    let model: AppModel

    var body: some View {
        NavigationStack {
            Group {
                if model.proposals.isEmpty && !model.isLoadingProposals {
                    ContentUnavailableView(
                        "没有待确认计划",
                        systemImage: "checkmark.circle",
                        description: Text("新任务生成执行计划后，会出现在这里")
                    )
                } else {
                    List {
                        ForEach(model.proposals) { proposal in
                            Section {
                                VStack(alignment: .leading, spacing: DesignTokens.smallSpacing) {
                                    Text(proposal.objective)
                                        .font(.headline)
                                        .foregroundStyle(DesignTokens.text)
                                    Text(proposal.action == "continue_lane" ? "继续已有任务" : "创建新任务")
                                        .font(.caption)
                                        .foregroundStyle(DesignTokens.textSecondary)
                                    ScrollView {
                                        Text(proposal.executionInput)
                                            .font(.callout)
                                            .foregroundStyle(DesignTokens.text)
                                            .textSelection(.enabled)
                                            .frame(maxWidth: .infinity, alignment: .leading)
                                    }
                                    .frame(maxHeight: 360)
                                    Text("版本 v\(proposal.version) · \(proposal.contentHash)")
                                        .font(.caption2.monospaced())
                                        .foregroundStyle(DesignTokens.textSecondary)
                                        .lineLimit(2)
                                    HStack(spacing: DesignTokens.mediumSpacing) {
                                        Button("拒绝") {
                                            Task { await model.resolveProposal(proposal, approved: false) }
                                        }
                                        .foregroundStyle(DesignTokens.error)
                                        .accessibilityIdentifier("reject-proposal-\(proposal.id)")
                                        Button("确认执行") {
                                            Task { await model.resolveProposal(proposal, approved: true) }
                                        }
                                        .buttonStyle(.borderedProminent)
                                        .accessibilityIdentifier("approve-proposal-\(proposal.id)")
                                    }
                                    .disabled(model.resolvingProposalID != nil || !model.nodes.commandSubmission)
                                }
                            }
                        }
                    }
                }
            }
            .navigationTitle("待确认计划")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { model.dismissProposals() }
                        .accessibilityIdentifier("close-proposals")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button {
                        Task { await model.refreshProposals() }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    .accessibilityLabel("刷新计划")
                    .accessibilityIdentifier("refresh-proposals")
                    .disabled(model.isLoadingProposals)
                }
            }
            .safeAreaInset(edge: .bottom) {
                if let message = model.proposalMessage {
                    Text(message)
                        .font(.callout)
                        .padding(DesignTokens.screenPadding)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(DesignTokens.warningSoft)
                        .accessibilityIdentifier("proposal-message")
                }
            }
        }
        .tint(DesignTokens.accent)
    }
}

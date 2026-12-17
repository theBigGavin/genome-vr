import Foundation
import Observation

@MainActor
@Observable
final class AppModel {
    let nodes: NodeStore
    var profiles: [NodeProfile] = []
    var profile: NodeProfile?
    var showingSettings = false
    var editingProfile: NodeProfile?
    var isConnecting = false
    var connectionError: String?
    var expandedLanes: Set<String> = []
    var showingCommand = false
    var commandDraft: CommandDraft?
    var isSubmitting = false
    var commandMessage: String?
    var showingApprovals = false
    var approvals: [NodeApproval] = []
    var isLoadingApprovals = false
    var approvalMessage: String?
    var artifactLane: LaneSummary?
    var artifacts: [EvidenceSummary] = []
    var isLoadingArtifacts = false
    var artifactMessage: String?
    var artifactResults: [String: String] = [:]
    var downloadingArtifacts: Set<String> = []
    var showingProposals = false
    var proposals: [NodeProposal] = []
    var isLoadingProposals = false
    var proposalMessage: String?
    var resolvingProposalID: String?
    var detailLane: LaneSummary?
    var laneEvents: [SessionEventSummary] = []
    var isLoadingLaneEvents = false
    var laneDetailMessage: String?
    var followUpDraft = ""
    var isSendingFollowUp = false
    var lastFollowUpCommandID: String?

    private let profileStore: ProfileStore
    private let keychain: KeychainStore
    let commandDrafts: CommandDraftStore
    private let visitor: any FrpVisitor
    private var didLoad = false
    private var connectionGeneration = 0

    init(
        profileStore: ProfileStore = ProfileStore(),
        keychain: KeychainStore = KeychainStore(),
        visitor: any FrpVisitor = UnavailableFrpVisitor(),
        commandDrafts: CommandDraftStore = CommandDraftStore()
    ) {
        self.profileStore = profileStore
        self.keychain = keychain
        self.visitor = visitor
        self.commandDrafts = commandDrafts
        self.nodes = NodeStore(client: UnavailableNodeClient())
    }

    func load() {
        guard !didLoad else { return }
        didLoad = true
        do {
            let registry = try profileStore.load()
            profiles = registry.profiles
            profile = registry.selectedProfile
        } catch {
            connectionError = "无法读取节点配置：\(error.localizedDescription)"
        }
        if profile == nil {
            editingProfile = nil
            showingSettings = profiles.isEmpty
        } else {
            Task { await connect() }
        }
    }

    func showSettings() {
        editingProfile = profile
        showingSettings = true
    }

    func showAddNode() {
        editingProfile = nil
        showingSettings = true
    }

    func dismissSettings() {
        showingSettings = false
    }

    func showCommand() {
        guard let profile, nodes.commandSubmission else { return }
        commandDraft = commandDrafts.load(nodeID: profile.id) ?? CommandDraft(
            id: UUID().uuidString.lowercased(),
            nodeID: profile.id,
            objective: ""
        )
        commandMessage = nil
        showingCommand = true
    }

    func updateCommandObjective(_ objective: String) {
        commandDraft?.objective = objective
    }

    func dismissCommand() {
        showingCommand = false
    }

    func clearCommandDraft() {
        if let draft = commandDraft { commandDrafts.clear(nodeID: draft.nodeID) }
        commandDraft = nil
        commandMessage = nil
        showingCommand = false
    }

    func submitCommand() async {
        guard let profile, let draft = commandDraft, nodes.commandSubmission else { return }
        guard !draft.objective.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            commandMessage = "请输入任务目标"
            return
        }
        do {
            try commandDrafts.save(draft)
        } catch {
            commandMessage = "无法保存命令草稿：\(error.localizedDescription)"
            return
        }
        isSubmitting = true
        commandMessage = nil
        do {
            let command = try await nodes.submitCommand(id: draft.id, objective: draft.objective)
            guard profile.id == self.profile?.id else { return }
            commandMessage = "\(command.status) · \(command.message)"
            showingCommand = false
            if command.status != "running" {
                commandDrafts.clear(nodeID: draft.nodeID)
                commandDraft = nil
            }
            if command.status == "waiting_confirmation" {
                nodes.refresh()
            }
        } catch {
            guard profile.id == self.profile?.id else { return }
            commandMessage = error.localizedDescription
        }
        isSubmitting = false
    }

    func showApprovals() {
        guard nodes.remoteApproval else { return }
        showingApprovals = true
        Task { await refreshApprovals() }
    }

    func dismissApprovals() {
        showingApprovals = false
    }

    func refreshApprovals() async {
        guard let profile, nodes.remoteApproval else { return }
        isLoadingApprovals = true
        do {
            let records = try await nodes.approvals()
            guard profile.id == self.profile?.id else { return }
            approvals = records
            approvalMessage = nil
        } catch {
            guard profile.id == self.profile?.id else { return }
            approvalMessage = error.localizedDescription
        }
        isLoadingApprovals = false
    }

    func resolveApproval(_ approval: NodeApproval, approved: Bool) async {
        guard let profile, nodes.remoteApproval else { return }
        isLoadingApprovals = true
        do {
            let decision = try await nodes.resolveApproval(
                id: approval.id,
                approved: approved,
                contentHash: approval.contentHash
            )
            guard profile.id == self.profile?.id else { return }
            approvals.removeAll { $0.id == approval.id }
            approvalMessage = decision.approved ? "已批准原请求" : "已拒绝原请求"
        } catch {
            guard profile.id == self.profile?.id else { return }
            approvalMessage = error.localizedDescription
        }
        isLoadingApprovals = false
    }

    func selectNode(_ id: String) {
        guard let selected = profiles.first(where: { $0.id == id }), selected.id != profile?.id else { return }
        do {
            var registry = NodeRegistry(profiles: profiles, selectedNodeID: profile?.id)
            guard registry.select(id) else { return }
            try profileStore.save(registry)
            profile = selected
            expandedLanes = []
            showingCommand = false
            commandDraft = nil
            commandMessage = nil
            isSubmitting = false
            showingApprovals = false
            approvals = []
            approvalMessage = nil
            isLoadingApprovals = false
            artifactLane = nil
            artifacts = []
            artifactResults = [:]
            artifactMessage = nil
            downloadingArtifacts = []
            isLoadingArtifacts = false
            showingProposals = false
            proposals = []
            proposalMessage = nil
            isLoadingProposals = false
            resolvingProposalID = nil
            detailLane = nil
            laneEvents = []
            laneDetailMessage = nil
            followUpDraft = ""
            lastFollowUpCommandID = nil
            isLoadingLaneEvents = false
            isSendingFollowUp = false
            Task { await connect() }
        } catch {
            connectionError = "无法保存节点选择：\(error.localizedDescription)"
        }
    }

    func connect() async {
        connectionGeneration += 1
        let generation = connectionGeneration
        guard let profile else {
            showAddNode()
            return
        }
        nodes.clear()
        isConnecting = true
        connectionError = nil
        do {
            guard let token = try keychain.get(account: keychain.gatewayAccount(nodeID: profile.id)),
                  let secret = try keychain.get(account: keychain.frpAccount(nodeID: profile.id)) else {
                throw AppError.missingCredentials
            }
            let frpsToken = try keychain.get(account: keychain.frpsAuthAccount(nodeID: profile.id))
            await visitor.stop()
            let url = try await visitor.start(profile: profile, secret: secret, frpsToken: frpsToken)
            guard generation == connectionGeneration else { return }
            nodes.useClient(HTTPNodeClient(baseURL: url, token: token))
        } catch {
            guard generation == connectionGeneration else { return }
            nodes.fail(error)
            connectionError = error.localizedDescription
        }
        isConnecting = false
    }

    func saveProfile(
        _ draft: NodeProfile,
        gatewayToken: String,
        frpSecret: String,
        frpsToken: String
    ) async {
        do {
            try validate(draft)
            if !gatewayToken.isEmpty {
                try keychain.set(gatewayToken, account: keychain.gatewayAccount(nodeID: draft.id))
            }
            if !frpSecret.isEmpty {
                try keychain.set(frpSecret, account: keychain.frpAccount(nodeID: draft.id))
            }
            if !frpsToken.isEmpty {
                try keychain.set(frpsToken, account: keychain.frpsAuthAccount(nodeID: draft.id))
            }
            guard try keychain.get(account: keychain.gatewayAccount(nodeID: draft.id)) != nil,
                  try keychain.get(account: keychain.frpAccount(nodeID: draft.id)) != nil else {
                throw AppError.missingCredentials
            }
            var registry = NodeRegistry(profiles: profiles, selectedNodeID: profile?.id)
            try registry.upsert(draft)
            try profileStore.save(registry)
            profiles = registry.profiles
            profile = draft
            editingProfile = nil
            showingSettings = false
            await connect()
        } catch {
            connectionError = error.localizedDescription
        }
    }

    func toggleLane(_ id: String) {
        if expandedLanes.contains(id) {
            expandedLanes.remove(id)
        } else {
            expandedLanes.insert(id)
        }
    }

    private func validate(_ profile: NodeProfile) throws {
        guard !profile.id.trimmingCharacters(in: .whitespaces).isEmpty,
              !profile.name.trimmingCharacters(in: .whitespaces).isEmpty,
              !profile.frpsHost.trimmingCharacters(in: .whitespaces).isEmpty,
              !profile.serverName.trimmingCharacters(in: .whitespaces).isEmpty else {
            throw AppError.invalidProfile("节点名称、frps 地址和 serverName 不能为空")
        }
        guard (1...65535).contains(profile.frpsPort),
              (1...65535).contains(profile.visitorPort) else {
            throw AppError.invalidProfile("端口必须在 1–65535 之间")
        }
    }
}

private struct UnavailableNodeClient: NodeClient {
    func capabilities() async throws -> NodeCapabilities {
        NodeCapabilities(commandSubmission: false)
    }

    func submitCommand(id: String, objective: String) async throws -> NodeCommand {
        throw AppError.visitorUnavailable
    }

    func commandStatus(id: String) async throws -> NodeCommand {
        throw AppError.visitorUnavailable
    }

    func approvals() async throws -> [NodeApproval] {
        throw AppError.visitorUnavailable
    }

    func resolveApproval(id: String, approved: Bool, contentHash: String) async throws -> NodeApprovalDecision {
        throw AppError.visitorUnavailable
    }

    func status() async throws -> NodeStatus {
        throw AppError.visitorUnavailable
    }

    func allLanes() async throws -> [LaneSummary] {
        throw AppError.visitorUnavailable
    }

    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        throw AppError.visitorUnavailable
    }
}

#if DEBUG
extension AppModel {
    static func preview() -> AppModel {
        let model = AppModel()
        model.profile = .initial
        model.profiles = [.initial]
        model.didLoad = true
        model.nodes.useClient(PreviewNodeClient())
        return model
    }
}
#endif

import Foundation

@MainActor
@Observable
final class NodeStore {
    private(set) var status: NodeStatus?
    private(set) var lanes: [LaneSummary] = []
    private(set) var phase: LoadPhase = .idle
    private(set) var lastUpdated: Date?
    private(set) var commandSubmission = false
    private(set) var laneEventSupport = false
    private(set) var laneContinueSupport = false
    private(set) var remoteApproval = false
    private(set) var artifactDownload = false

    private var client: any NodeClient
    private var generation = 0
    private var refreshTask: Task<Void, Never>?

    init(client: any NodeClient) {
        self.client = client
    }

    var isLoading: Bool {
        phase == .loading
    }

    func clear() {
        refreshTask?.cancel()
        generation += 1
        status = nil
        lanes = []
        phase = .idle
        lastUpdated = nil
        commandSubmission = false
        laneEventSupport = false
        laneContinueSupport = false
        remoteApproval = false
        artifactDownload = false
    }

    func useClient(_ client: any NodeClient) {
        refreshTask?.cancel()
        generation += 1
        self.client = client
        status = nil
        lanes = []
        phase = .idle
        lastUpdated = nil
        commandSubmission = false
        laneEventSupport = false
        laneContinueSupport = false
        remoteApproval = false
        artifactDownload = false
        refresh()
    }

    func refresh() {
        refreshTask?.cancel()
        generation += 1
        let expected = generation
        phase = .loading
        refreshTask = Task { [weak self] in
            await self?.load(expectedGeneration: expected)
        }
    }

    func submitCommand(id: String, objective: String) async throws -> NodeCommand {
        guard commandSubmission else {
            throw AppError.invalidProfile("节点未开启远程任务提交")
        }
        return try await client.submitCommand(id: id, objective: objective)
    }

    func commandStatus(id: String) async throws -> NodeCommand {
        guard commandSubmission else {
            throw AppError.invalidProfile("节点未开启远程任务提交")
        }
        return try await client.commandStatus(id: id)
    }

    func approvals() async throws -> [NodeApproval] {
        guard remoteApproval else {
            throw AppError.invalidProfile("节点未开启远程审批")
        }
        return try await client.approvals()
    }

    func resolveApproval(id: String, approved: Bool, contentHash: String) async throws -> NodeApprovalDecision {
        guard remoteApproval else {
            throw AppError.invalidProfile("节点未开启远程审批")
        }
        return try await client.resolveApproval(id: id, approved: approved, contentHash: contentHash)
    }

    func laneEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        guard laneEventSupport else {
            throw AppError.invalidProfile("节点版本不支持任务时间线，请升级节点")
        }
        return try await client.laneEvents(id: id, after: after, limit: limit)
    }

    func continueLane(id: String, laneID: String, objective: String) async throws -> NodeCommand {
        guard laneContinueSupport else {
            throw AppError.invalidProfile("节点未开启或不支持原 Lane 继续任务，请升级节点")
        }
        return try await client.continueLane(id: id, laneID: laneID, objective: objective)
    }

    func proposals() async throws -> [NodeProposal] {
        try await client.proposals()
    }

    func resolveProposal(id: String, approved: Bool, contentHash: String) async throws -> NodeProposalDecision {
        guard commandSubmission else {
            throw AppError.invalidProfile("节点未开启远程任务提交，不能裁决提案")
        }
        return try await client.resolveProposal(id: id, approved: approved, contentHash: contentHash)
    }

    func artifacts(laneID: String) async throws -> [EvidenceSummary] {
        guard artifactDownload else {
            throw AppError.invalidProfile("节点未开启产物下载")
        }
        return try await client.artifacts(laneID: laneID)
    }

    func artifact(id: String) async throws -> NodeArtifact {
        guard artifactDownload else {
            throw AppError.invalidProfile("节点未开启产物下载")
        }
        return try await client.artifact(id: id)
    }

    func fail(_ error: Error) {
        refreshTask?.cancel()
        generation += 1
        phase = .failed(error.localizedDescription)
    }

    private func load(expectedGeneration: Int) async {
        do {
            async let status = client.status()
            async let lanes = client.allLanes()
            async let capabilities = client.capabilities()
            let result = try await (status, lanes, capabilities)
            guard generation == expectedGeneration else { return }
            self.status = result.0
            self.lanes = result.1
            commandSubmission = result.2.commandSubmission
            laneEventSupport = result.2.laneEventSupport
            laneContinueSupport = result.2.laneContinueSupport
            remoteApproval = result.2.remoteApproval
            artifactDownload = result.2.artifactDownload
            phase = .ready
            lastUpdated = Date()
        } catch is CancellationError {
            return
        } catch {
            guard generation == expectedGeneration else { return }
            phase = .failed(error.localizedDescription)
        }
    }
}

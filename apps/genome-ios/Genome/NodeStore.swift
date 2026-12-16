import Foundation

@MainActor
@Observable
final class NodeStore {
    private(set) var status: NodeStatus?
    private(set) var lanes: [LaneSummary] = []
    private(set) var phase: LoadPhase = .idle
    private(set) var lastUpdated: Date?
    private(set) var commandSubmission = false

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

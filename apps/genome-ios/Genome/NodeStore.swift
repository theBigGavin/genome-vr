import Foundation

@MainActor
@Observable
final class NodeStore {
    private(set) var status: NodeStatus?
    private(set) var lanes: [LaneSummary] = []
    private(set) var phase: LoadPhase = .idle
    private(set) var lastUpdated: Date?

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
    }

    func useClient(_ client: any NodeClient) {
        refreshTask?.cancel()
        generation += 1
        self.client = client
        status = nil
        lanes = []
        phase = .idle
        lastUpdated = nil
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

    func fail(_ error: Error) {
        refreshTask?.cancel()
        generation += 1
        phase = .failed(error.localizedDescription)
    }

    private func load(expectedGeneration: Int) async {
        do {
            async let status = client.status()
            async let lanes = client.allLanes()
            let result = try await (status, lanes)
            guard generation == expectedGeneration else { return }
            self.status = result.0
            self.lanes = result.1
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

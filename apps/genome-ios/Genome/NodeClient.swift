import Foundation

protocol NodeClient: Sendable {
    func capabilities() async throws -> NodeCapabilities
    func status() async throws -> NodeStatus
    func allLanes() async throws -> [LaneSummary]
    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary>
    func submitCommand(id: String, objective: String) async throws -> NodeCommand
    func continueLane(id: String, laneID: String, objective: String) async throws -> NodeCommand
    func laneEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary>
    func commandStatus(id: String) async throws -> NodeCommand
    func approvals() async throws -> [NodeApproval]
    func resolveApproval(id: String, approved: Bool, contentHash: String) async throws -> NodeApprovalDecision
    func proposals() async throws -> [NodeProposal]
    func resolveProposal(id: String, approved: Bool, contentHash: String) async throws -> NodeProposalDecision
    func artifacts(laneID: String) async throws -> [EvidenceSummary]
    func artifact(id: String) async throws -> NodeArtifact
}

struct HTTPNodeClient: NodeClient {
    let baseURL: URL
    let token: String
    private let session: URLSession
    private let decoder: JSONDecoder

    init(baseURL: URL, token: String, session: URLSession? = nil) {
        self.baseURL = baseURL
        self.token = token
        if let session {
            self.session = session
        } else {
            let configuration = URLSessionConfiguration.ephemeral
            configuration.connectionProxyDictionary = [:]
            configuration.timeoutIntervalForRequest = 10
            configuration.timeoutIntervalForResource = 600
            self.session = URLSession(configuration: configuration)
        }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        self.decoder = decoder
    }

    func capabilities() async throws -> NodeCapabilities {
        try await get("/v1/version", query: [])
    }

    func status() async throws -> NodeStatus {
        try await get("/v1/status", query: [])
    }

    func allLanes() async throws -> [LaneSummary] {
        var cursor: String?
        var records: [LaneSummary] = []
        var identifiers = Set<String>()
        for _ in 0..<100 {
            var query = [URLQueryItem(name: "limit", value: "100")]
            if let cursor {
                query.append(URLQueryItem(name: "cursor", value: cursor))
            }
            let page: Page<LaneSummary> = try await get("/v1/lanes", query: query)
            for lane in page.items {
                guard identifiers.insert(lane.id).inserted else {
                    throw AppError.duplicateRecord
                }
                records.append(lane)
            }
            guard page.hasMore else { return records }
            guard let next = page.nextCursor, !next.isEmpty, next != cursor else {
                throw AppError.invalidCursor
            }
            cursor = next
        }
        throw AppError.invalidCursor
    }

    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        var query = [URLQueryItem(name: "limit", value: String(limit))]
        if let after {
            query.append(URLQueryItem(name: "after", value: String(after)))
        }
        return try await get("/v1/sessions/\(id)/events", query: query)
    }

    func laneEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        var query = [URLQueryItem(name: "limit", value: String(limit))]
        if let after { query.append(URLQueryItem(name: "after", value: String(after))) }
        return try await get("/v1/lanes/\(id)/events", query: query)
    }

    func submitCommand(id: String, objective: String) async throws -> NodeCommand {
        try await submitCommand(id: id, objective: objective, laneID: nil)
    }

    func continueLane(id: String, laneID: String, objective: String) async throws -> NodeCommand {
        try await submitCommand(id: id, objective: objective, laneID: laneID)
    }

    private func submitCommand(id: String, objective: String, laneID: String?) async throws -> NodeCommand {
        var body: [String: Any] = ["command_id": id, "objective": objective]
        if let laneID { body["lane_id"] = laneID }
        return try await send(
            "/v1/commands", method: "POST", query: [], body: body, timeout: 600
        )
    }

    func commandStatus(id: String) async throws -> NodeCommand {
        try await get("/v1/commands/\(id)", query: [])
    }

    func approvals() async throws -> [NodeApproval] {
        let page: ApprovalPage = try await get("/v1/approvals", query: [])
        return page.items
    }

    func resolveApproval(id: String, approved: Bool, contentHash: String) async throws -> NodeApprovalDecision {
        try await send(
            "/v1/approvals/\(id)",
            method: "POST",
            query: [],
            body: ["approved": approved, "content_hash": contentHash],
            timeout: 30
        )
    }

    func proposals() async throws -> [NodeProposal] {
        let page: ProposalPage = try await get("/v1/proposals", query: [])
        return page.items
    }

    func resolveProposal(id: String, approved: Bool, contentHash: String) async throws -> NodeProposalDecision {
        try await send(
            "/v1/proposals/\(id)",
            method: "POST",
            query: [],
            body: ["approved": approved, "content_hash": contentHash],
            timeout: 600
        )
    }

    func artifacts(laneID: String) async throws -> [EvidenceSummary] {
        let items: [NodeWorkItem] = try await allItems("/v1/lanes/\(laneID)/work-items")
        var records: [EvidenceSummary] = []
        var identifiers = Set<String>()
        for item in items {
            let evidence: [EvidenceSummary] = try await allItems("/v1/work-items/\(item.id)/evidence")
            for record in evidence where record.kind == "acceptance_success" && isRelativeArtifact(record.artifactLocation) {
                guard identifiers.insert(record.id).inserted else { throw AppError.duplicateRecord }
                records.append(record)
            }
        }
        return records.sorted { ($0.createdAt, $0.id) > ($1.createdAt, $1.id) }
    }

    func artifact(id: String) async throws -> NodeArtifact {
        try await send(
            "/v1/artifacts/\(id)", method: "GET", query: [], body: nil, timeout: 120
        )
    }

    private func allItems<Model: Decodable & Identifiable>(_ path: String) async throws -> [Model] where Model.ID == String {
        var cursor: String?
        var records: [Model] = []
        var identifiers = Set<String>()
        for _ in 0..<100 {
            var query = [URLQueryItem(name: "limit", value: "100")]
            if let cursor { query.append(URLQueryItem(name: "cursor", value: cursor)) }
            let page: Page<Model> = try await get(path, query: query)
            for record in page.items {
                guard identifiers.insert(record.id).inserted else { throw AppError.duplicateRecord }
                records.append(record)
            }
            guard page.hasMore else { return records }
            guard let next = page.nextCursor, !next.isEmpty, next != cursor else {
                throw AppError.invalidCursor
            }
            cursor = next
        }
        throw AppError.invalidCursor
    }

    private func isRelativeArtifact(_ location: String) -> Bool {
        !location.isEmpty && !location.hasPrefix("/") && !location.contains("://") &&
            !location.contains("\\") && !location.split(separator: "/").contains("..")
    }

    private func get<Model: Decodable>(_ path: String, query: [URLQueryItem]) async throws -> Model {
        try await send(path, method: "GET", query: query, body: nil, timeout: 10)
    }

    private func send<Model: Decodable>(
        _ path: String,
        method: String,
        query: [URLQueryItem],
        body: [String: Any]?,
        timeout: TimeInterval
    ) async throws -> Model {
        var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false)
        components?.path = path
        components?.queryItems = query.isEmpty ? nil : query
        guard let url = components?.url else {
            throw URLError(.badURL)
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.timeoutInterval = timeout
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("1", forHTTPHeaderField: "X-Genome-Protocol")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let body {
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        let (data, response) = try await session.data(for: request)
        guard let response = response as? HTTPURLResponse else {
            throw URLError(.badServerResponse)
        }
        guard (200..<300).contains(response.statusCode) else {
            let payload = try? JSONDecoder().decode(NodeErrorResponse.self, from: data)
            throw NodeClientError.http(response.statusCode, payload?.error.message ?? "HTTP \(response.statusCode)")
        }
        return try decoder.decode(Model.self, from: data)
    }
}

struct NodeErrorResponse: Decodable {
    struct Detail: Decodable {
        let code: String
        let message: String
    }
    let error: Detail
}

enum NodeClientError: LocalizedError {
    case http(Int, String)

    var errorDescription: String? {
        switch self {
        case .http(401, _):
            return "设备凭据已失效或被吊销，请重新配置该设备的独立 token"
        case .http(_, let message):
            return message
        }
    }
}

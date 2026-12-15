import Foundation

protocol NodeClient: Sendable {
    func status() async throws -> NodeStatus
    func allLanes() async throws -> [LaneSummary]
    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary>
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
            configuration.timeoutIntervalForResource = 30
            self.session = URLSession(configuration: configuration)
        }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        self.decoder = decoder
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

    private func get<Model: Decodable>(_ path: String, query: [URLQueryItem]) async throws -> Model {
        var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false)
        components?.path = path
        components?.queryItems = query
        guard let url = components?.url else {
            throw URLError(.badURL)
        }
        var request = URLRequest(url: url)
        request.httpMethod = "GET"
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("1", forHTTPHeaderField: "X-Genome-Protocol")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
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
        case .http(_, let message):
            return message
        }
    }
}

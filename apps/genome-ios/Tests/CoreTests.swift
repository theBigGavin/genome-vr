import Foundation

enum TestFailure: Error {
    case failed(String)
}

func expect(_ condition: @autoclosure () -> Bool, _ message: String) throws {
    if !condition() { throw TestFailure.failed(message) }
}

final class URLProtocolStub: URLProtocol {
    static var handler: ((URLRequest) throws -> Data)?

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        do {
            let data = try Self.handler?(request) ?? Data()
            let url = request.url!
            let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: ["Content-Type": "application/json"])!
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: data)
            client?.urlProtocolDidFinishLoading(self)
        } catch {
            client?.urlProtocol(self, didFailWithError: error)
        }
    }

    override func stopLoading() {}
}

@MainActor
@main
struct CoreTests {
    static func main() async throws {
        try await testHTTPClientAndPagination()
        try await testStoreRefresh()
        try testProfilePersistence()
        try testLanePresentation()
        print("Genome iOS core tests passed")
    }

    private static func testHTTPClientAndPagination() async throws {
        var requests: [URLRequest] = []
        URLProtocolStub.handler = { request in
            requests.append(request)
            let url = request.url!
            switch url.path {
            case "/v1/status":
                return Data(#"{"version":"0.9.0","model":"test","session":"default","lanes":3,"background_active":1,"pending_proposals":0,"pending_approval_count":0,"tool_count":8}"#.utf8)
            case "/v1/lanes":
                if url.query?.contains("cursor=next") == true {
                    return Data(#"{"items":[{"id":"lane-3","objective":"第三项","summary":null,"updated_at":"2026-12-15T00:00:00Z","latest_work_status":"pending"}],"next_cursor":null,"has_more":false}"#.utf8)
                }
                return Data(#"{"items":[{"id":"lane-1","objective":"第一项","summary":null,"updated_at":"2026-12-15T00:00:00Z","latest_work_status":"succeeded"},{"id":"lane-2","objective":"第二项","summary":null,"updated_at":"2026-12-15T00:00:00Z","latest_work_status":"running"}],"next_cursor":"next","has_more":true}"#.utf8)
            case "/v1/sessions/default/events":
                return Data(#"{"items":[{"seq":2,"recorded_at":null,"role":"assistant","content_chars":4,"content_preview":"完成","tool_call_count":0}],"next_cursor":2,"has_more":false}"#.utf8)
            default:
                throw URLError(.badURL)
            }
        }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [URLProtocolStub.self]
        let client = HTTPNodeClient(
            baseURL: URL(string: "http://127.0.0.1:18080")!,
            token: "synthetic-token",
            session: URLSession(configuration: configuration)
        )
        let status = try await client.status()
        try expect(status.backgroundActive == 1, "状态 snake_case 解码失败")
        let lanes = try await client.allLanes()
        try expect(lanes.map(\.id) == ["lane-1", "lane-2", "lane-3"], "分页结果不完整")
        let events = try await client.sessionEvents(id: "default", after: 1, limit: 50)
        try expect(events.items.first?.seq == 2, "事件游标解码失败")
        try expect(requests.allSatisfy { $0.value(forHTTPHeaderField: "Authorization") == "Bearer synthetic-token" }, "认证头缺失")
        try expect(requests.allSatisfy { $0.value(forHTTPHeaderField: "X-Genome-Protocol") == "1" }, "协议头缺失")
    }

    private static func testStoreRefresh() async throws {
        let store = NodeStore(client: PreviewNodeClient())
        store.refresh()
        for _ in 0..<100 {
            if store.phase == .ready { break }
            try await Task.sleep(for: .milliseconds(10))
        }
        try expect(store.phase == .ready, "NodeStore 没有进入 ready")
        try expect(store.lanes.count == 2, "NodeStore Lane 数量错误")
        try expect(store.status?.version == "0.9.0", "NodeStore 状态错误")
    }

    private static func testProfilePersistence() throws {
        let suite = "genome.tests.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            throw TestFailure.failed("无法创建测试 UserDefaults")
        }
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = ProfileStore(defaults: defaults)
        let initial = try store.load()
        try expect(initial == nil, "初始配置应为空")
        var profile = NodeProfile.initial
        profile.frpsHost = "frps.test"
        try store.save(profile)
        let restored = try store.load()
        try expect(restored == profile, "节点配置保存后无法恢复")
    }

    private static func testLanePresentation() throws {
        try expect(LanePresentation.statusKind("succeeded") == .success, "成功状态语义错误")
        try expect(LanePresentation.statusKind("FAILED") == .failure, "失败状态语义错误")
        try expect(LanePresentation.statusKind("needs_intervention") == .warning, "人工介入状态语义错误")
        try expect(LanePresentation.statusKind("running") == .active, "运行状态语义错误")
        let timestamp = LanePresentation.timestamp(
            "2026-12-11T08:29:40.423565+00:00",
            timeZone: TimeZone(identifier: "Asia/Shanghai")!
        )
        try expect(timestamp == "12-11 16:29", "时间格式错误：\(timestamp)")
        try expect(LanePresentation.timestamp("not-a-time") == "not-a-time", "非法时间不应被吞掉")
    }
}

private struct PreviewNodeClient: NodeClient {
    func status() async throws -> NodeStatus {
        NodeStatus(version: "0.9.0", model: "test", session: "default", lanes: 2, backgroundActive: 0, pendingProposals: 0, pendingApprovalCount: 0, toolCount: 8)
    }

    func allLanes() async throws -> [LaneSummary] {
        [
            LaneSummary(id: "1", objective: "A", summary: nil, updatedAt: "now", latestWorkStatus: "succeeded"),
            LaneSummary(id: "2", objective: "B", summary: nil, updatedAt: "now", latestWorkStatus: "running"),
        ]
    }

    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        EventPage(items: [], nextCursor: nil, hasMore: false)
    }
}

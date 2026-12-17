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
        try await testArtifacts()
        try await testProposalClient()
        try await testFollowUpPersistence()
        print("Genome iOS core tests passed")
    }

    private static func testHTTPClientAndPagination() async throws {
        var requests: [URLRequest] = []
        URLProtocolStub.handler = { request in
            requests.append(request)
            let url = request.url!
            switch url.path {
            case "/v1/version":
                return Data(#"{"command_submission":true,"remote_approval":true,"capabilities":["lane_events","lane_continue"]}"#.utf8)
            case "/v1/approvals":
                return Data(#"{"items":[{"id":"approval-1","kind":"write","detail":"原变更","content_hash":"sha256:abc"}]}"#.utf8)
            case "/v1/approvals/approval-1":
                return Data(#"{"id":"approval-1","approved":true}"#.utf8)
            case "/v1/commands":
                return Data(#"{"id":"command-1","status":"waiting_confirmation","message":"提案等待确认","lane_id":null,"proposal_id":"proposal-1"}"#.utf8)
            case "/v1/commands/command-1":
                return Data(#"{"id":"command-1","status":"waiting_confirmation","message":"提案等待确认","lane_id":null,"proposal_id":"proposal-1"}"#.utf8)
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
        let capabilities = try await client.capabilities()
        try expect(capabilities.commandSubmission, "命令能力解码失败")
        try expect(capabilities.laneEventSupport && capabilities.laneContinueSupport, "Lane 详情能力解码失败")
        let legacyCapabilities = try JSONDecoder().decode(NodeCapabilities.self, from: Data("{}".utf8))
        try expect(!legacyCapabilities.commandSubmission, "旧节点缺少能力字段时必须保持只读")
        try expect(!legacyCapabilities.laneEventSupport && !legacyCapabilities.laneContinueSupport, "旧节点必须关闭详情和追问")
        try expect(capabilities.remoteApproval && !legacyCapabilities.remoteApproval, "审批能力或默认值错误")
        let approvals = try await client.approvals()
        try expect(approvals.first?.contentHash == "sha256:abc", "审批内容哈希解码失败")
        let decision = try await client.resolveApproval(id: "approval-1", approved: true, contentHash: "sha256:abc")
        try expect(decision.approved, "审批裁决未按原值返回")
        let command = try await client.submitCommand(id: "command-1", objective: "测试任务")
        try expect(command.proposalId == "proposal-1", "提交命令未返回原提案")
        let stored = try await client.commandStatus(id: "command-1")
        try expect(stored == command, "命令状态查询不一致")
        try expect(requests.contains { $0.httpMethod == "POST" && $0.url?.path == "/v1/commands" }, "提交未使用 POST")
        try expect(requests.allSatisfy { $0.value(forHTTPHeaderField: "Authorization") == "Bearer synthetic-token" }, "认证头缺失")
        try expect(requests.allSatisfy { $0.value(forHTTPHeaderField: "X-Genome-Protocol") == "1" }, "协议头缺失")
    }

    private static func testArtifacts() async throws {
        URLProtocolStub.handler = { request in
            switch request.url!.path {
            case "/v1/lanes/lane-1/work-items":
                if request.url?.query?.contains("cursor=next") == true {
                    return Data(#"{"items":[{"id":"item-2"}],"next_cursor":null,"has_more":false}"#.utf8)
                }
                return Data(#"{"items":[{"id":"item-1"}],"next_cursor":"next","has_more":true}"#.utf8)
            case "/v1/work-items/item-1/evidence":
                return Data(#"{"items":[{"id":"evidence-1","work_item_id":"item-1","kind":"acceptance_success","artifact_location":"remote-approval.txt","content_hash":"sha256:7af227b174cc44f1c369b575e2b77cac4744611cd2e2bf123ce63643fee0741b","description":"真实文件","has_structured_payload":false,"created_at":"now"}],"has_more":false}"#.utf8)
            case "/v1/work-items/item-2/evidence":
                return Data(#"{"items":[],"next_cursor":null,"has_more":false}"#.utf8)
            case "/v1/artifacts/evidence-1":
                return Data(#"{"id":"evidence-1","work_item_id":"item-1","file_name":"remote-approval.txt","size":12,"content_hash":"sha256:7af227b174cc44f1c369b575e2b77cac4744611cd2e2bf123ce63643fee0741b","content_base64":"cmVhbC1jb250ZW50"}"#.utf8)
            default:
                throw URLError(.badURL)
            }
        }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [URLProtocolStub.self]
        let client = HTTPNodeClient(
            baseURL: URL(string: "http://127.0.0.1:18080")!, token: "token",
            session: URLSession(configuration: configuration)
        )
        let records = try await client.artifacts(laneID: "lane-1")
        try expect(records.map(\.id) == ["evidence-1"], "产物分页或过滤错误")
        let artifact = try await client.artifact(id: "evidence-1")
        let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let saved = try ArtifactSaver.save(artifact, nodeID: "node-1", directory: directory)
        let savedData = try Data(contentsOf: saved)
        try expect(savedData == Data("real-content".utf8), "保存后内容不一致")
        let invalid = [
            NodeArtifact(id: artifact.id, workItemId: artifact.workItemId, fileName: "../escape", size: artifact.size, contentHash: artifact.contentHash, contentBase64: artifact.contentBase64),
            NodeArtifact(id: artifact.id, workItemId: artifact.workItemId, fileName: "bad.txt", size: artifact.size, contentHash: artifact.contentHash, contentBase64: "!!!"),
            NodeArtifact(id: artifact.id, workItemId: artifact.workItemId, fileName: "bad.txt", size: artifact.size, contentHash: "sha256:wrong", contentBase64: artifact.contentBase64),
        ]
        for record in invalid {
            var rejected = false
            do { _ = try ArtifactSaver.save(record, nodeID: "node-2", directory: directory) } catch { rejected = true }
            try expect(rejected, "非法产物未被拒绝")
        }
        try expect(!FileManager.default.fileExists(atPath: directory.appending(path: "Genome/node-2").path), "拒绝前不得创建产物目录")
        let legacy = try JSONDecoder().decode(NodeCapabilities.self, from: Data("{}".utf8))
        try expect(!legacy.artifactDownload, "旧节点产物能力必须默认关闭")
        let revoked = NodeClientError.http(401, "缺少有效的 Bearer 凭据")
        try expect(revoked.localizedDescription.contains("失效或被吊销"), "双端应明确提示设备凭据失效")
    }

    private static func testProposalClient() async throws {
        URLProtocolStub.handler = { request in
            switch request.url!.path {
            case "/v1/proposals":
                return Data(#"{"items":[{"id":"proposal-1","action":"new_lane","objective":"真实任务","execution_input":"执行并验收","version":3,"content_hash":"sha256:current","created_at":"now","expires_at":null}]}"#.utf8)
            case "/v1/proposals/proposal-1":
                return Data(#"{"id":"proposal-1","approved":true,"status":"running","lane_id":"lane-1"}"#.utf8)
            case "/v1/lanes/lane-1/events":
                return Data(#"{"items":[{"seq":2,"recorded_at":"now","role":"assistant","content_chars":4,"content_preview":"完成","tool_call_count":1}],"next_cursor":2,"has_more":false}"#.utf8)
            case "/v1/commands":
                return Data(#"{"id":"follow-up-1","status":"waiting_confirmation","message":"待确认","lane_id":"lane-1","proposal_id":"proposal-2"}"#.utf8)
            default:
                throw URLError(.badURL)
            }
        }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [URLProtocolStub.self]
        let client = HTTPNodeClient(
            baseURL: URL(string: "http://127.0.0.1:18080")!, token: "token",
            session: URLSession(configuration: configuration)
        )
        let proposal = try await client.proposals().first
        try expect(proposal?.version == 3, "提案版本解码失败")
        if let proposal {
            let decision = try await client.resolveProposal(id: proposal.id, approved: true, contentHash: proposal.contentHash)
            try expect(decision.status == "running" && decision.laneId == "lane-1", "提案裁决结果错误")
        } else {
            throw TestFailure.failed("提案列表为空")
        }
        let events = try await client.laneEvents(id: "lane-1", after: nil, limit: 100)
        try expect(events.items.first?.toolCallCount == 1, "Lane 时间线解码失败")
        let followUp = try await client.continueLane(id: "follow-up-1", laneID: "lane-1", objective: "补充说明")
        try expect(followUp.proposalId == "proposal-2", "继续任务没有返回新提案")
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
        try expect(store.commandSubmission, "NodeStore 未读取命令能力")
        try expect(store.laneEventSupport && store.laneContinueSupport, "NodeStore 未读取 Lane 详情能力")
        store.clear()
        try expect(store.status == nil && store.lanes.isEmpty, "切换节点前必须清除旧节点数据")
        try expect(store.phase == .idle && store.lastUpdated == nil, "清除后不得保留旧节点更新状态")
        try expect(!store.commandSubmission, "切换节点前必须清除旧节点命令能力")
        try expect(!store.laneEventSupport && !store.laneContinueSupport, "切换节点前必须清除 Lane 详情能力")
    }

    private static func testProfilePersistence() throws {
        let suite = "genome.tests.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            throw TestFailure.failed("无法创建测试 UserDefaults")
        }
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = ProfileStore(defaults: defaults)
        let initial = try store.load()
        try expect(initial.profiles.isEmpty && initial.selectedProfile == nil, "初始注册表应为空")

        var first = NodeProfile.initial
        first.frpsHost = "frps.test"
        var second = NodeProfile(
            id: "office", name: "办公室", frpsHost: "frps.test", frpsPort: 7000,
            serverName: "genome-office", visitorPort: 28081
        )
        var registry = NodeRegistry()
        try registry.upsert(first)
        try registry.upsert(second)
        try expect(registry.selectedProfile == second, "新增后应选中第二个节点")
        try expect(registry.select(first.id), "已注册节点应可选择")
        try expect(!registry.select("missing"), "未知节点不得静默选中")
        try store.save(registry)
        let restored = try store.load()
        try expect(restored.profiles == [first, second], "多节点配置保存后无法恢复")
        try expect(restored.selectedProfile == first, "节点选择保存后无法恢复")

        second.visitorPort = first.visitorPort
        var portRejected = false
        do { try registry.upsert(second) } catch { portRejected = true }
        try expect(portRejected, "不同节点不得共用 visitor 端口")
        second.visitorPort = 28081
        second.serverName = first.serverName
        var nameRejected = false
        do { try registry.upsert(second) } catch { nameRejected = true }
        try expect(nameRejected, "不同节点不得共用 serverName")

        let legacySuite = "genome.tests.\(UUID().uuidString)"
        guard let legacyDefaults = UserDefaults(suiteName: legacySuite) else {
            throw TestFailure.failed("无法创建旧配置测试 UserDefaults")
        }
        defer { legacyDefaults.removePersistentDomain(forName: legacySuite) }
        legacyDefaults.set(
            try JSONEncoder().encode(first),
            forKey: "genome.node.profile.v1"
        )
        let migrated = try ProfileStore(defaults: legacyDefaults).load()
        try expect(migrated.profiles == [first], "旧单节点配置迁移失败")
        try expect(migrated.selectedProfile == first, "旧配置迁移后未选中原节点")

        let drafts = CommandDraftStore(defaults: defaults)
        let draft = CommandDraft(id: "command-draft-1", nodeID: first.id, objective: "保留目标")
        try expect(drafts.load(nodeID: first.id) == nil, "初始命令草稿应为空")
        try drafts.save(draft)
        try expect(drafts.load(nodeID: first.id) == draft, "命令 ID 与目标未持久化")
        drafts.clear(nodeID: first.id)
        try expect(drafts.load(nodeID: first.id) == nil, "节点受理后草稿未清除")
    }

    private static func testFollowUpPersistence() async throws {
        let suite = "genome.follow-up.tests.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            throw TestFailure.failed("无法创建测试 UserDefaults")
        }
        defer { defaults.removePersistentDomain(forName: suite) }
        let drafts = CommandDraftStore(defaults: defaults)
        let model = AppModel(
            profileStore: ProfileStore(defaults: defaults),
            visitor: UnavailableFrpVisitor(),
            commandDrafts: drafts
        )
        let client = FollowUpClient()
        model.profile = .initial
        model.nodes.useClient(client)
        for _ in 0..<100 {
            if model.nodes.phase == .ready { break }
            try await Task.sleep(for: .milliseconds(10))
        }
        try expect(model.nodes.laneContinueSupport, "追问能力未就绪")
        let lane = LaneSummary(
            id: "draft-lane", objective: "验证失败恢复", summary: nil,
            updatedAt: "2026-12-17T00:00:00Z", latestWorkStatus: "succeeded"
        )
        model.showTaskDetail(lane)
        model.updateFollowUp("网络失败后的补充要求")
        await model.sendFollowUp()
        guard let commandID = model.lastFollowUpCommandID else {
            throw TestFailure.failed("网络失败前没有保存命令 ID")
        }
        try expect(model.followUpDraft == "网络失败后的补充要求", "失败后草稿被清空")
        let key = followUpDraftKey(nodeID: NodeProfile.initial.id, laneID: lane.id)
        let persisted = drafts.load(nodeID: key)
        try expect(persisted?.id == commandID, "失败命令未持久化")
        try expect(model.laneDetailMessage?.contains("沿用原命令 ID") == true, "失败提示没有说明重试语义")

        model.dismissTaskDetail()
        model.showTaskDetail(lane)
        try expect(model.followUpDraft == persisted?.objective, "重开详情没有恢复草稿")
        try expect(model.lastFollowUpCommandID == commandID, "重开详情改变了命令 ID")
        await model.sendFollowUp()
        let identifiers = await client.commandIDs
        try expect(identifiers == [commandID, commandID], "网络重试没有复用原 ID：\(identifiers)")
        try expect(drafts.load(nodeID: key) == nil, "明确受理后草稿未清除")
        try expect(model.followUpDraft.isEmpty, "受理后仍保留待提交草稿")

        let changed = followUpCommandDraft(
            existing: persisted,
            nodeID: NodeProfile.initial.id,
            laneID: lane.id,
            objective: "修改后的内容",
            newID: "changed-command"
        )
        try expect(changed.id == "changed-command", "修改内容后不应复用旧命令 ID")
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
    func capabilities() async throws -> NodeCapabilities {
        NodeCapabilities(commandSubmission: true, capabilities: ["lane_events", "lane_continue"])
    }

    func submitCommand(id: String, objective: String) async throws -> NodeCommand {
        NodeCommand(id: id, status: "waiting_confirmation", message: "等待确认", laneId: nil, proposalId: "proposal-1")
    }

    func commandStatus(id: String) async throws -> NodeCommand {
        NodeCommand(id: id, status: "waiting_confirmation", message: "等待确认", laneId: nil, proposalId: "proposal-1")
    }

    func approvals() async throws -> [NodeApproval] {
        []
    }

    func resolveApproval(id: String, approved: Bool, contentHash: String) async throws -> NodeApprovalDecision {
        NodeApprovalDecision(id: id, approved: approved)
    }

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


private actor FollowUpClient: NodeClient {
    var commandIDs: [String] = []
    private var failNext = true

    func capabilities() async throws -> NodeCapabilities {
        NodeCapabilities(commandSubmission: true, capabilities: ["lane_events", "lane_continue"])
    }

    func status() async throws -> NodeStatus {
        NodeStatus(
            version: "test", model: "test", session: "default", lanes: 1,
            backgroundActive: 0, pendingProposals: 0, pendingApprovalCount: 0, toolCount: 0
        )
    }

    func allLanes() async throws -> [LaneSummary] { [] }

    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        EventPage(items: [], nextCursor: nil, hasMore: false)
    }

    func laneEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        EventPage(items: [], nextCursor: nil, hasMore: false)
    }

    func submitCommand(id: String, objective: String) async throws -> NodeCommand {
        throw AppError.visitorUnavailable
    }

    func continueLane(id: String, laneID: String, objective: String) async throws -> NodeCommand {
        commandIDs.append(id)
        if failNext {
            failNext = false
            throw URLError(.networkConnectionLost)
        }
        return NodeCommand(
            id: id, status: "waiting_confirmation", message: "等待确认",
            laneId: laneID, proposalId: "proposal-after-retry"
        )
    }

    func commandStatus(id: String) async throws -> NodeCommand {
        throw AppError.visitorUnavailable
    }

    func approvals() async throws -> [NodeApproval] { [] }

    func resolveApproval(id: String, approved: Bool, contentHash: String) async throws -> NodeApprovalDecision {
        throw AppError.visitorUnavailable
    }

    func proposals() async throws -> [NodeProposal] { [] }

    func resolveProposal(id: String, approved: Bool, contentHash: String) async throws -> NodeProposalDecision {
        throw AppError.visitorUnavailable
    }

    func artifacts(laneID: String) async throws -> [EvidenceSummary] { [] }

    func artifact(id: String) async throws -> NodeArtifact {
        throw AppError.visitorUnavailable
    }
}

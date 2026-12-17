import Foundation

struct CommandDraft: Codable, Equatable, Sendable {
    var id: String
    var nodeID: String
    var objective: String
}

func followUpDraftKey(nodeID: String, laneID: String) -> String {
    "follow-up:\(nodeID):\(laneID)"
}

func followUpCommandDraft(
    existing: CommandDraft?,
    nodeID: String,
    laneID: String,
    objective: String,
    newID: String
) -> CommandDraft {
    let key = followUpDraftKey(nodeID: nodeID, laneID: laneID)
    if let existing, existing.nodeID == key, existing.objective == objective {
        return existing
    }
    return CommandDraft(id: newID, nodeID: key, objective: objective)
}

struct NodeCapabilities: Decodable, Equatable, Sendable {
    let commandSubmission: Bool
    let remoteApproval: Bool
    let artifactDownload: Bool
    let capabilities: [String]

    var laneEventSupport: Bool { capabilities.contains("lane_events") }
    var laneContinueSupport: Bool { commandSubmission && capabilities.contains("lane_continue") }

    init(
        commandSubmission: Bool,
        remoteApproval: Bool = false,
        artifactDownload: Bool = false,
        capabilities: [String] = []
    ) {
        self.commandSubmission = commandSubmission
        self.remoteApproval = remoteApproval
        self.artifactDownload = artifactDownload
        self.capabilities = capabilities
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        commandSubmission = try container.decodeIfPresent(Bool.self, forKey: .commandSubmission) ?? false
        remoteApproval = try container.decodeIfPresent(Bool.self, forKey: .remoteApproval) ?? false
        artifactDownload = try container.decodeIfPresent(Bool.self, forKey: .artifactDownload) ?? false
        capabilities = try container.decodeIfPresent([String].self, forKey: .capabilities) ?? []
    }

    private enum CodingKeys: String, CodingKey {
        case commandSubmission
        case remoteApproval
        case artifactDownload
        case capabilities
    }
}

struct NodeWorkItem: Decodable, Equatable, Identifiable, Sendable {
    let id: String
}

struct NodeArtifact: Decodable, Equatable, Identifiable, Sendable {
    let id: String
    let workItemId: String
    let fileName: String
    let size: Int
    let contentHash: String
    let contentBase64: String
}

struct NodeApproval: Decodable, Equatable, Identifiable, Sendable {
    let id: String
    let kind: String
    let detail: String
    let contentHash: String
}

struct NodeApprovalDecision: Decodable, Equatable, Sendable {
    let id: String
    let approved: Bool
}

struct NodeProposal: Decodable, Equatable, Identifiable, Sendable {
    let id: String
    let action: String
    let objective: String
    let executionInput: String
    let version: UInt64
    let contentHash: String
    let createdAt: String
    let expiresAt: String?
}

struct ProposalPage: Decodable, Sendable {
    let items: [NodeProposal]
}

struct NodeProposalDecision: Decodable, Equatable, Sendable {
    let id: String
    let approved: Bool
    let status: String
    let laneId: String?
}

struct ApprovalPage: Decodable, Sendable {
    let items: [NodeApproval]
}

struct NodeCommand: Decodable, Equatable, Identifiable, Sendable {
    let id: String
    let status: String
    let message: String
    let laneId: String?
    let proposalId: String?
}

struct NodeStatus: Decodable, Equatable, Sendable {
    let version: String
    let model: String
    let session: String
    let lanes: Int
    let backgroundActive: Int
    let pendingProposals: Int
    let pendingApprovalCount: Int
    let toolCount: Int
}

struct LaneSummary: Decodable, Identifiable, Equatable, Sendable {
    let id: String
    let objective: String
    let summary: String?
    let updatedAt: String
    let latestWorkStatus: String?
}

struct SessionEventSummary: Decodable, Identifiable, Equatable, Sendable {
    let seq: UInt64
    let recordedAt: String?
    let role: String
    let contentChars: Int
    let contentPreview: String
    let toolCallCount: Int

    var id: UInt64 { seq }
}

struct EvidenceSummary: Decodable, Identifiable, Equatable, Sendable {
    let id: String
    let workItemId: String
    let kind: String
    let artifactLocation: String
    let contentHash: String
    let description: String
    let hasStructuredPayload: Bool
    let createdAt: String
}

struct Page<Model: Decodable>: Decodable {
    let items: [Model]
    let nextCursor: String?
    let hasMore: Bool
}

struct EventPage<Model: Decodable>: Decodable {
    let items: [Model]
    let nextCursor: UInt64?
    let hasMore: Bool
}

struct NodeProfile: Codable, Equatable, Sendable {
    var id: String
    var name: String
    var frpsHost: String
    var frpsPort: Int
    var serverName: String
    var visitorPort: Int

    static let initial = NodeProfile(
        id: "mini1",
        name: "mini1",
        frpsHost: "",
        frpsPort: 7000,
        serverName: "genome-mini1",
        visitorPort: 28080
    )
}

struct NodeRegistry: Codable, Equatable, Sendable {
    var profiles: [NodeProfile] = []
    private(set) var selectedNodeID: String?

    var selectedProfile: NodeProfile? {
        profiles.first { $0.id == selectedNodeID }
    }

    init(profiles: [NodeProfile] = [], selectedNodeID: String? = nil) {
        self.profiles = profiles
        self.selectedNodeID = selectedNodeID
    }

    mutating func upsert(_ profile: NodeProfile) throws {
        if profiles.contains(where: { $0.id != profile.id && $0.serverName == profile.serverName }) {
            throw AppError.invalidProfile("serverName 已被其他节点使用")
        }
        if profiles.contains(where: { $0.id != profile.id && $0.visitorPort == profile.visitorPort }) {
            throw AppError.invalidProfile("visitor 端口已被其他节点使用")
        }
        if let index = profiles.firstIndex(where: { $0.id == profile.id }) {
            profiles[index] = profile
        } else {
            profiles.append(profile)
        }
        selectedNodeID = profile.id
    }

    @discardableResult
    mutating func select(_ id: String) -> Bool {
        guard profiles.contains(where: { $0.id == id }) else { return false }
        selectedNodeID = id
        return true
    }
}

enum LoadPhase: Equatable {
    case idle
    case loading
    case ready
    case failed(String)
}

enum AppError: LocalizedError, Equatable {
    case missingProfile
    case missingCredentials
    case invalidProfile(String)
    case visitorUnavailable
    case duplicateRecord
    case invalidCursor
    case paginationLimit

    var errorDescription: String? {
        switch self {
        case .missingProfile:
            return "请先配置 mini1 节点"
        case .missingCredentials:
            return "请配置网关 token 和 frp secretKey"
        case .invalidProfile(let reason):
            return reason
        case .visitorUnavailable:
            return "当前构建没有可用的 frpc visitor"
        case .duplicateRecord:
            return "节点返回了重复记录，已停止分页"
        case .invalidCursor:
            return "节点分页游标无效"
        case .paginationLimit:
            return "任务时间线超过 100 页上限，请缩小读取范围"
        }
    }
}

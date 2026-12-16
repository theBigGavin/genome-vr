#if DEBUG
import Foundation

struct PreviewNodeClient: NodeClient {
    func capabilities() async throws -> NodeCapabilities {
        NodeCapabilities(commandSubmission: true)
    }

    func submitCommand(id: String, objective: String) async throws -> NodeCommand {
        NodeCommand(id: id, status: "waiting_confirmation", message: "预览提案等待确认", laneId: nil, proposalId: "preview-proposal")
    }

    func commandStatus(id: String) async throws -> NodeCommand {
        NodeCommand(id: id, status: "waiting_confirmation", message: "预览提案等待确认", laneId: nil, proposalId: "preview-proposal")
    }

    func approvals() async throws -> [NodeApproval] {
        []
    }

    func resolveApproval(id: String, approved: Bool, contentHash: String) async throws -> NodeApprovalDecision {
        NodeApprovalDecision(id: id, approved: approved)
    }

    func status() async throws -> NodeStatus {
        try await Task.sleep(for: .milliseconds(150))
        return NodeStatus(
            version: "0.9.0",
            model: "preview-model",
            session: "default",
            lanes: 2,
            backgroundActive: 1,
            pendingProposals: 0,
            pendingApprovalCount: 1,
            toolCount: 8
        )
    }

    func allLanes() async throws -> [LaneSummary] {
        [
            LaneSummary(
                id: "preview-repair",
                objective: "修复并验证真实 Rust 工程",
                summary: "实现已完成，测试证据有效。",
                updatedAt: "2026-12-15T09:00:00Z",
                latestWorkStatus: "succeeded"
            ),
            LaneSummary(
                id: "preview-video",
                objective: "生成带字幕的演示视频",
                summary: "正在检查媒体产物与音轨。",
                updatedAt: "2026-12-15T08:30:00Z",
                latestWorkStatus: "running"
            ),
        ]
    }

    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        EventPage(items: [], nextCursor: nil, hasMore: false)
    }
}
#endif

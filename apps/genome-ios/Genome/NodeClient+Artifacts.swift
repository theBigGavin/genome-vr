import Foundation

extension NodeClient {
    func continueLane(id: String, laneID: String, objective: String) async throws -> NodeCommand {
        throw AppError.visitorUnavailable
    }

    func laneEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        throw AppError.visitorUnavailable
    }

    func proposals() async throws -> [NodeProposal] {
        throw AppError.visitorUnavailable
    }

    func resolveProposal(id: String, approved: Bool, contentHash: String) async throws -> NodeProposalDecision {
        throw AppError.visitorUnavailable
    }

    func artifacts(laneID: String) async throws -> [EvidenceSummary] {
        throw AppError.visitorUnavailable
    }

    func artifact(id: String) async throws -> NodeArtifact {
        throw AppError.visitorUnavailable
    }
}

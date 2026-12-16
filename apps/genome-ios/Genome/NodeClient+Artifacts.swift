import Foundation

extension NodeClient {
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

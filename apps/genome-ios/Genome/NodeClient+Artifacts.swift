import Foundation

extension NodeClient {
    func artifacts(laneID: String) async throws -> [EvidenceSummary] {
        throw AppError.visitorUnavailable
    }

    func artifact(id: String) async throws -> NodeArtifact {
        throw AppError.visitorUnavailable
    }
}

import Foundation

protocol FrpVisitor: Sendable {
    func start(profile: NodeProfile, secret: String, frpsToken: String?) async throws -> URL
    func stop() async
}

struct UnavailableFrpVisitor: FrpVisitor {
    func start(profile: NodeProfile, secret: String, frpsToken: String?) async throws -> URL {
        throw AppError.visitorUnavailable
    }

    func stop() async {}
}

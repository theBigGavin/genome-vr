import Foundation

@MainActor
@Observable
final class AppModel {
    let nodes: NodeStore
    var profiles: [NodeProfile] = []
    var profile: NodeProfile?
    var showingSettings = false
    var editingProfile: NodeProfile?
    var isConnecting = false
    var connectionError: String?
    var expandedLanes: Set<String> = []

    private let profileStore: ProfileStore
    private let keychain: KeychainStore
    private let visitor: any FrpVisitor
    private var didLoad = false
    private var connectionGeneration = 0

    init(
        profileStore: ProfileStore = ProfileStore(),
        keychain: KeychainStore = KeychainStore(),
        visitor: any FrpVisitor = UnavailableFrpVisitor()
    ) {
        self.profileStore = profileStore
        self.keychain = keychain
        self.visitor = visitor
        self.nodes = NodeStore(client: UnavailableNodeClient())
    }

    func load() {
        guard !didLoad else { return }
        didLoad = true
        do {
            let registry = try profileStore.load()
            profiles = registry.profiles
            profile = registry.selectedProfile
        } catch {
            connectionError = "无法读取节点配置：\(error.localizedDescription)"
        }
        if profile == nil {
            editingProfile = nil
            showingSettings = profiles.isEmpty
        } else {
            Task { await connect() }
        }
    }

    func showSettings() {
        editingProfile = profile
        showingSettings = true
    }

    func showAddNode() {
        editingProfile = nil
        showingSettings = true
    }

    func dismissSettings() {
        showingSettings = false
    }

    func selectNode(_ id: String) {
        guard let selected = profiles.first(where: { $0.id == id }), selected.id != profile?.id else { return }
        do {
            var registry = NodeRegistry(profiles: profiles, selectedNodeID: profile?.id)
            guard registry.select(id) else { return }
            try profileStore.save(registry)
            profile = selected
            expandedLanes = []
            Task { await connect() }
        } catch {
            connectionError = "无法保存节点选择：\(error.localizedDescription)"
        }
    }

    func connect() async {
        connectionGeneration += 1
        let generation = connectionGeneration
        guard let profile else {
            showAddNode()
            return
        }
        nodes.clear()
        isConnecting = true
        connectionError = nil
        do {
            guard let token = try keychain.get(account: keychain.gatewayAccount(nodeID: profile.id)),
                  let secret = try keychain.get(account: keychain.frpAccount(nodeID: profile.id)) else {
                throw AppError.missingCredentials
            }
            let frpsToken = try keychain.get(account: keychain.frpsAuthAccount(nodeID: profile.id))
            await visitor.stop()
            let url = try await visitor.start(profile: profile, secret: secret, frpsToken: frpsToken)
            guard generation == connectionGeneration else { return }
            nodes.useClient(HTTPNodeClient(baseURL: url, token: token))
        } catch {
            guard generation == connectionGeneration else { return }
            nodes.fail(error)
            connectionError = error.localizedDescription
        }
        isConnecting = false
    }

    func saveProfile(
        _ draft: NodeProfile,
        gatewayToken: String,
        frpSecret: String,
        frpsToken: String
    ) async {
        do {
            try validate(draft)
            if !gatewayToken.isEmpty {
                try keychain.set(gatewayToken, account: keychain.gatewayAccount(nodeID: draft.id))
            }
            if !frpSecret.isEmpty {
                try keychain.set(frpSecret, account: keychain.frpAccount(nodeID: draft.id))
            }
            if !frpsToken.isEmpty {
                try keychain.set(frpsToken, account: keychain.frpsAuthAccount(nodeID: draft.id))
            }
            guard try keychain.get(account: keychain.gatewayAccount(nodeID: draft.id)) != nil,
                  try keychain.get(account: keychain.frpAccount(nodeID: draft.id)) != nil else {
                throw AppError.missingCredentials
            }
            var registry = NodeRegistry(profiles: profiles, selectedNodeID: profile?.id)
            try registry.upsert(draft)
            try profileStore.save(registry)
            profiles = registry.profiles
            profile = draft
            editingProfile = nil
            showingSettings = false
            await connect()
        } catch {
            connectionError = error.localizedDescription
        }
    }

    func toggleLane(_ id: String) {
        if expandedLanes.contains(id) {
            expandedLanes.remove(id)
        } else {
            expandedLanes.insert(id)
        }
    }

    private func validate(_ profile: NodeProfile) throws {
        guard !profile.id.trimmingCharacters(in: .whitespaces).isEmpty,
              !profile.name.trimmingCharacters(in: .whitespaces).isEmpty,
              !profile.frpsHost.trimmingCharacters(in: .whitespaces).isEmpty,
              !profile.serverName.trimmingCharacters(in: .whitespaces).isEmpty else {
            throw AppError.invalidProfile("节点名称、frps 地址和 serverName 不能为空")
        }
        guard (1...65535).contains(profile.frpsPort),
              (1...65535).contains(profile.visitorPort) else {
            throw AppError.invalidProfile("端口必须在 1–65535 之间")
        }
    }
}

private struct UnavailableNodeClient: NodeClient {
    func status() async throws -> NodeStatus {
        throw AppError.visitorUnavailable
    }

    func allLanes() async throws -> [LaneSummary] {
        throw AppError.visitorUnavailable
    }

    func sessionEvents(id: String, after: UInt64?, limit: Int) async throws -> EventPage<SessionEventSummary> {
        throw AppError.visitorUnavailable
    }
}

#if DEBUG
extension AppModel {
    static func preview() -> AppModel {
        let model = AppModel()
        model.profile = .initial
        model.profiles = [.initial]
        model.didLoad = true
        model.nodes.useClient(PreviewNodeClient())
        return model
    }
}
#endif

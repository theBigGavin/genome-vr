import Foundation
import Security

struct ProfileStore: @unchecked Sendable {
    private let defaults: UserDefaults
    private let registryKey = "genome.node.registry.v2"
    private let legacyProfileKey = "genome.node.profile.v1"

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    func load() throws -> NodeRegistry {
        if let data = defaults.data(forKey: registryKey) {
            return try JSONDecoder().decode(NodeRegistry.self, from: data)
        }
        if let data = defaults.data(forKey: legacyProfileKey) {
            let profile = try JSONDecoder().decode(NodeProfile.self, from: data)
            return NodeRegistry(profiles: [profile], selectedNodeID: profile.id)
        }
        return NodeRegistry()
    }

    func save(_ registry: NodeRegistry) throws {
        defaults.set(try JSONEncoder().encode(registry), forKey: registryKey)
    }
}

struct CommandDraftStore: @unchecked Sendable {
    private let defaults: UserDefaults
    private let prefix = "genome.command.draft.v1."

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    func load(nodeID: String) -> CommandDraft? {
        guard let data = defaults.data(forKey: prefix + nodeID) else { return nil }
        return try? JSONDecoder().decode(CommandDraft.self, from: data)
    }

    func save(_ draft: CommandDraft) throws {
        defaults.set(try JSONEncoder().encode(draft), forKey: prefix + draft.nodeID)
    }

    func clear(nodeID: String) {
        defaults.removeObject(forKey: prefix + nodeID)
    }
}

struct KeychainStore: Sendable {
    private let service = "com.thebiggavin.genome.credentials"

    func set(_ value: String, account: String) throws {
        let query = baseQuery(account: account)
        let attributes = [kSecValueData as String: Data(value.utf8)]
        let status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            var item = query
            item[kSecValueData as String] = Data(value.utf8)
            try check(SecItemAdd(item as CFDictionary, nil))
        } else {
            try check(status)
        }
    }

    func get(account: String) throws -> String? {
        var query = baseQuery(account: account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        try check(status)
        guard let data = result as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    func gatewayAccount(nodeID: String) -> String { "gateway:\(nodeID)" }
    func frpAccount(nodeID: String) -> String { "frp-secret:\(nodeID)" }
    func frpsAuthAccount(nodeID: String) -> String { "frps-auth:\(nodeID)" }

    private func baseQuery(account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }

    private func check(_ status: OSStatus) throws {
        guard status == errSecSuccess else {
            throw PersistenceError.keychain(status)
        }
    }
}

enum PersistenceError: LocalizedError {
    case keychain(OSStatus)

    var errorDescription: String? {
        switch self {
        case .keychain(let status):
            return "无法保存 Keychain 凭据（\(status)）"
        }
    }
}

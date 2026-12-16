import CryptoKit
import Foundation

enum ArtifactSaveError: LocalizedError, Equatable {
    case invalidFileName
    case invalidBase64
    case sizeMismatch
    case hashMismatch

    var errorDescription: String? {
        switch self {
        case .invalidFileName: "产物文件名不安全"
        case .invalidBase64: "产物 Base64 内容无效"
        case .sizeMismatch: "产物实际大小与记录不一致"
        case .hashMismatch: "产物 SHA-256 与验收记录不一致，未保存"
        }
    }
}

enum ArtifactSaver {
    static func save(
        _ artifact: NodeArtifact,
        nodeID: String,
        directory: URL = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
    ) throws -> URL {
        try validateComponent(nodeID)
        try validateComponent(artifact.fileName)
        guard let bytes = Data(base64Encoded: artifact.contentBase64) else {
            throw ArtifactSaveError.invalidBase64
        }
        guard bytes.count == artifact.size else { throw ArtifactSaveError.sizeMismatch }
        let digest = SHA256.hash(data: bytes).map { String(format: "%02x", $0) }.joined()
        guard "sha256:\(digest)" == artifact.contentHash else { throw ArtifactSaveError.hashMismatch }
        let targetDirectory = directory.appending(path: "Genome", directoryHint: .isDirectory)
            .appending(path: nodeID, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: targetDirectory, withIntermediateDirectories: true)
        let target = targetDirectory.appending(path: artifact.fileName)
        try bytes.write(to: target, options: .atomic)
        return target
    }

    private static func validateComponent(_ value: String) throws {
        guard !value.isEmpty, value != ".", value != "..",
              !value.contains("/"), !value.contains("\\"), !value.contains("\0") else {
            throw ArtifactSaveError.invalidFileName
        }
    }
}

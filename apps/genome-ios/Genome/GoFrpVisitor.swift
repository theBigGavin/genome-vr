import Foundation

#if canImport(FrpMobile)
import FrpMobile
#endif

final class GoFrpVisitor: FrpVisitor, @unchecked Sendable {
    private let lock = NSLock()
    #if canImport(FrpMobile)
    private var current: FrpmobileVisitor?
    #endif

    func start(profile: NodeProfile, secret: String, frpsToken: String?) async throws -> URL {
        #if canImport(FrpMobile)
        await stop()
        var payload: [String: Any] = [
            "serverAddress": profile.frpsHost,
            "serverPort": profile.frpsPort,
            "serverName": profile.serverName,
            "secretKey": secret,
            "bindPort": profile.visitorPort,
        ]
        if let frpsToken, !frpsToken.isEmpty {
            payload["authToken"] = frpsToken
        }
        let data = try JSONSerialization.data(withJSONObject: payload)
        guard let json = String(data: data, encoding: .utf8) else {
            throw AppError.invalidProfile("无法编码 visitor 配置")
        }
        var error: NSError?
        guard let visitor = FrpmobileNewVisitor(json, &error) else {
            throw error ?? AppError.visitorUnavailable
        }
        try visitor.start()
        lock.withLock { current = visitor }
        do {
            return try await waitUntilReady(visitor: visitor)
        } catch {
            visitor.stop()
            lock.withLock { current = nil }
            throw error
        }
        #else
        throw AppError.visitorUnavailable
        #endif
    }

    func stop() async {
        #if canImport(FrpMobile)
        let visitor = lock.withLock {
            let current = self.current
            self.current = nil
            return current
        }
        visitor?.stop()
        #endif
    }

    #if canImport(FrpMobile)
    private func waitUntilReady(visitor: FrpmobileVisitor) async throws -> URL {
        guard let url = URL(string: visitor.localURL()) else {
            throw URLError(.badURL)
        }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.connectionProxyDictionary = [:]
        configuration.timeoutIntervalForRequest = 2
        let session = URLSession(configuration: configuration)
        let deadline = ContinuousClock.now + .seconds(15)
        while ContinuousClock.now < deadline {
            let message = visitor.lastError()
            if !message.isEmpty {
                throw AppError.invalidProfile(message)
            }
            do {
                let request = URLRequest(url: url.appendingPathComponent("v1/version"))
                let (_, response) = try await session.data(for: request)
                if let response = response as? HTTPURLResponse, response.statusCode == 200 {
                    return url
                }
            } catch {
                // 启动期间端口尚未监听时只在剩余预算内重试。
            }
            try await Task.sleep(for: .milliseconds(150))
        }
        throw AppError.invalidProfile("STCP visitor 在 15 秒内未就绪")
    }
    #endif
}

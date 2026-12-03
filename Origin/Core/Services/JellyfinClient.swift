import Foundation
import OriginCore

/// Jellyfin、Emby 与飞牛影视的登录入口。接口细节在 Rust 核心里，登录后的浏览和播放走 `CoreServerClient`。
enum JellyfinClient {
    nonisolated struct PublicInfo: Sendable {
        let serverName: String?
        let version: String?
        let productName: String?
        let operatingSystem: String?
        let id: String?
    }

    struct AuthResult: Sendable {
        let userID: String
        let username: String
        let token: String
        let serverName: String
    }

    /// 探测服务器类型（Jellyfin / Emby / 飞牛影视）
    nonisolated static func probe(baseURL: URL, timeout: TimeInterval = 10, allowsInsecureTLS: Bool = false) async throws -> (ServerKind, PublicInfo) {
        let info = try await CoreError.call {
            try await probeServer(transport: PlainTransport.of(allowsInsecureTLS: allowsInsecureTLS), baseUrl: baseURL.absoluteString, timeout: timeout)
        }
        let details = PublicInfo(
            serverName: info.serverName, version: info.version, productName: info.productName,
            operatingSystem: info.operatingSystem, id: info.id
        )
        return (ServerKind(info.kind), details)
    }

    static func authenticate(baseURL: URL, kind: ServerKind, username: String, password: String, allowsInsecureTLS: Bool = false, timeout: TimeInterval = 20) async throws -> AuthResult {
        let device = DeviceInfo.core
        let result = try await CoreError.call {
            try await authenticateByName(
                transport: PlainTransport.of(allowsInsecureTLS: allowsInsecureTLS), baseUrl: baseURL.absoluteString,
                kind: kind.core, username: username, password: password, device: device, timeout: timeout
            )
        }
        return AuthResult(userID: result.userId, username: result.username, token: result.token, serverName: result.serverName)
    }
}

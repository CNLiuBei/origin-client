import Foundation
import OriginCore

/// plex.tv 登录（PIN 流程）和服务器发现。接口细节在 Rust 核心里，登录后的浏览和播放走 `CoreServerClient`。
enum PlexClient {
    struct Pin: Sendable {
        let id: Int
        let code: String
        let authToken: String?
    }

    struct Resource: Identifiable, Sendable {
        struct Connection: Hashable, Sendable {
            let uri: String
            let local: Bool
            let relay: Bool
        }

        let name: String
        let provides: String
        let clientIdentifier: String
        let accessToken: String?
        let connections: [Connection]

        var id: String { clientIdentifier }
    }

    static var clientHeaders: [String: String] {
        plexClientHeaders(device: DeviceInfo.core)
    }

    static func createPin() async throws -> Pin {
        let device = DeviceInfo.core
        let pin = try await CoreError.call { try await plexCreatePin(transport: PlainTransport.standard, device: device) }
        return Pin(id: Int(pin.id), code: pin.code, authToken: pin.authToken)
    }

    static func checkPin(_ pin: Pin) async throws -> String? {
        let device = DeviceInfo.core
        return try await CoreError.call { try await plexCheckPin(transport: PlainTransport.standard, device: device, pinId: Int64(pin.id)) }
    }

    static func authURL(for pin: Pin, forwardURL: String) -> URL {
        URL(string: plexAuthUrl(device: DeviceInfo.core, code: pin.code, forwardUrl: forwardURL)) ?? URL(string: "https://app.plex.tv/auth")!
    }

    static func username(token: String) async -> String? {
        await plexUsername(transport: PlainTransport.standard, device: DeviceInfo.core, token: token)
    }

    static func servers(token: String) async throws -> [Resource] {
        let device = DeviceInfo.core
        let found = try await CoreError.call { try await plexServers(transport: PlainTransport.standard, device: device, token: token) }
        return found.map { resource in
            Resource(
                name: resource.name, provides: resource.provides, clientIdentifier: resource.clientIdentifier,
                accessToken: resource.accessToken,
                connections: resource.connections.map { Resource.Connection(uri: $0.uri, local: $0.local, relay: $0.relay) }
            )
        }
    }

    /// 同时测试服务器的各个地址，返回能用的里面最优先的（局域网直连在前，中继最后）
    static func bestConnection(for resource: Resource) async -> URL? {
        let core = PlexResource(
            name: resource.name, provides: resource.provides, clientIdentifier: resource.clientIdentifier,
            accessToken: resource.accessToken,
            connections: resource.connections.map { PlexConnection(uri: $0.uri, local: $0.local, relay: $0.relay) }
        )
        return await plexBestConnection(transport: PlainTransport.standard, device: DeviceInfo.core, resource: core).flatMap(URL.init(string:))
    }
}

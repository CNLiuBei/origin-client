import Foundation
import OriginCore

/// 按服务器和 URL 路径登记鉴权，避免反代在同域名下的其他服务收到令牌。
/// 匹配规则在 Rust 核心里，各平台共用；这里只做 URL 和 URLRequest 的转换。
nonisolated enum MediaRequestAuth {
    static let registry = RequestAuthRegistry()

    static func register(_ baseURL: URL, serverID: UUID, headers: [String: String], allowsInsecure: Bool = false) {
        registry.register(baseUrl: baseURL.absoluteString, serverId: serverID.uuidString, headers: headers, allowsInsecure: allowsInsecure)
    }

    static func unregister(serverID: UUID) {
        registry.unregister(serverId: serverID.uuidString)
    }

    static func activate(serverID: UUID, headers: [String: String]) {
        registry.activate(serverId: serverID.uuidString, headers: headers)
    }

    /// fragment 只用于本机账号识别与图片缓存隔离，构造网络请求时移除。
    static func scopedURL(_ url: URL, serverID: UUID) -> URL {
        URL(string: scopedUrl(url: url.absoluteString, serverId: serverID.uuidString)) ?? url
    }

    static func allowsInsecure(for url: URL, serverID: UUID? = nil) -> Bool {
        registry.allowsInsecure(url: url.absoluteString, serverId: serverID?.uuidString)
    }

    static func request(for url: URL, serverID: UUID? = nil) -> URLRequest {
        let authorized = registry.request(url: url.absoluteString, serverId: serverID?.uuidString)
        var request = URLRequest(url: URL(string: authorized.url) ?? url)
        for (field, value) in authorized.headers {
            request.setValue(value, forHTTPHeaderField: field)
        }
        return request
    }
}

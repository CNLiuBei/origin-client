import Foundation
import OriginCore
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// 备用线路：主地址连不上时按顺序尝试
struct ServerLine: Identifiable, Hashable, Sendable {
    var id: UUID
    var name: String
    var url: URL
}

/// 单台服务器的连接参数
struct ServerAdvanced: Hashable, Sendable {
    var timeout: Double = 20
    /// 允许自签名或主机名不匹配的 HTTPS 证书
    var allowsInsecureTLS: Bool = false
}

/// 已保存的媒体服务器账号。访问令牌单独存放在 Keychain。
/// 保存和同步时的 JSON 写法在 Rust 核心里，各平台共用，见 `core`。
struct ServerAccount: Identifiable, Hashable, Sendable {
    let id: UUID
    var kind: ServerKind
    var name: String
    var baseURL: URL
    var userID: String
    var username: String
    /// Plex 服务器的 machineIdentifier
    var machineID: String?
    var note: String = ""
    var backupLines: [ServerLine] = []
    /// 当前线路；nil 表示主线路
    var activeLineID: UUID?
    /// 为 true 时，这台服务器不出现在首页、媒体库和搜索里
    var aggregationDisabled = false
    /// 自定义符号；nil 使用服务器类型的默认图标
    var customSymbol: String?
    /// 打开前需要本机认证
    var isEncrypted = false
    var advanced = ServerAdvanced()

    init(id: UUID, kind: ServerKind, name: String, baseURL: URL, userID: String, username: String, machineID: String? = nil,
         note: String = "", backupLines: [ServerLine] = [], activeLineID: UUID? = nil, aggregationDisabled: Bool = false,
         customSymbol: String? = nil, isEncrypted: Bool = false, advanced: ServerAdvanced = ServerAdvanced()) {
        self.id = id
        self.kind = kind
        self.name = name
        self.baseURL = baseURL
        self.userID = userID
        self.username = username
        self.machineID = machineID
        self.note = note
        self.backupLines = backupLines
        self.activeLineID = activeLineID
        self.aggregationDisabled = aggregationDisabled
        self.customSymbol = customSymbol
        self.isEncrypted = isEncrypted
        self.advanced = advanced
    }

    var token: String? {
        Keychain.string(for: id.uuidString)
    }

    /// 当前真正用来连接的地址
    var connectionURL: URL {
        if let activeLineID, let line = backupLines.first(where: { $0.id == activeLineID }) {
            return line.url
        }
        return baseURL
    }

    var activeLineName: String {
        if let activeLineID, let line = backupLines.first(where: { $0.id == activeLineID }) {
            return line.name.isEmpty ? "备用线路" : line.name
        }
        return "主线路"
    }

    /// 先试当前线路，再试主线路和其余备用线路
    var lineCandidates: [(id: UUID?, url: URL)] {
        var result: [(UUID?, URL)] = []
        if let activeLineID, backupLines.contains(where: { $0.id == activeLineID }) {
            result.append((activeLineID, connectionURL))
        }
        result.append((nil, baseURL))
        for line in backupLines {
            result.append((line.id, line.url))
        }
        return result
    }
}

extension ServerAccount {
    var core: OriginCore.ServerAccount {
        OriginCore.ServerAccount(
            id: id.uuidString, kind: kind.core, name: name, baseUrl: baseURL.absoluteString, userId: userID, username: username,
            machineId: machineID, note: note,
            backupLines: backupLines.map { OriginCore.ServerLine(id: $0.id.uuidString, name: $0.name, url: $0.url.absoluteString) },
            activeLineId: activeLineID?.uuidString, aggregationDisabled: aggregationDisabled, customSymbol: customSymbol,
            isEncrypted: isEncrypted,
            advanced: OriginCore.ServerAdvanced(timeout: advanced.timeout, allowsInsecureTls: advanced.allowsInsecureTLS)
        )
    }

    /// 地址或标识不合法时返回 nil；不合法的备用线路直接丢掉
    init?(_ core: OriginCore.ServerAccount) {
        guard let id = UUID(uuidString: core.id), let baseURL = URL(string: core.baseUrl) else { return nil }
        let lines = core.backupLines.compactMap { line -> ServerLine? in
            guard let lineID = UUID(uuidString: line.id), let url = URL(string: line.url) else { return nil }
            return ServerLine(id: lineID, name: line.name, url: url)
        }
        self.init(
            id: id, kind: ServerKind(core.kind), name: core.name, baseURL: baseURL, userID: core.userId, username: core.username,
            machineID: core.machineId, note: core.note, backupLines: lines,
            activeLineID: core.activeLineId.flatMap(UUID.init(uuidString:)), aggregationDisabled: core.aggregationDisabled,
            customSymbol: core.customSymbol, isEncrypted: core.isEncrypted,
            advanced: ServerAdvanced(timeout: core.advanced.timeout, allowsInsecureTLS: core.advanced.allowsInsecureTls)
        )
    }

    /// 本机保存的账号列表
    static func encode(_ accounts: [ServerAccount]) -> Data {
        encodeAccounts(accounts: accounts.map(\.core))
    }

    /// 读不出来时返回 nil，调用方不要用空列表盖掉原来的数据
    static func decode(_ data: Data) -> [ServerAccount]? {
        decodeAccounts(data: data)?.compactMap(ServerAccount.init)
    }
}

/// 手动填写地址时的协议。自动会在连接时按端口和主机决定试 HTTP、HTTPS，或两种都试。
enum ServerScheme: String, CaseIterable, Identifiable, Sendable {
    case automatic
    case http
    case https

    var id: String { rawValue }

    var title: String {
        switch self {
        case .automatic: "自动"
        case .http: "HTTP"
        case .https: "HTTPS"
        }
    }
}

extension ServerScheme {
    fileprivate var core: OriginCore.ServerScheme {
        switch self {
        case .automatic: .automatic
        case .http: .http
        case .https: .https
        }
    }

    fileprivate init(_ core: OriginCore.ServerScheme) {
        switch core {
        case .automatic: self = .automatic
        case .http: self = .http
        case .https: self = .https
        }
    }
}

/// 地址表单的规则在 Rust 核心里，各平台共用。
enum ServerAddress {
    /// 拼出首选地址。自动时取 `probeURLs` 的第一个，不附带额外端口。
    static func compose(host: String, path: String, port: String, scheme: ServerScheme) -> URL? {
        probeURLs(host: host, path: path, port: port, scheme: scheme, alternatePorts: []).first
    }

    /// 连接时按顺序尝试的地址。指定 HTTP 或 HTTPS 时只生成该协议。
    /// 自动且写了端口：443、8443、8920 只用 HTTPS，80 只用 HTTP，其余先 HTTP 再 HTTPS。
    /// 自动且没写端口：域名先试 HTTPS，IP、localhost 和局域网主机名先试 HTTP 与默认端口。
    static func probeURLs(host: String, path: String, port: String, scheme: ServerScheme, alternatePorts: [Int]) -> [URL] {
        let parts = AddressParts(host: host, path: path, port: port, scheme: scheme.core)
        return probeUrls(parts: parts, alternatePorts: alternatePorts.compactMap(UInt16.init(exactly:))).compactMap(URL.init(string:))
    }

    /// 把粘进「主机」的完整地址拆开。普通主机名原样保留。
    /// 只有原文带 `http://` 或 `https://` 时才改协议，否则保持原来的选择。
    static func absorb(host: inout String, path: inout String, port: inout String, scheme: inout ServerScheme) {
        let result = absorbAddress(parts: AddressParts(host: host, path: path, port: port, scheme: scheme.core))
        host = result.host
        path = result.path
        port = result.port
        scheme = ServerScheme(result.scheme)
    }

    static func parts(of url: URL) -> (host: String, path: String, port: String, scheme: ServerScheme) {
        let parts = addressParts(url: url.absoluteString)
        return (parts.host, parts.path, parts.port, ServerScheme(parts.scheme))
    }

    static func same(_ url: URL, as other: URL) -> Bool {
        sameAddress(left: url.absoluteString, right: other.absoluteString)
    }
}

enum DeviceInfo {
    static let clientName = "Origin"

    static var version: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.0.1"
    }

    static var build: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "1"
    }

    /// 具体机型标识，如 iPhone16,2、Mac15,6
    static var hardwareModel: String {
        #if os(macOS)
        let name = "hw.model"
        #else
        let name = "hw.machine"
        #endif
        var size = 0
        guard sysctlbyname(name, nil, &size, nil, 0) == 0, size > 0 else { return model }
        var buffer = [UInt8](repeating: 0, count: size)
        guard sysctlbyname(name, &buffer, &size, nil, 0) == 0 else { return model }
        let text = String(decoding: buffer.prefix { $0 != 0 }, as: UTF8.self)
        return text.isEmpty ? model : text
    }

    #if os(macOS)
    static var deviceName: String { Host.current().localizedName ?? "Mac" }
    static var model: String { "Mac" }
    static var systemVersion: String { ProcessInfo.processInfo.operatingSystemVersionString }
    #else
    static var deviceName: String { UIDevice.current.name }
    static var model: String { UIDevice.current.model }
    static var systemVersion: String { UIDevice.current.systemVersion }
    #endif

    /// 每台设备唯一的客户端 ID，存放在 Keychain 中以便重装后保持不变
    static let deviceID: String = {
        let key = "origin.device-id"
        if let existing = Keychain.string(for: key) { return existing }
        let new = UUID().uuidString
        Keychain.set(new, for: key)
        return new
    }()
}

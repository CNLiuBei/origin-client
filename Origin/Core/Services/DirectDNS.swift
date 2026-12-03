import Foundation
import Network
import OriginCore

/// 保存用户填写的域名，由系统处理 DNS、IPv4/IPv6 连接竞速和代理。
/// 每个请求保留自己的主机名，避免同一 IP 上不同服务器的 Host 和 TLS 身份混用。
nonisolated enum ServerEndpoint {
    /// 保留用户填写的地址。未写端口时再补上常见媒体服务器端口。
    static func candidates(for url: URL, alternatePorts: [Int] = [8096, 8005]) async -> [URL] {
        var result: [URL] = []
        for base in await bases(for: url) {
            for candidate in portVariants(of: base, alternatePorts: alternatePorts) where !result.contains(candidate) {
                result.append(candidate)
            }
        }
        return result.isEmpty ? [url] : result
    }

    /// 备用地址按顺序试。单个域名的 IPv4/IPv6 选择交给系统网络栈。
    static func firstReachable<T: Sendable>(
        _ urls: [URL],
        isMiss: @escaping @Sendable (Error) -> Bool = { isUnreachable($0) },
        attempt: @escaping @Sendable (URL) async throws -> T
    ) async throws -> T {
        guard !urls.isEmpty else { throw URLError(.cannotConnectToHost) }
        var lastError: Error = URLError(.cannotConnectToHost)
        for url in urls {
            let targets = await connectionTargets(for: url)
            do {
                return try await race(targets, isMiss: isMiss, attempt: attempt)
            } catch is CancellationError {
                throw CancellationError()
            } catch let error as URLError where error.code == .cancelled {
                throw error
            } catch {
                if isMiss(error) {
                    lastError = error
                    continue
                }
                throw error
            }
        }
        throw lastError
    }

    /// 同一个服务器地址的几种写法（HTTP、HTTPS、默认端口）同时试，先通的胜出。
    /// 不像备用线路那样按顺序等：家宽常封 80、443，逐个等超时会拖很久。
    /// 都没通时，优先抛出服务器明确给出的错误（如密码错误、类型不对），其次才是连不上。
    static func firstReachableAmong<T: Sendable>(
        _ urls: [URL],
        isMiss: @escaping @Sendable (Error) -> Bool = { isUnreachable($0) },
        attempt: @escaping @Sendable (URL) async throws -> T
    ) async throws -> T {
        guard urls.count > 1 else { return try await firstReachable(urls, isMiss: isMiss, attempt: attempt) }
        return try await withThrowingTaskGroup(of: Result<T, Error>.self) { group in
            for url in urls {
                group.addTask {
                    do {
                        return .success(try await firstReachable([url], isMiss: isMiss, attempt: attempt))
                    } catch {
                        return .failure(error)
                    }
                }
            }
            var definitive: Error?
            var miss: Error?
            for try await outcome in group {
                switch outcome {
                case let .success(value):
                    group.cancelAll()
                    return value
                case let .failure(error):
                    if error is CancellationError { continue }
                    if isMiss(error) {
                        miss = miss ?? error
                    } else {
                        definitive = definitive ?? error
                    }
                }
            }
            try Task.checkCancellation()
            throw definitive ?? miss ?? URLError(.cannotConnectToHost)
        }
    }

    /// 用户直接填写的 IP 不走系统代理，域名仍走普通连接，和浏览器一致。
    static func bypassesProxy(_ url: URL) -> Bool {
        isLiteralIP(url.host() ?? "")
    }

    static func isPrivateHost(_ host: String) -> Bool {
        OriginCore.isPrivateHost(host: host)
    }

    /// 保存用户填写的域名。只有对方本来就是 IP 时，才记下实际连上的地址。
    static func addressToStore(entered: URL, reached: URL) -> URL {
        URL(string: OriginCore.addressToStore(entered: entered.absoluteString, reached: reached.absoluteString)) ?? reached
    }

    /// 把已经生成的播放地址改到当前选中的连接上。
    static func redirect(_ url: URL, through route: URL, from sourceBases: [URL] = []) -> URL {
        let text = redirectUrl(url: url.absoluteString, route: route.absoluteString, sourceBases: sourceBases.map(\.absoluteString))
        return URL(string: text) ?? url
    }

    /// 这个地址没有连上，可以换下一个候选。服务器已经有响应时返回 false，避免把密码错误当成换地址。
    static func isUnreachable(_ error: Error) -> Bool {
        guard let urlError = error as? URLError else { return false }
        switch urlError.code {
        case .timedOut, .cannotConnectToHost, .cannotFindHost, .dnsLookupFailed, .networkConnectionLost, .notConnectedToInternet,
             .secureConnectionFailed, .serverCertificateUntrusted, .serverCertificateHasBadDate,
             .serverCertificateNotYetValid, .serverCertificateHasUnknownRoot:
            return true
        default:
            return false
        }
    }

    private static func bases(for url: URL) async -> [URL] {
        [url]
    }

    /// 保留请求域名，让 URLSession 正确处理 TLS SNI、证书、DNS 与代理。
    private static func connectionTargets(for url: URL) async -> [URL] {
        [url]
    }

    private static func race<T: Sendable>(
        _ urls: [URL],
        isMiss: @escaping @Sendable (Error) -> Bool,
        attempt: @escaping @Sendable (URL) async throws -> T
    ) async throws -> T {
        guard !urls.isEmpty else { throw URLError(.cannotConnectToHost) }
        return try await withThrowingTaskGroup(of: T?.self) { group in
            for url in urls {
                group.addTask {
                    do {
                        return try await attempt(url)
                    } catch is CancellationError {
                        return nil
                    } catch let error as URLError where error.code == .cancelled {
                        return nil
                    } catch {
                        if isMiss(error) { return nil }
                        throw error
                    }
                }
            }
            while let value = try await group.next() {
                if let value {
                    group.cancelAll()
                    return value
                }
            }
            throw URLError(.cannotConnectToHost)
        }
    }

    private static func portVariants(of url: URL, alternatePorts: [Int]) -> [URL] {
        guard !alternatePorts.isEmpty, url.port == nil,
              url.path().isEmpty || url.path() == "/",
              var components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return [url] }
        return [url] + alternatePorts.compactMap { port in
            components.port = port
            return components.url
        }
    }

    static func isLiteralIP(_ host: String) -> Bool {
        isLiteralIp(host: host)
    }
}

/// 当前选用的线路。怎么选、什么时候重选在 Rust 核心里；这里负责探测地址、盯着网络变化。
nonisolated final class ServerRoute: @unchecked Sendable {
    static let shared = ServerRoute()

    let table: RouteTable
    private let monitor: NWPathMonitor

    private init() {
        table = RouteTable(store: DefaultsStore.shared, prober: Prober())
        let monitor = NWPathMonitor()
        self.monitor = monitor
        monitor.pathUpdateHandler = { [weak self] path in
            self?.note(path)
        }
        monitor.start(queue: DispatchQueue(label: "origin.server-route"))
    }

    func cached(_ url: URL) -> URL? {
        table.cached(url: url.absoluteString).flatMap(URL.init(string:))
    }

    func resolve(
        _ url: URL,
        timeout: TimeInterval = 4,
        allowsInsecureTLS: Bool = false,
        alternates: [URL] = []
    ) async -> URL {
        let chosen = await table.resolve(
            url: url.absoluteString, timeout: timeout, allowsInsecureTls: allowsInsecureTLS, alternates: alternates.map(\.absoluteString)
        )
        return URL(string: chosen) ?? url
    }

    func invalidateAll() {
        table.invalidateAll()
    }

    func invalidate(_ url: URL, excluding chosen: URL? = nil) {
        table.invalidate(url: url.absoluteString, excluding: chosen?.absoluteString)
    }

    func remembered(for stored: URL) -> [URL] {
        table.remembered(stored: stored.absoluteString).compactMap(URL.init(string:))
    }

    private func note(_ path: NWPath) {
        let interfaces = path.availableInterfaces.map(\.name).sorted().joined(separator: ",")
        let signature = "\(path.status)|\(path.supportsIPv4)|\(path.supportsIPv6)|\(path.isExpensive)|\(path.isConstrained)|\(interfaces)"
        guard table.networkChanged(signature: signature), path.status == .satisfied else { return }
        NotificationCenter.default.post(name: .originConnectionRecovered, object: nil)
    }

    private final class Prober: RouteProber, @unchecked Sendable {
        func responds(url: String, timeout: Double, allowsInsecureTls: Bool) async -> Bool {
            guard let url = URL(string: url) else { return false }
            return await OriginTrust.responds(url, timeout: timeout, allowsInsecure: allowsInsecureTls, direct: ServerEndpoint.bypassesProxy(url))
        }
    }
}

extension Notification.Name {
    nonisolated static let originConnectionRecovered = Notification.Name("origin.connectionRecovered")
}


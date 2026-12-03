import Foundation
import OriginCore

/// Emby / Jellyfin / 飞牛影视 / Plex 共用的客户端。各家接口的差别在 Rust 核心里，
/// 这里负责把结果换成界面用的模型，并把请求交给本机的线路选择。
final class CoreServerClient: MediaServerClient {
    let account: ServerAccount
    let streamHeaders: [String: String]
    private let core: MediaClient
    private let link: ServerLink

    init(account: ServerAccount) {
        self.account = account
        link = ServerLink(
            account: account.core, token: account.token, device: DeviceInfo.core,
            routes: ServerRoute.shared.table, auth: MediaRequestAuth.registry,
            transport: PlainTransport(timeout: account.advanced.timeout, allowsInsecureTLS: account.advanced.allowsInsecureTLS),
            directory: PlainTransport.standard
        )
        streamHeaders = link.streamHeaders()
        core = MediaClient.routed(link: link)
    }

    func activate() {
        link.activate()
    }

    func prepareConnection() async {
        _ = await link.prepare()
    }

    func redirect(_ url: URL) async -> URL {
        URL(string: await link.redirect(url: url.absoluteString)) ?? url
    }

    var supportsFavorites: Bool { core.supportsFavorites() }
    var supportsHLS: Bool { core.supportsHls() }
    var supportsLibraryQuery: Bool { core.supportsLibraryQuery() }

    private func items(_ list: [OriginCore.MediaItem]) -> [MediaItem] {
        list.map { MediaItem($0, serverID: account.id) }
    }

    // MARK: - 浏览

    func libraries() async throws -> [MediaLibrary] {
        let result = try await CoreError.call { try await core.libraries() }
        // 局域网连上后记下服务器公布的公网地址，蜂窝网络下可以改走它
        Task { await core.learnRemoteAddress() }
        return result.map(MediaLibrary.init)
    }

    func resumeItems(limit: Int) async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.resumeItems(limit: Int64(limit)) })
    }

    func nextUp(limit: Int) async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.nextUp(limit: Int64(limit)) })
    }

    func latest(in library: MediaLibrary, limit: Int) async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.latest(libraryId: library.id, limit: Int64(limit)) })
    }

    func items(parentID: String, kind: LibraryKind, query: LibraryQuery, start: Int, limit: Int) async throws -> PagedResult {
        let page = try await CoreError.call {
            try await core.items(parentId: parentID, kind: kind.core, query: query.core, start: Int64(start), limit: Int64(limit))
        }
        return PagedResult(items: items(page.items), total: Int(page.total))
    }

    func genres(parentID: String) async throws -> [String] {
        try await CoreError.call { try await core.genres(parentId: parentID) }
    }

    func childrenParentID(of item: MediaItem) -> String {
        core.childrenParentId(itemId: item.id)
    }

    func item(id: String) async throws -> MediaItem {
        try await MediaItem(CoreError.call { try await core.item(id: id) }, serverID: account.id)
    }

    func seasons(seriesID: String) async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.seasons(seriesId: seriesID) })
    }

    func episodes(seriesID: String) async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.episodes(seriesId: seriesID) })
    }

    func similar(to item: MediaItem, limit: Int) async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.similar(itemId: item.seriesID ?? item.id, limit: Int64(limit)) })
    }

    func favorites() async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.favorites() })
    }

    func search(_ term: String, limit: Int) async throws -> [MediaItem] {
        try await items(CoreError.call { try await core.search(term: term, limit: Int64(limit)) })
    }

    func segments(for item: MediaItem) async -> [MediaSegment] {
        await core.segments(itemId: item.id).map(MediaSegment.init)
    }

    func setPlayed(_ played: Bool, item: MediaItem) async throws {
        try await CoreError.call { try await core.setPlayed(played: played, itemId: item.id) }
    }

    func setFavorite(_ favorite: Bool, item: MediaItem) async throws {
        try await CoreError.call { try await core.setFavorite(favorite: favorite, itemId: item.id) }
    }

    // MARK: - 播放

    func hlsURL(for item: MediaItem, source: MediaSourceInfo, playSessionID: String) -> URL? {
        core.hlsUrl(itemId: item.id, sourceId: source.id, playSessionId: playSessionID).flatMap(URL.init(string:))
    }

    func reportStart(_ report: PlaybackReport) async {
        await core.reportStart(report: report.core)
    }

    func reportProgress(_ report: PlaybackReport) async {
        await core.reportProgress(report: report.core)
    }

    func reportStop(_ report: PlaybackReport) async {
        await core.reportStop(report: report.core)
    }
}

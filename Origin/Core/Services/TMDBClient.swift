import Foundation
import OriginCore

/// TMDB 补充信息：Logo、预告片、标语、演员头像等
struct TMDBEnrichment: Sendable {
    var logoURL: URL?
    var backdropURL: URL?
    var trailerURL: URL?
    var tagline: String?
    var overview: String?
    var voteAverage: Double?
    var cast: [MediaPerson] = []
    var tmdbURL: URL?
}

/// 查询和缓存在 Rust 核心里，这里只换算成界面用的类型。
final class TMDBClient {
    private let core: TmdbClient

    var token: String {
        didSet { core.setToken(token: token) }
    }

    init(token: String) {
        self.token = token
        core = TmdbClient(transport: PlainTransport(timeout: 15, allowsInsecureTLS: false), token: token)
    }

    static var bundledToken: String {
        (Bundle.main.object(forInfoDictionaryKey: "TMDBReadToken") as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
    }

    var isConfigured: Bool { !token.isEmpty }

    func validate() async -> Bool {
        await core.validate()
    }

    func enrichment(for item: MediaItem) async -> TMDBEnrichment? {
        guard isConfigured else { return nil }
        let subject = TmdbSubject(
            kind: item.kind.core, cacheKey: "\(item.seriesID ?? item.id)-\(item.serverID)", tmdbId: item.tmdbID,
            name: item.name, seriesName: item.seriesName, year: item.year.map(Int64.init)
        )
        guard let found = await core.enrichment(subject: subject, systemLanguage: Locale.preferredLanguages.first) else { return nil }
        return TMDBEnrichment(
            logoURL: found.logoUrl.flatMap(URL.init(string:)), backdropURL: found.backdropUrl.flatMap(URL.init(string:)),
            trailerURL: found.trailerUrl.flatMap(URL.init(string:)), tagline: found.tagline, overview: found.overview,
            voteAverage: found.voteAverage, cast: found.cast.map(MediaPerson.init), tmdbURL: found.tmdbUrl.flatMap(URL.init(string:))
        )
    }
}

import Foundation
import OriginCore

// Rust 核心负责拼请求和解析结果，这里把它接到本机的网络、线路选择和数据模型上。

/// 向任意地址发请求：plex.tv、TMDB，以及还没保存成账号的服务器。
nonisolated final class PlainTransport: HttpTransport, @unchecked Sendable {
    static let standard = PlainTransport(timeout: 20, allowsInsecureTLS: false)
    static let insecure = PlainTransport(timeout: 20, allowsInsecureTLS: true)

    static func of(allowsInsecureTLS: Bool) -> PlainTransport {
        allowsInsecureTLS ? insecure : standard
    }

    private let timeout: TimeInterval
    private let allowsInsecureTLS: Bool
    private let lock = NSLock()
    /// 会话的总时限建好后改不了，每种时限各留一个
    private var clients: [TimeInterval: HTTPClient] = [:]

    init(timeout: TimeInterval, allowsInsecureTLS: Bool) {
        self.timeout = timeout
        self.allowsInsecureTLS = allowsInsecureTLS
    }

    func send(request: HttpRequest) async throws -> HttpResponse {
        guard let url = URL(string: request.url) else {
            throw TransportError.Other(message: APIError.invalidURL.localizedDescription)
        }
        do {
            let (data, status) = try await client(timeout: request.timeout ?? timeout)
                .raw(url, method: request.method, headers: request.headers, body: request.body)
            return HttpResponse(status: UInt16(clamping: status), body: data)
        } catch {
            throw CoreError.transport(error)
        }
    }

    private func client(timeout: TimeInterval) -> HTTPClient {
        lock.withLock {
            if let existing = clients[timeout] { return existing }
            let created = HTTPClient(timeout: timeout, allowsInsecureTLS: allowsInsecureTLS)
            clients[timeout] = created
            return created
        }
    }
}

/// 核心和本机之间的错误换算。界面只认 `APIError`、`URLError` 和取消。
nonisolated enum CoreError {
    static func transport(_ error: Error) -> TransportError {
        if let error = error as? TransportError { return error }
        if error is CancellationError { return .Cancelled }
        if let error = error as? URLError {
            if error.code == .cancelled { return .Cancelled }
            let code = Int32(clamping: error.code.rawValue)
            // 像是这条线路不通的，核心会换一条线路再试
            return ServerEndpoint.isUnreachable(error)
                ? .Unreachable(code: code, message: error.localizedDescription)
                : .Network(code: code, message: error.localizedDescription)
        }
        return .Other(message: error.localizedDescription)
    }

    static func app(_ error: Error) -> Error {
        guard let error = error as? ApiError else { return error }
        switch error {
        case .Unauthorized: return APIError.unauthorized
        case .NotFound: return APIError.notFound
        case let .Http(status, body): return APIError.http(Int(status), body)
        case let .Decoding(message): return APIError.decoding(message)
        case let .Network(code, message):
            return URLError(URLError.Code(rawValue: Int(code)), userInfo: [NSLocalizedDescriptionKey: message])
        case .Cancelled: return CancellationError()
        case let .Message(message): return APIError.message(message)
        }
    }

    /// 调用核心里会失败的接口，把错误换成界面认识的
    static func call<T>(_ work: () async throws -> T) async throws -> T {
        do {
            return try await work()
        } catch {
            throw app(error)
        }
    }
}

// MARK: - 模型换算

extension ServerKind {
    nonisolated var core: OriginCore.ServerKind {
        switch self {
        case .jellyfin: .jellyfin
        case .emby: .emby
        case .plex: .plex
        case .fnos: .fnos
        }
    }

    nonisolated init(_ core: OriginCore.ServerKind) {
        switch core {
        case .jellyfin: self = .jellyfin
        case .emby: self = .emby
        case .plex: self = .plex
        case .fnos: self = .fnos
        }
    }
}

extension MediaKind {
    var core: OriginCore.MediaKind {
        switch self {
        case .movie: .movie
        case .series: .series
        case .season: .season
        case .episode: .episode
        case .collection: .collection
        case .folder: .folder
        case .video: .video
        case .other: .other
        }
    }

    init(_ core: OriginCore.MediaKind) {
        switch core {
        case .movie: self = .movie
        case .series: self = .series
        case .season: self = .season
        case .episode: self = .episode
        case .collection: self = .collection
        case .folder: self = .folder
        case .video: self = .video
        case .other: self = .other
        }
    }
}

extension LibraryKind {
    var core: OriginCore.LibraryKind {
        switch self {
        case .movies: .movies
        case .tvShows: .tvShows
        case .collections: .collections
        case .mixed: .mixed
        }
    }

    init(_ core: OriginCore.LibraryKind) {
        switch core {
        case .movies: self = .movies
        case .tvShows: self = .tvShows
        case .collections: self = .collections
        case .mixed: self = .mixed
        }
    }
}

extension LibraryQuery {
    var core: OriginCore.LibraryQuery {
        let sort: OriginCore.SortOption = switch sort {
        case .name: .name
        case .dateAdded: .dateAdded
        case .premiereDate: .premiereDate
        case .rating: .rating
        case .runtime: .runtime
        case .random: .random
        }
        let filter: OriginCore.FilterOption = switch filter {
        case .all: .all
        case .unplayed: .unplayed
        case .played: .played
        case .resumable: .resumable
        case .favorites: .favorites
        }
        return OriginCore.LibraryQuery(sort: sort, ascending: ascending, filter: filter, genre: genre)
    }
}

extension MediaLibrary {
    init(_ core: OriginCore.MediaLibrary) {
        self.init(id: core.id, name: core.name, kind: LibraryKind(core.kind), imageURL: core.imageUrl.flatMap(URL.init(string:)))
    }
}

extension MediaPerson {
    init(_ core: OriginCore.MediaPerson) {
        self.init(id: core.id, name: core.name, role: core.role, imageURL: core.imageUrl.flatMap(URL.init(string:)))
    }
}

extension MediaStreamInfo {
    init(_ core: OriginCore.MediaStream) {
        let kind: Kind = switch core.kind {
        case .video: .video
        case .audio: .audio
        case .subtitle: .subtitle
        }
        self.init(
            index: Int(core.index), kind: kind, codec: core.codec, language: core.language, title: core.title,
            isDefault: core.isDefault, isForced: core.isForced, isExternal: core.isExternal,
            deliveryURL: core.deliveryUrl.flatMap(URL.init(string:)),
            channels: core.channels.map(Int.init), width: core.width.map(Int.init), height: core.height.map(Int.init),
            bitRate: core.bitRate.map(Int.init), videoRange: core.videoRange, profile: core.profile, level: core.level.map(Int.init),
            aspectRatio: core.aspectRatio, isInterlaced: core.isInterlaced, frameRate: core.frameRate,
            bitDepth: core.bitDepth.map(Int.init), pixelFormat: core.pixelFormat, refFrames: core.refFrames.map(Int.init),
            sampleRate: core.sampleRate.map(Int.init), channelLayout: core.channelLayout
        )
    }
}

extension MediaStreamInfo {
    var core: OriginCore.MediaStream {
        let kind: OriginCore.StreamKind = switch kind {
        case .video: .video
        case .audio: .audio
        case .subtitle: .subtitle
        }
        return OriginCore.MediaStream(
            index: Int64(index), kind: kind, codec: codec, language: language, title: title,
            isDefault: isDefault, isForced: isForced, isExternal: isExternal, deliveryUrl: deliveryURL?.absoluteString,
            channels: channels.map(Int64.init), width: width.map(Int64.init), height: height.map(Int64.init),
            bitRate: bitRate.map(Int64.init), videoRange: videoRange, profile: profile, level: level.map(Int64.init),
            aspectRatio: aspectRatio, isInterlaced: isInterlaced, frameRate: frameRate,
            bitDepth: bitDepth.map(Int64.init), pixelFormat: pixelFormat, refFrames: refFrames.map(Int64.init),
            sampleRate: sampleRate.map(Int64.init), channelLayout: channelLayout
        )
    }
}

extension MediaSourceInfo {
    var core: OriginCore.MediaSource {
        OriginCore.MediaSource(
            id: id, name: name, container: container, size: size, bitrate: bitrate.map(Int64.init),
            path: path, streams: streams.map(\.core), directUrl: directURL?.absoluteString
        )
    }

    init(_ core: OriginCore.MediaSource) {
        self.init(
            id: core.id, name: core.name, container: core.container, size: core.size, bitrate: core.bitrate.map(Int.init),
            path: core.path, streams: core.streams.map(MediaStreamInfo.init), directURL: core.directUrl.flatMap(URL.init(string:))
        )
    }
}

extension MediaItem {
    init(_ core: OriginCore.MediaItem, serverID: UUID) {
        let date = { (seconds: Double?) in seconds.map(Date.init(timeIntervalSince1970:)) }
        self.init(
            id: core.id, serverID: serverID, kind: MediaKind(core.kind), name: core.name,
            originalTitle: core.originalTitle, overview: core.overview, tagline: core.tagline,
            year: core.year.map(Int.init), premiereDate: date(core.premiereDate), runtime: core.runtime,
            communityRating: core.communityRating, criticRating: core.criticRating, officialRating: core.officialRating,
            genres: core.genres, studios: core.studios, people: core.people.map(MediaPerson.init),
            posterURL: core.posterUrl.flatMap(URL.init(string:)), backdropURL: core.backdropUrl.flatMap(URL.init(string:)),
            thumbURL: core.thumbUrl.flatMap(URL.init(string:)), logoURL: core.logoUrl.flatMap(URL.init(string:)),
            seriesID: core.seriesId, seriesName: core.seriesName, seasonID: core.seasonId,
            seasonNumber: core.seasonNumber.map(Int.init), episodeNumber: core.episodeNumber.map(Int.init),
            childCount: core.childCount.map(Int.init),
            userState: UserState(
                isPlayed: core.userState.isPlayed, isFavorite: core.userState.isFavorite,
                playbackPosition: core.userState.playbackPosition, playCount: Int(core.userState.playCount),
                unplayedCount: core.userState.unplayedCount.map(Int.init)
            ),
            mediaSources: core.mediaSources.map(MediaSourceInfo.init), providerIDs: core.providerIds,
            dateAdded: date(core.dateAdded), endDate: date(core.endDate), seriesStatus: core.seriesStatus
        )
    }
}

extension MediaSegment {
    init(_ core: OriginCore.MediaSegment) {
        let kind: Kind = switch core.kind {
        case .intro: .intro
        case .recap: .recap
        case .commercial: .commercial
        case .credits: .credits
        case .preview: .preview
        }
        self.init(id: core.id, kind: kind, start: core.start, end: core.end)
    }
}

extension PlaybackReport {
    var core: OriginCore.PlaybackReport {
        OriginCore.PlaybackReport(
            itemId: item.id, mediaSourceId: mediaSourceID, playSessionId: playSessionID,
            position: position, duration: duration, isPaused: isPaused, isTranscoding: isTranscoding
        )
    }
}

extension DeviceInfo {
    /// 登录和上报时告诉服务器的客户端信息
    static var core: OriginCore.DeviceInfo {
        OriginCore.DeviceInfo(
            clientName: clientName, deviceName: deviceName, deviceId: deviceID, version: version,
            model: model, platform: "iOS", systemVersion: systemVersion
        )
    }
}

import Foundation
import Observation
import OriginCore

struct DownloadRecord: Identifiable, Codable, Hashable {
    enum State: String, Codable {
        case queued
        case downloading
        case paused
        case completed
        case failed
    }

    /// 带上服务器。Plex 的条目编号在每台服务器上都会重复，旧记录只存了条目编号，恢复任务时再兼容。
    var id: String { "\(item.serverID.uuidString)-\(item.id)" }
    var item: MediaItem
    var fileName: String
    var state: State
    var progress: Double = 0
    var totalBytes: Int64 = 0
    var errorText: String?
    var createdAt = Date()
}

/// 基于后台 URLSession 的离线下载。文件保存在“文稿/Downloads”，可在“文件”App 中看到。
@Observable
final class DownloadManager: NSObject {
    static let sessionIdentifier = "com.cn.Origin.downloads"

    private(set) var records: [DownloadRecord] = []
    @ObservationIgnored var backgroundCompletionHandler: (() -> Void)?
    /// 下载前把直链改到当前线路。由 AppModel 注入，避免和它互相持有。
    @ObservationIgnored var resolveURL: ((MediaItem, URL) async -> URL)?
    @ObservationIgnored private var resumeData: [String: Data] = [:]
    @ObservationIgnored private var tasks: [String: URLSessionDownloadTask] = [:]
    @ObservationIgnored private var lastProgressSave = Date.distantPast
    /// 是否允许走蜂窝网络。由设置注入，关掉后请求只在 Wi-Fi 和有线网上进行。
    @ObservationIgnored private(set) var allowsCellular = true
    /// 为了换蜂窝开关而主动取消的任务。它们的取消回调不算暂停，也不算失败。
    @ObservationIgnored private var superseded: Set<Int> = []
    @ObservationIgnored private lazy var session: URLSession = {
        let config = URLSessionConfiguration.background(withIdentifier: Self.sessionIdentifier)
        config.isDiscretionary = false
        config.sessionSendsLaunchEvents = true
        config.allowsCellularAccess = true
        return URLSession(configuration: config, delegate: self, delegateQueue: .main)
    }()

    nonisolated static var directory: URL {
        let url = URL.documentsDirectory.appending(path: "Downloads", directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }

    private static var indexURL: URL {
        URL.applicationSupportDirectory.appending(path: "downloads.json")
    }

    override init() {
        super.init()
        load()
        Task {
            for case let task as URLSessionDownloadTask in await session.allTasks {
                guard let raw = task.taskDescription else { continue }
                let id = canonicalID(raw)
                tasks[id] = task
                update(id) { $0.state = .downloading }
            }
            // 上次退出前还在跑的任务，可能是按另一种开关状态建的
            reissueMismatchedTasks()
        }
    }

    // MARK: - 蜂窝网络

    func setAllowsCellular(_ allowed: Bool) {
        guard allowed != allowsCellular else { return }
        allowsCellular = allowed
        reissueMismatchedTasks()
    }

    /// 任务建好以后不能再改它能不能走蜂窝，只能取消后带着已下载的部分重新建一个。
    private func reissueMismatchedTasks() {
        for (id, task) in tasks {
            guard (task.originalRequest?.allowsCellularAccess ?? true) != allowsCellular,
                  let record = record(for: id), record.state == .downloading,
                  let url = record.item.mediaSources.first?.directURL else { continue }
            superseded.insert(task.taskIdentifier)
            let item = record.item
            Task {
                let data = await task.cancelByProducingResumeData()
                // 这期间任务已经完成、被删除或被新任务替换，就不用管了
                guard self.tasks[id] === task else { return }
                self.tasks[id] = nil
                if let data { self.storeResume(data, for: id) }
                guard self.record(for: id)?.state == .downloading else { return }
                let resolved = await self.resolvedDownloadURL(for: item, url: url)
                guard self.record(for: id)?.state == .downloading, self.tasks[id] == nil else { return }
                self.start(id: id, url: resolved.strippingCredentials())
            }
        }
    }

    // MARK: - 查询

    func record(for id: String) -> DownloadRecord? {
        if let exact = records.first(where: { $0.id == id }) { return exact }
        let legacy = records.filter { $0.item.id == id }
        return legacy.count == 1 ? legacy[0] : nil
    }

    func record(matching item: MediaItem) -> DownloadRecord? {
        records.first { $0.item.serverID == item.serverID && $0.item.id == item.id }
    }

    func completedRecord(for itemID: String, serverID: UUID) -> DownloadRecord? {
        guard let record = records.first(where: { $0.item.serverID == serverID && $0.item.id == itemID }),
              record.state == .completed, localURL(for: record) != nil else { return nil }
        return record
    }

    func localURL(for record: DownloadRecord) -> URL? {
        let url = Self.directory.appending(path: record.fileName)
        return FileManager.default.fileExists(atPath: url.path) ? url : nil
    }

    var totalSize: Int64 {
        records.filter { $0.state == .completed }.reduce(0) { $0 + $1.totalBytes }
    }

    // MARK: - 操作

    func download(_ item: MediaItem) {
        guard record(matching: item) == nil,
              let source = item.mediaSources.first, let url = source.directURL else { return }
        let stored = item.strippingCredentials()
        let ext = fileExtension(source)
        let fileName = Self.fileName(for: stored, ext: ext)
        records.insert(DownloadRecord(item: stored, fileName: fileName, state: .downloading, totalBytes: source.size ?? 0), at: 0)
        save()
        guard let recordID = records.first(where: { $0.item.serverID == stored.serverID && $0.item.id == stored.id })?.id else { return }
        Task {
            let resolved = await self.resolvedDownloadURL(for: stored, url: url)
            guard record(for: recordID)?.state == .downloading else { return }
            start(id: recordID, url: resolved.strippingCredentials())
        }
    }

    /// 扩展名和文件名怎么取在 Rust 核心里，各平台存出来的文件名一致
    private func fileExtension(_ source: MediaSourceInfo) -> String {
        downloadExtension(path: source.path, container: source.container)
    }

    private static func fileName(for item: MediaItem, ext: String) -> String {
        let label = item.kind == .episode ? "\(item.seriesName ?? "") \(item.episodeLabel ?? "") \(item.name)" : item.name
        return downloadFileName(label: label, serverId: item.serverID.uuidString, itemId: item.id, extension: ext)
    }

    private func resolvedDownloadURL(for item: MediaItem, url: URL) async -> URL {
        guard let resolveURL else { return url }
        return await resolveURL(item, url)
    }

    private func start(id: String, url: URL) {
        guard record(for: id)?.state == .downloading else { return }
        let task: URLSessionDownloadTask
        let saved = takeResumeData(for: id)
        // 续传数据里存着当初的请求，蜂窝开关也在里面，要改成现在的设置。
        // 改不了时：允许蜂窝就照原样续传；不允许就从头下载，不能背着设置走流量。
        let resumable = saved.flatMap { data in
            DownloadResumeData.setting(data, allowsCellular: allowsCellular) ?? (allowsCellular ? data : nil)
        }
        if let resumable {
            task = session.downloadTask(withResumeData: resumable)
        } else {
            var request = MediaRequestAuth.request(for: url, serverID: record(for: id)?.item.serverID)
            request.allowsCellularAccess = allowsCellular
            task = session.downloadTask(with: request)
        }
        task.taskDescription = id
        tasks[id] = task
        task.resume()
    }

    func pause(_ record: DownloadRecord) {
        guard record.state == .downloading else { return }
        update(record.id) { $0.state = .paused }
        guard let task = tasks[record.id] else { return }
        let id = record.id
        Task {
            let data = await task.cancelByProducingResumeData()
            guard self.record(for: id)?.state == .paused else { return }
            guard self.tasks[id] == nil || self.tasks[id] === task else { return }
            // 任务正好在换蜂窝开关时，续传数据由那边保存，这里拿到的是空的，不能覆盖
            if let data { self.storeResume(data, for: id) }
        }
    }

    func resume(_ record: DownloadRecord) {
        guard let url = record.item.mediaSources.first?.directURL else { return }
        update(record.id) {
            $0.state = .downloading
            $0.errorText = nil
        }
        let id = record.id
        let item = record.item
        Task {
            let resolved = await self.resolvedDownloadURL(for: item, url: url)
            guard self.record(for: id)?.state == .downloading else { return }
            start(id: id, url: resolved.strippingCredentials())
        }
    }

    func delete(_ record: DownloadRecord) {
        tasks.removeValue(forKey: record.id)?.cancel()
        storeResume(nil, for: record.id)
        if let url = localURL(for: record) {
            try? FileManager.default.removeItem(at: url)
        }
        records.removeAll { $0.id == record.id }
        save()
    }

    /// 离线播放的进度写在下载记录上，下次打开仍从这里续播。
    /// 传入的是服务器上的条目编号，不是下载记录自己的编号。
    func notePlayback(itemID: String, serverID: UUID, position: TimeInterval, duration: TimeInterval) {
        guard position.isFinite, position >= 0 else { return }
        guard let id = records.first(where: { $0.item.id == itemID && $0.item.serverID == serverID })?.id else { return }
        update(id) { record in
            if record.item.runtime == nil, duration > 0 { record.item.runtime = duration }
            record.item.userState.playbackPosition = position
            if countsAsPlayed(position: position, duration: duration) {
                record.item.userState.isPlayed = true
            }
        }
    }

    func deleteCompleted() {
        for record in records where record.state == .completed {
            if let url = localURL(for: record) {
                try? FileManager.default.removeItem(at: url)
            }
        }
        records.removeAll { $0.state == .completed }
        save()
    }

    private func update(_ id: String, _ change: (inout DownloadRecord) -> Void) {
        guard let index = records.firstIndex(where: { $0.id == id }) else { return }
        change(&records[index])
        let downloading = records[index].state == .downloading
        if !downloading || Date().timeIntervalSince(lastProgressSave) >= 1 {
            lastProgressSave = Date()
            save()
        }
    }

    private func load() {
        guard let data = try? Data(contentsOf: Self.indexURL),
              let saved = try? JSONDecoder().decode([DownloadRecord].self, from: data) else { return }
        records = saved.map { record in
            var record = record
            record.item = record.item.strippingCredentials()
            if record.state == .downloading || record.state == .queued { record.state = .paused }
            if record.state == .paused, let data = try? Data(contentsOf: Self.resumeFile(for: record.id)) {
                resumeData[record.id] = data
            }
            return record
        }
    }

    private func save() {
        try? FileManager.default.createDirectory(at: URL.applicationSupportDirectory, withIntermediateDirectories: true)
        let stored = records.map { record in
            var record = record
            record.item = record.item.strippingCredentials()
            return record
        }
        try? JSONEncoder().encode(stored).write(to: Self.indexURL, options: .atomic)
    }

    private func canonicalID(_ raw: String) -> String {
        record(for: raw)?.id ?? raw
    }

    private static func resumeFile(for id: String) -> URL {
        let directory = URL.applicationSupportDirectory.appending(path: "download-resume", directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let name = Data(id.utf8).base64EncodedString().replacingOccurrences(of: "/", with: "_")
        return directory.appending(path: name)
    }

    private func storeResume(_ data: Data?, for id: String) {
        let url = Self.resumeFile(for: id)
        if let data, !data.isEmpty {
            resumeData[id] = data
            try? data.write(to: url, options: .atomic)
        } else {
            resumeData[id] = nil
            try? FileManager.default.removeItem(at: url)
        }
    }

    private func takeResumeData(for id: String) -> Data? {
        let memory = resumeData.removeValue(forKey: id)
        let file = try? Data(contentsOf: Self.resumeFile(for: id))
        try? FileManager.default.removeItem(at: Self.resumeFile(for: id))
        return memory ?? file
    }
}

extension DownloadManager: URLSessionDownloadDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge) async -> (URLSession.AuthChallengeDisposition, URLCredential?) {
        let serverID = task.taskDescription.flatMap { record(for: $0)?.item.serverID }
        let allowsInsecure = task.currentRequest?.url.map { url in
            url.host()?.caseInsensitiveCompare(challenge.protectionSpace.host) == .orderedSame
                && MediaRequestAuth.allowsInsecure(for: url, serverID: serverID)
        } ?? false
        return OriginTrust.evaluate(challenge, allowsInsecure: allowsInsecure)
    }

    nonisolated func urlSession(_: URLSession, downloadTask: URLSessionDownloadTask, didFinishDownloadingTo location: URL) {
        guard let raw = downloadTask.taskDescription else { return }
        // 系统会在回调返回后删除临时文件，必须同步移动
        let temp = Self.directory.appending(path: ".\(raw).partial")
        try? FileManager.default.removeItem(at: temp)
        let moved = (try? FileManager.default.moveItem(at: location, to: temp)) != nil
        let bytes = (try? FileManager.default.attributesOfItem(atPath: temp.path)[.size] as? Int64) ?? 0
        let status = (downloadTask.response as? HTTPURLResponse)?.statusCode ?? 200
        MainActor.assumeIsolated {
            let id = canonicalID(raw)
            guard tasks[id] == nil || tasks[id] === downloadTask else {
                try? FileManager.default.removeItem(at: temp)
                return
            }
            guard let record = record(for: id) else {
                try? FileManager.default.removeItem(at: temp)
                return
            }
            let destination = Self.directory.appending(path: record.fileName)
            if moved, status < 400 {
                try? FileManager.default.removeItem(at: destination)
                do {
                    try FileManager.default.moveItem(at: temp, to: destination)
                    update(id) {
                        $0.state = .completed
                        $0.progress = 1
                        $0.totalBytes = bytes
                        $0.errorText = nil
                    }
                } catch {
                    try? FileManager.default.removeItem(at: temp)
                    update(id) {
                        $0.state = .failed
                        $0.errorText = "无法保存文件"
                    }
                }
            } else {
                try? FileManager.default.removeItem(at: temp)
                update(id) {
                    $0.state = .failed
                    $0.errorText = "服务器返回 \(status)"
                }
            }
            tasks[id] = nil
            storeResume(nil, for: id)
        }
    }

    nonisolated func urlSession(_: URLSession, downloadTask: URLSessionDownloadTask, didWriteData _: Int64,
                                totalBytesWritten: Int64, totalBytesExpectedToWrite: Int64) {
        guard let raw = downloadTask.taskDescription else { return }
        MainActor.assumeIsolated {
            let id = canonicalID(raw)
            guard tasks[id] === downloadTask, record(for: id)?.state == .downloading else { return }
            update(id) {
                $0.state = .downloading
                if totalBytesExpectedToWrite > 0 {
                    $0.totalBytes = totalBytesExpectedToWrite
                    $0.progress = Double(totalBytesWritten) / Double(totalBytesExpectedToWrite)
                } else if $0.totalBytes > 0 {
                    $0.progress = Double(totalBytesWritten) / Double($0.totalBytes)
                }
            }
        }
    }

    nonisolated func urlSession(_: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let error, let raw = task.taskDescription else { return }
        let nsError = error as NSError
        let data = nsError.userInfo[NSURLSessionDownloadTaskResumeData] as? Data
        MainActor.assumeIsolated {
            if superseded.remove(task.taskIdentifier) != nil, nsError.code == NSURLErrorCancelled { return }
            let id = canonicalID(raw)
            guard record(for: id) != nil else { return }
            guard tasks[id] == nil || tasks[id] === task else { return }
            if nsError.code == NSURLErrorCancelled, record(for: id)?.state == .paused {
                if let data { storeResume(data, for: id) }
                tasks[id] = nil
                return
            }
            if let data { storeResume(data, for: id) }
            tasks[id] = nil
            update(id) {
                $0.state = nsError.code == NSURLErrorCancelled ? .paused : .failed
                $0.errorText = error.localizedDescription
            }
        }
    }

    nonisolated func urlSessionDidFinishEvents(forBackgroundURLSession _: URLSession) {
        MainActor.assumeIsolated {
            backgroundCompletionHandler?()
            backgroundCompletionHandler = nil
        }
    }
}

/// 系统给的续传数据是一份归档的字典，里面有当初的请求。请求建好后不能改，
/// 所以要换“能不能走蜂窝网络”，只能把归档里的请求换掉。
nonisolated enum DownloadResumeData {
    private static let requestKeys = ["NSURLSessionResumeCurrentRequest", "NSURLSessionResumeOriginalRequest"]
    /// 系统归档时用的就是这个字面量，不是 Foundation 里值为 "root" 的同名常量
    private static let rootKey = "NSKeyedArchiveRootObjectKey"

    /// 返回按新开关改好的续传数据；本来就一致时原样返回。格式认不出来时返回 nil。
    static func setting(_ data: Data, allowsCellular: Bool) -> Data? {
        let containers: [AnyClass] = [NSDictionary.self, NSArray.self, NSData.self, NSString.self, NSNumber.self, NSDate.self, NSURL.self]
        guard let decoded = decode(data, as: containers) as? NSDictionary,
              let info = decoded.mutableCopy() as? NSMutableDictionary else { return nil }
        var found = false
        var changed = false
        for key in requestKeys {
            guard let archived = info[key] as? Data else { continue }
            guard let request = decode(archived, as: [NSURLRequest.self]) as? NSURLRequest else { return nil }
            found = true
            guard request.allowsCellularAccess != allowsCellular else { continue }
            guard let copy = request.mutableCopy() as? NSMutableURLRequest else { return nil }
            copy.allowsCellularAccess = allowsCellular
            info[key] = encode(copy)
            changed = true
        }
        guard found else { return nil }
        return changed ? encode(info) : data
    }

    private static func decode(_ data: Data, as classes: [AnyClass]) -> Any? {
        guard let unarchiver = try? NSKeyedUnarchiver(forReadingFrom: data) else { return nil }
        defer { unarchiver.finishDecoding() }
        return unarchiver.decodeObject(of: classes, forKey: rootKey)
    }

    private static func encode(_ object: Any) -> Data {
        let archiver = NSKeyedArchiver(requiringSecureCoding: true)
        archiver.encode(object, forKey: rootKey)
        archiver.finishEncoding()
        return archiver.encodedData
    }
}

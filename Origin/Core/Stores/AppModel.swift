import Observation
import OriginCore
import SwiftUI

/// Rust 核心里的各个部件，整个应用共用一份。
/// 服务器列表、同步和局域网配对的逻辑都在里面，这边只把结果摆给界面，并替它存取本机的数据。
enum Core {
    static let settings = SettingsStore(store: DefaultsStore.shared)
    static let accounts = AccountStore(prefs: DefaultsStore.shared, secrets: KeychainSecrets.shared, auth: MediaRequestAuth.registry)
    static let thisDevice = OriginCore.SyncDevice(id: DeviceInfo.deviceID, name: DeviceInfo.deviceName, kind: CloudSync.thisKind, seen: 0)
    static let sync = SyncEngine(
        prefs: DefaultsStore.shared, secrets: KeychainSecrets.shared, cloud: ICloudStore.shared,
        accounts: accounts, settings: settings, device: thisDevice
    )
    static let lan = LanHub(prefs: DefaultsStore.shared, secrets: KeychainSecrets.shared, sync: sync, device: thisDevice)

    static var now: TimeInterval { Date().timeIntervalSince1970 }
}

@Observable
final class AppModel {
    let settings = AppSettings()
    let cloudSync = CloudSync()
    let lanSync = LANSync()
    let downloads = DownloadManager()
    let browser = LocalServerBrowser()
    @ObservationIgnored lazy var player = PlayerPresenter(app: self)

    private(set) var accounts: [ServerAccount] = []
    private(set) var client: (any MediaServerClient)?
    private(set) var tmdb: TMDBClient
    /// 标记已看 / 收藏等操作后递增，通知各页面刷新
    private(set) var contentRevision = 0

    @ObservationIgnored private let store = Core.accounts
    @ObservationIgnored private var clients: [UUID: any MediaServerClient] = [:]
    /// 核心里的服务器状态。界面读的几个属性都从它来
    private var state = Core.accounts.state()

    var activeAccountID: UUID? {
        get { state.activeId.flatMap(UUID.init(uuidString:)) }
        set {
            store.setActive(id: newValue?.uuidString, now: Core.now)
            commit()
        }
    }

    /// 下次打开软件时首页使用的服务器
    var defaultHomeID: UUID? {
        state.defaultHomeId.flatMap(UUID.init(uuidString:))
    }

    var activeAccount: ServerAccount? {
        accounts.first { $0.id == activeAccountID }
    }

    init() {
        // 挂起久了系统会回收网络套接字，回到前台后再往里写会收到 SIGPIPE，默认处理是直接结束进程。
        // 忽略之后写入只返回错误，各处按连接断开处理。
        signal(SIGPIPE, SIG_IGN)
        tmdb = TMDBClient(token: "")
        tmdb.token = settings.tmdbToken
        // 下载列表等页面可能在任何请求之前就加载封面，adopt 会先给各服务器登记鉴权头
        adopt()
        settings.cloudSync = cloudSync
        cloudSync.start(app: self)
        lanSync.onPlayback = { [weak self] playback in self?.player.continuePlayback(playback) }
        lanSync.start(app: self)
        downloads.resolveURL = { [weak self] item, url in
            guard let self, let client = self.client(for: item.serverID) else { return url }
            return await client.redirect(url)
        }
        downloads.setAllowsCellular(settings.cellularDownloads)
        settings.cellularDownloadsChanged = { [downloads] allowed in downloads.setAllowsCellular(allowed) }
        // 启动时就开始找局域网服务器，打开添加页时列表已经在
        browser.start()
    }

    /// 把核心里的最新状态摆到界面读的属性上，并给变过的服务器重建连接
    private func adopt() {
        let stale = store.takeStale().compactMap(UUID.init(uuidString:))
        for id in stale { clients[id] = nil }
        let latest = store.state()
        let list = latest.accounts.compactMap(ServerAccount.init)
        let changed = latest != state || list != accounts
        if list != accounts { accounts = list }
        if latest != state { state = latest }
        for account in accounts { _ = client(for: account.id) }
        let current = activeAccountID.flatMap(client(for:))
        if client !== current { client = current }
        if changed || !stale.isEmpty { contentChanged() }
    }

    /// 本机改了服务器之后：更新界面，再把改动送给别的设备
    private func commit() {
        adopt()
        cloudSync.pushLocal()
        lanSync.scheduleBroadcast()
    }

    /// 同步把别的设备的改动合并进来之后调用
    func syncDidChange() {
        adopt()
        settings.adoptFromCore()
        refreshTMDB()
    }

    func isLocked(_ account: ServerAccount) -> Bool {
        account.isEncrypted && !state.unlocked.contains(account.id.uuidString)
    }

    /// 加密服务器先通过本机认证。已经解锁过的，这次打开里不再询问。
    func unlock(_ account: ServerAccount) async -> Bool {
        guard isLocked(account) else { return true }
        let ok = await ServerLock.authenticate(reason: "解锁服务器“\(account.name)”")
        if ok {
            store.markUnlocked(id: account.id.uuidString)
            adopt()
        }
        return ok
    }

    func setEncrypted(_ account: ServerAccount, _ encrypted: Bool) {
        store.setEncrypted(id: account.id.uuidString, encrypted: encrypted, now: Core.now)
        commit()
    }

    func setDefaultHome(_ account: ServerAccount) async {
        guard await unlock(account) else { return }
        store.setDefaultHome(id: account.id.uuidString, now: Core.now)
        commit()
    }

    /// 首页、媒体库和搜索使用的服务器：打开“在首页和媒体库显示”且已解锁的那些。
    /// 开关只管它自己那台，与是不是当前服务器无关；全部关掉时退回当前服务器，首页不会空着。
    var homeAccounts: [ServerAccount] {
        state.home.compactMap { id in accounts.first { $0.id.uuidString == id } }
    }

    func applyResolvedLine(_ id: UUID, lineID: UUID?) {
        store.applyResolvedLine(id: id.uuidString, lineId: lineID?.uuidString, now: Core.now)
        commit()
    }

    func collectLibraries() async -> (libraries: [MediaLibrary], failure: String?, failedServers: [String]) {
        let servers = homeAccounts
        let prefix = servers.count > 1
        // 各服务器同时请求，按列表顺序合并。连不上的那台只拖慢自己。
        let tasks = servers.compactMap { account -> Task<(String, Result<[MediaLibrary], Error>), Never>? in
            guard let client = client(for: account.id) else { return nil }
            return Task {
                do {
                    let libraries = try await client.libraries().map { library in
                        var copy = library
                        copy.serverID = account.id
                        if prefix { copy.serverName = account.name }
                        return copy
                    }
                    return (account.name, .success(libraries))
                } catch {
                    return (account.name, .failure(error))
                }
            }
        }
        var result: [MediaLibrary] = []
        var failure: String?
        var failedServers: [String] = []
        for task in tasks {
            let (name, outcome) = await task.value
            switch outcome {
            case let .success(libraries): result.append(contentsOf: libraries)
            case let .failure(error):
                failedServers.append(name)
                if failure == nil { failure = friendlyMessage(for: error) }
            }
        }
        return (result, failure, failedServers)
    }

    func client(for serverID: UUID) -> (any MediaServerClient)? {
        if let cached = clients[serverID] { return cached }
        guard let account = accounts.first(where: { $0.id == serverID }) else { return nil }
        let client: any MediaServerClient = CoreServerClient(account: account)
        clients[serverID] = client
        client.activate()
        Task { await client.prepareConnection() }
        return client
    }

    func add(_ account: ServerAccount, token: String) {
        store.add(account: account.core, token: token, now: Core.now)
        commit()
    }

    /// 修改名称、地址或登录用户；令牌不变时传 nil
    func update(_ account: ServerAccount, token: String? = nil) {
        store.update(account: account.core, token: token, now: Core.now)
        commit()
    }

    func moveAccounts(fromOffsets source: IndexSet, toOffset destination: Int) {
        var ids = accounts.map(\.id.uuidString)
        ids.move(fromOffsets: source, toOffset: destination)
        store.reorder(ids: ids, now: Core.now)
        commit()
    }

    func remove(_ account: ServerAccount) {
        store.remove(id: account.id.uuidString, now: Core.now)
        commit()
    }

    func rename(_ account: ServerAccount, to name: String) {
        store.rename(id: account.id.uuidString, name: name, now: Core.now)
        commit()
    }

    func refreshTMDB() {
        // 只换令牌，沿用同一个客户端和它已经取到的资料
        tmdb.token = settings.tmdbToken
    }

    func contentChanged() {
        contentRevision += 1
    }

    // MARK: - 常用操作

    func togglePlayed(_ item: MediaItem) async throws {
        guard let client = client(for: item.serverID) else { return }
        try await client.setPlayed(!item.userState.isPlayed, item: item)
        contentChanged()
    }

    func toggleFavorite(_ item: MediaItem) async throws {
        guard let client = client(for: item.serverID) else { return }
        try await client.setFavorite(!item.userState.isFavorite, item: item)
        contentChanged()
    }
}

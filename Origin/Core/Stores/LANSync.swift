import Foundation
import Network
import Observation
import OriginCore
import Security
#if os(iOS)
import UIKit
#endif

/// 局域网里另一台装了 Origin 的设备
struct LANPeer: Identifiable, Hashable {
    var id: String
    var name: String
    var kind: String
    var isConnected = false

    var symbol: String { SyncDevice(id: id, name: name, kind: kind, seen: .now).symbol }
}

/// 交给另一台设备接着播放的内容。服务器在各设备上同步过来，标识相同，对方直接向同一台服务器请求。
struct LANPlayback: Hashable {
    var serverID: UUID
    var itemID: String
    var sourceID: String?
    var position: TimeInterval
}

/// 另一台设备发来的配对请求，等本机用户确认
struct LANPairRequest: Identifiable, Equatable {
    let id = UUID()
    var name: String
    var code: String
}

/// 同一局域网的 iPhone、iPad、Mac 之间直接同步服务器、登录令牌和播放设置，改动立刻送到，不经过 iCloud。
/// 配对和同步的整套流程在 Rust 核心的 `LanHub` 里：谁先发什么、收到之后怎么走、什么时候超时、和谁建立连接。
/// 这里只做系统才能做的事：用 Bonjour 发现设备、建立连接并收发数据，再照核心给出的动作去执行。
@Observable
final class LANSync {
    enum Pairing: Equatable {
        case idle
        /// 本机发起了配对，等对方确认。数字算出来之前 code 为空
        case waiting(name: String, code: String?)
        case paired(name: String)
        case failed(String)
    }

    var enabled: Bool {
        get { snapshot.enabled }
        set {
            guard newValue != snapshot.enabled else { return }
            hub.setEnabled(enabled: newValue)
            if newValue { startServices() } else { stopServices() }
            refresh()
        }
    }

    /// 已配对、在这个网络里出现过的设备
    var peers: [LANPeer] { Self.sorted(snapshot.peers) }
    /// 附近打开了 Origin、还没和本机配对的设备
    var nearby: [LANPeer] { Self.sorted(snapshot.nearby) }
    /// 等本机确认的配对请求
    private(set) var request: LANPairRequest?
    var isPaired: Bool { snapshot.isPaired }
    var lastSynced: Date? { snapshot.lastSynced.map(Date.init(timeIntervalSince1970:)) }
    /// 系统没给本地网络权限
    private(set) var isBlocked = false

    var pairing: Pairing {
        switch snapshot.pairing {
        case .idle:
            return .idle
        case let .waiting(name, code):
            return .waiting(name: name, code: code)
        case let .paired(name):
            return .paired(name: name.isEmpty ? "另一台设备" : name)
        case let .failed(name, reason):
            // 设备已经不在附近时核心只知道它的标识，名字用发起时界面上的那个
            let shown = requestedPeer?.id == name ? requestedPeer?.name ?? name : name
            switch reason {
            case .gone: return .failed("“\(shown)”已经不在附近")
            case .noResponse: return .failed("“\(shown)”没有回应")
            case .rejected: return .failed("“\(shown)”拒绝了配对")
            case .failed: return .failed("没能和“\(shown)”配对，请确认对方打开了 Origin")
            }
        }
    }

    var connectedCount: Int { snapshot.peers.filter(\.isConnected).count }

    var statusTitle: String {
        guard enabled else { return "已关闭" }
        guard isPaired else { return "未配对" }
        let count = connectedCount
        return count > 0 ? "已连接 \(count) 台" : "等待设备"
    }

    /// 同组设备让本机接着播放
    @ObservationIgnored var onPlayback: ((LANPlayback) -> Void)?
    @ObservationIgnored private weak var app: AppModel?
    @ObservationIgnored private let hub = Core.lan
    private var snapshot = Core.lan.snapshot()
    @ObservationIgnored private var requestedPeer: LANPeer?
    @ObservationIgnored private var syncListener: NWListener?
    @ObservationIgnored private var syncBrowser: NWBrowser?
    @ObservationIgnored private var pairBrowser: NWBrowser?
    @ObservationIgnored private var pairListener: NWListener?
    @ObservationIgnored private var links: [UInt64: PeerLink] = [:]
    /// 发现到的设备地址。核心只认编号，连接时用编号换回地址
    @ObservationIgnored private var pairTargets: [UInt64: LANTarget] = [:]
    @ObservationIgnored private var syncTargets: [UInt64: LANTarget] = [:]
    @ObservationIgnored private var nextHandle: UInt64 = 0
    @ObservationIgnored private var broadcastTask: Task<Void, Never>?
    @ObservationIgnored private var restartTask: Task<Void, Never>?
    @ObservationIgnored private var foregroundObserver: NSObjectProtocol?
    @ObservationIgnored private var started = false

    private static let syncService = "_originsync._tcp"
    private static let pairService = "_originpair._tcp"
    private static let syncLabel = "origin-sync"

    func start(app: AppModel) {
        self.app = app
        guard !started else { return }
        started = true
        #if os(iOS)
        // 回到前台时系统可能已经断开了后台的连接，重新发现一遍
        foregroundObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.restartServices() }
        }
        #endif
        if enabled { startServices() }
    }

    // MARK: - 界面上的操作

    /// 让已连接的同组设备从这个位置接着播放
    @discardableResult
    func handOff(_ playback: LANPlayback, to peerID: String) -> Bool {
        let actions = hub.handOff(peerId: peerID, playback: LanPlayback(
            serverId: playback.serverID.uuidString, itemId: playback.itemID, sourceId: playback.sourceID, position: playback.position
        ))
        perform(actions)
        return !actions.isEmpty
    }

    /// 向附近的设备发起配对，对方确认后两边加入同一个同步组。
    func requestPairing(with peer: LANPeer) {
        requestedPeer = peer
        perform(hub.requestPairing(peerId: peer.id))
    }

    func cancelPairing() {
        perform(hub.cancelPairing())
    }

    func dismissPairingResult() {
        hub.dismissPairingResult()
        refresh()
    }

    /// 回应另一台设备的配对请求
    func respond(allow: Bool) {
        perform(hub.respond(allow: allow, now: Core.now))
    }

    /// 退出同步组。其他设备之间照常同步，这台以后要重新配对。
    func leaveGroup() {
        perform(hub.leaveGroup())
    }

    /// 本机的服务器、设置或顺序改动后调用。稍等一下再发，连续改动只发一次
    func scheduleBroadcast() {
        guard enabled, links.values.contains(where: \.isSync) else { return }
        broadcastTask?.cancel()
        broadcastTask = Task {
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled else { return }
            self.perform(self.hub.broadcast(now: Core.now))
        }
    }

    // MARK: - 执行核心给出的动作

    private func perform(_ actions: [LanAction]) {
        for action in actions {
            switch action {
            case let .connect(link, handle, secure):
                connect(link, handle: handle, secure: secure)
            case let .send(link, frame):
                links[link]?.send(frame)
            case let .close(link):
                links.removeValue(forKey: link)?.close()
            case let .closeLater(link, seconds):
                after(seconds) { $0.drop(link) }
            case let .timer(link, timer, seconds):
                after(seconds) { $0.perform($0.hub.timerFired(link: link, timer: timer)) }
            case let .retryConnect(seconds):
                after(seconds) { $0.perform($0.hub.connectDiscovered()) }
            case .restart:
                restartServices()
            case let .playback(playback):
                guard let serverID = UUID(uuidString: playback.serverId) else { continue }
                onPlayback?(LANPlayback(serverID: serverID, itemID: playback.itemId, sourceID: playback.sourceId, position: playback.position))
            case .synced:
                app?.syncDidChange()
            }
        }
        refresh()
    }

    private func after(_ seconds: Double, _ work: @escaping (LANSync) -> Void) {
        Task { [weak self] in
            try? await Task.sleep(for: .seconds(seconds))
            guard let self else { return }
            work(self)
        }
    }

    /// 把核心里的状态摆给界面
    private func refresh() {
        let latest = hub.snapshot()
        if latest != snapshot { snapshot = latest }
        let pending = latest.request.map { LANPairRequest(name: $0.name, code: $0.code) }
        // 同一个请求不要换标识，免得确认框重新弹一次
        if pending?.name != request?.name || pending?.code != request?.code { request = pending }
    }

    private func connect(_ id: UInt64, handle: UInt64, secure: Bool) {
        let target = secure ? syncTargets[handle] : pairTargets[handle]
        let parameters = secure ? hub.syncSecret().map { Self.parameters(secret: $0, on: target?.interface) } : Self.pairParameters(on: target?.interface)
        guard let target, let parameters else {
            // 设备刚好不见了，或组密钥刚被清掉
            perform(hub.linkClosed(link: id))
            return
        }
        open(id, connection: NWConnection(to: target.endpoint, using: parameters), isSync: secure)
    }

    private func open(_ id: UInt64, connection: NWConnection, isSync: Bool) {
        let link = PeerLink(connection: connection, isSync: isSync)
        links[id] = link
        link.onReady = { [weak self] in
            guard let self else { return }
            self.perform(self.hub.linkReady(link: id, now: Core.now))
        }
        link.onMessage = { [weak self] body in
            guard let self else { return }
            self.perform(self.hub.received(link: id, body: body, now: Core.now))
        }
        link.onClose = { [weak self] in
            guard let self else { return }
            self.links[id] = nil
            self.perform(self.hub.linkClosed(link: id))
        }
        link.start()
    }

    /// 本机主动断开一条连接，并告诉核心
    private func drop(_ id: UInt64) {
        links.removeValue(forKey: id)?.close()
        perform(hub.linkClosed(link: id))
    }

    // MARK: - 发现与连接

    private func startServices() {
        guard app != nil else { return }
        startPairListener()
        startPairBrowser()
        startSync()
    }

    private func stopServices() {
        perform(hub.cancelPairing())
        stopDiscovery()
        restartTask?.cancel()
        isBlocked = false
    }

    /// 重建广播和连接。正在进行的配对连接不受影响，组密钥变了广播内容也跟着变。
    private func restartServices() {
        guard enabled else { return }
        stopDiscovery()
        startServices()
        refresh()
    }

    private func stopDiscovery() {
        broadcastTask?.cancel()
        pairListener?.cancel()
        pairListener = nil
        pairBrowser?.cancel()
        pairBrowser = nil
        syncListener?.cancel()
        syncListener = nil
        syncBrowser?.cancel()
        syncBrowser = nil
        pairTargets = [:]
        syncTargets = [:]
        for (id, link) in links where link.isSync {
            links[id] = nil
            link.close()
        }
        hub.servicesStopped()
        refresh()
    }

    private func scheduleRestart() {
        restartTask?.cancel()
        restartTask = Task {
            try? await Task.sleep(for: .seconds(3))
            guard !Task.isCancelled else { return }
            self.restartServices()
        }
    }

    private func startPairListener() {
        guard pairListener == nil, let listener = try? NWListener(using: Self.pairParameters(on: nil)) else { return }
        listener.service = NWListener.Service(name: DeviceInfo.deviceID, type: Self.pairService, txtRecord: txtRecord())
        listener.newConnectionHandler = { [weak self] connection in
            MainActor.assumeIsolated {
                guard let self else { return }
                let id = self.hub.nextLink()
                self.open(id, connection: connection, isSync: false)
                // 同一时间只处理一个配对，核心忙的时候会让这条连接直接断开
                self.perform(self.hub.acceptPairing(link: id))
            }
        }
        listener.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                guard let self, self.pairListener === listener, case let .failed(error) = state else { return }
                if Self.isDenied(error) { self.isBlocked = true }
                self.scheduleRestart()
            }
        }
        listener.start(queue: .main)
        pairListener = listener
    }

    private func startSync() {
        guard let secret = hub.syncSecret(), syncListener == nil else { return }
        guard let listener = try? NWListener(using: Self.parameters(secret: secret, on: nil)) else {
            scheduleRestart()
            return
        }
        listener.service = NWListener.Service(name: DeviceInfo.deviceID, type: Self.syncService, txtRecord: txtRecord())
        listener.newConnectionHandler = { [weak self] connection in
            MainActor.assumeIsolated {
                guard let self else { return }
                let id = self.hub.nextLink()
                self.hub.acceptSync(link: id)
                self.open(id, connection: connection, isSync: true)
            }
        }
        listener.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                guard let self, self.syncListener === listener, case .failed = state else { return }
                self.scheduleRestart()
            }
        }
        listener.start(queue: .main)
        syncListener = listener

        let browser = NWBrowser(for: .bonjourWithTXTRecord(type: Self.syncService, domain: nil), using: Self.browseParameters)
        browser.browseResultsChangedHandler = { [weak self] results, _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.perform(self.hub.syncFound(devices: self.devices(in: results, targets: &self.syncTargets)))
            }
        }
        browser.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                guard let self, self.syncBrowser === browser else { return }
                self.browserChanged(state)
            }
        }
        browser.start(queue: .main)
        syncBrowser = browser
    }

    private func startPairBrowser() {
        guard pairBrowser == nil else { return }
        let browser = NWBrowser(for: .bonjourWithTXTRecord(type: Self.pairService, domain: nil), using: Self.browseParameters)
        browser.browseResultsChangedHandler = { [weak self] results, _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.hub.pairableFound(devices: self.devices(in: results, targets: &self.pairTargets))
                self.refresh()
            }
        }
        browser.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                guard let self, self.pairBrowser === browser else { return }
                self.browserChanged(state)
            }
        }
        browser.start(queue: .main)
        pairBrowser = browser
    }

    /// 把系统发现的服务交给核心。哪些同组、同一台设备走哪块网卡、要不要连，都由核心决定
    private func devices(in results: Set<NWBrowser.Result>, targets: inout [UInt64: LANTarget]) -> [FoundDevice] {
        targets = [:]
        var found: [FoundDevice] = []
        for result in results {
            guard case let .bonjour(txt) = result.metadata, let id = txt["id"] else { continue }
            let target = LANTarget(result)
            nextHandle += 1
            targets[nextHandle] = target
            found.append(FoundDevice(
                handle: nextHandle, id: id, name: txt["name"] ?? "设备", kind: txt["kind"] ?? "mac",
                group: txt["group"], rank: UInt32(target.rank)
            ))
        }
        return found
    }

    private func browserChanged(_ state: NWBrowser.State) {
        switch state {
        case .ready:
            isBlocked = false
        case let .waiting(error):
            if Self.isDenied(error) { isBlocked = true }
        case let .failed(error):
            if Self.isDenied(error) { isBlocked = true }
            scheduleRestart()
        default:
            break
        }
    }

    /// 没有本地网络权限，或系统认为 Info.plist 没声明这个 Bonjour 服务
    private static func isDenied(_ error: NWError) -> Bool {
        guard case let .dns(code) = error else { return false }
        return code == DNSServiceErrorType(kDNSServiceErr_PolicyDenied) || code == DNSServiceErrorType(kDNSServiceErr_NoAuth)
    }

    // MARK: - 工具

    private static func sorted(_ peers: [LanPeer]) -> [LANPeer] {
        peers.map { LANPeer(id: $0.id, name: $0.name, kind: $0.kind, isConnected: $0.isConnected) }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    private func txtRecord() -> NWTXTRecord {
        var txt = NWTXTRecord()
        txt["id"] = DeviceInfo.deviceID
        txt["name"] = DeviceInfo.deviceName
        txt["kind"] = CloudSync.thisKind
        if let group = hub.snapshot().group { txt["group"] = group }
        return txt
    }

    /// 只走 Wi-Fi 和有线网。代理软件的虚拟网卡、VPN 和蜂窝网连不到局域网里的设备，
    /// 系统先试到它们时要等超时才换下一条，配对请求会慢几十秒。
    private static func localOnly(_ parameters: NWParameters, on interface: NWInterface?) -> NWParameters {
        parameters.prohibitedInterfaceTypes = [.other, .cellular]
        if let interface { parameters.requiredInterface = interface }
        return parameters
    }

    private static var browseParameters: NWParameters { localOnly(NWParameters(), on: nil) }

    /// 配对连接本身不加密，靠临时密钥交换和两边核对的数字保证安全
    private static func pairParameters(on interface: NWInterface?) -> NWParameters {
        let tcp = NWProtocolTCP.Options()
        tcp.connectionTimeout = 10
        return localOnly(NWParameters(tls: nil, tcp: tcp), on: interface)
    }

    /// TLS 1.2 预共享密钥连接。两端用同一份 secret 才能握手成功，secret 由核心从组密钥导出。
    private static func parameters(secret: Data, on interface: NWInterface?) -> NWParameters {
        let tls = NWProtocolTLS.Options()
        let pskData = secret.withUnsafeBytes { DispatchData(bytes: $0) }
        let identity = Data(syncLabel.utf8).withUnsafeBytes { DispatchData(bytes: $0) }
        sec_protocol_options_add_pre_shared_key(tls.securityProtocolOptions, pskData as __DispatchData, identity as __DispatchData)
        sec_protocol_options_append_tls_ciphersuite(
            tls.securityProtocolOptions, tls_ciphersuite_t(rawValue: UInt16(TLS_PSK_WITH_AES_128_GCM_SHA256))!
        )
        sec_protocol_options_set_min_tls_protocol_version(tls.securityProtocolOptions, .TLSv12)
        sec_protocol_options_set_max_tls_protocol_version(tls.securityProtocolOptions, .TLSv12)
        // 恢复会话时不再核对预共享密钥，换过组密钥后旧会话仍能连上，所以每次都完整握手
        sec_protocol_options_set_tls_resumption_enabled(tls.securityProtocolOptions, false)
        sec_protocol_options_set_tls_tickets_enabled(tls.securityProtocolOptions, false)
        let tcp = NWProtocolTCP.Options()
        tcp.enableKeepalive = true
        tcp.keepaliveIdle = 10
        tcp.connectionTimeout = 10
        return localOnly(NWParameters(tls: tls, tcp: tcp), on: interface)
    }
}

/// 发现到的设备地址，以及发现它的那块网卡。连接时绑定这块网卡，不用挨个试别的
private struct LANTarget {
    var endpoint: NWEndpoint
    var interface: NWInterface?

    init(_ result: NWBrowser.Result) {
        endpoint = result.endpoint
        var candidates = result.interfaces
        if case let .service(_, _, _, interface?) = result.endpoint { candidates.append(interface) }
        interface = candidates.min { Self.rank($0) < Self.rank($1) }
    }

    /// 同一台设备在几块网卡上都被发现时，优先 Wi-Fi 和有线网
    var rank: Int { interface.map(Self.rank) ?? 3 }

    private static func rank(_ interface: NWInterface) -> Int {
        switch interface.type {
        case .wifi: 0
        case .wiredEthernet: 1
        default: 2
        }
    }
}

/// 一条 TCP 连接，同步时外加 TLS。消息是 4 字节长度加内容，内容交给核心去读。
private final class PeerLink {
    let connection: NWConnection
    let isSync: Bool
    var onReady: (() -> Void)?
    var onMessage: ((Data) -> Void)?
    /// 对方断开或连接出错。本机主动 `close()` 时不会调用
    var onClose: (() -> Void)?
    private var closed = false
    private var isReady = false

    init(connection: NWConnection, isSync: Bool) {
        self.connection = connection
        self.isSync = isSync
    }

    func start() {
        connection.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated {
                guard let self, !self.closed else { return }
                switch state {
                case .ready:
                    self.isReady = true
                    self.onReady?()
                    self.receiveLength()
                case .failed, .cancelled, .waiting:
                    // 握手失败或对方不在时不要一直等，交给上层重连
                    self.fail()
                default:
                    break
                }
            }
        }
        connection.start(queue: .main)
        // 密钥不对时服务端会拒绝，但发起方可能一直停在握手中，不会报错
        Task { [weak self] in
            try? await Task.sleep(for: .seconds(10))
            guard let self, !self.isReady else { return }
            self.fail()
        }
    }

    func send(_ frame: Data) {
        guard !closed else { return }
        connection.send(content: frame, completion: .contentProcessed { _ in })
    }

    func close() {
        guard !closed else { return }
        closed = true
        connection.cancel()
        onClose = nil
        onReady = nil
        onMessage = nil
    }

    private func fail() {
        guard !closed else { return }
        let handler = onClose
        close()
        handler?()
    }

    private func receiveLength() {
        connection.receive(minimumIncompleteLength: 4, maximumLength: 4) { [weak self] data, _, _, error in
            MainActor.assumeIsolated {
                guard let self, !self.closed else { return }
                guard error == nil, let data, let length = lanFrameLength(header: data) else {
                    self.fail()
                    return
                }
                self.receiveBody(Int(length))
            }
        }
    }

    private func receiveBody(_ length: Int) {
        connection.receive(minimumIncompleteLength: length, maximumLength: length) { [weak self] data, _, _, error in
            MainActor.assumeIsolated {
                guard let self, !self.closed else { return }
                guard error == nil, let data, data.count == length else {
                    self.fail()
                    return
                }
                self.onMessage?(data)
                guard !self.closed else { return }
                self.receiveLength()
            }
        }
    }
}

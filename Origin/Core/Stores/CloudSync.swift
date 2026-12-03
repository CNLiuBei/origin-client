import Foundation
import Observation
import OriginCore
#if os(iOS)
import UIKit
#else
import AppKit
#endif

struct SyncDevice: Identifiable, Hashable, Sendable {
    var id: String
    var name: String
    var kind: String
    var seen: Date

    var symbol: String {
        switch kind {
        case "ipad": "ipad"
        case "iphone": "iphone"
        default: "macbook"
        }
    }
}

enum CloudSyncStatus: Equatable {
    case off
    case noAccount
    case synced
    case quota
    case failed
}

/// 在同一 iCloud 账号的设备之间同步服务器和播放设置。
/// 怎么合并、什么时候上传、数据怎么写都在 Rust 核心的同步引擎里；
/// 这里只在系统有动静时叫它一声（启动、回到前台、iCloud 有变化），再把结果摆给界面。
@Observable
final class CloudSync: NSObject {
    private(set) var status: CloudSyncStatus = .off
    private(set) var devices: [SyncDevice] = []
    private(set) var lastSynced: Date?
    private var isOn: Bool

    var enabled: Bool {
        get { isOn }
        set {
            guard newValue != isOn else { return }
            engine.setEnabled(enabled: newValue, now: Core.now)
            finish()
        }
    }

    /// 个人开发团队的描述文件不能包含 iCloud 能力，这时键值存储不会跨设备同步。
    var isAvailable: Bool { ICloudStore.shared.isAvailable() }

    var transportTitle: String { usesKeyValueStore ? "iCloud" : "iCloud 钥匙串" }

    var statusTitle: String {
        switch status {
        case .off: "已关闭"
        case .noAccount: "未登录 iCloud"
        case .synced: usesKeyValueStore ? "已同步" : "已写入钥匙串"
        case .quota: "iCloud 空间不足"
        case .failed: "未能写入钥匙串"
        }
    }

    var deviceKinds: [String] {
        var seen: [String] = []
        for device in devices where !seen.contains(device.kind) {
            seen.append(device.kind)
        }
        return seen
    }

    /// 签名里没有键值存储权限时，改用 iCloud 钥匙串保存同一份同步数据。
    private var usesKeyValueStore: Bool { isAvailable }

    var footer: String {
        if !isAvailable {
            return "当前签名没有 iCloud 键值存储，同步通过 iCloud 钥匙串进行。请在系统设置中打开 iCloud 钥匙串。下载仍只留在本机。"
        }
        switch status {
        case .noAccount:
            return "登录 iCloud 后，服务器和播放设置会同步到这个账号下的 iPhone、iPad 和 Mac。下载仍只留在这台设备。"
        case .quota:
            return "iCloud 的同步空间已满，新的更改暂时无法上传。"
        default:
            return "同步服务器、登录状态和播放设置。各设备可以各自选择当前服务器。观看进度由媒体服务器保存，下载不参与同步。"
        }
    }

    @ObservationIgnored private weak var app: AppModel?
    @ObservationIgnored private let engine = Core.sync
    @ObservationIgnored private var started = false
    @ObservationIgnored private var flushTask: Task<Void, Never>?

    override init() {
        isOn = Core.sync.snapshot().enabled
        super.init()
    }

    func refreshNow() {
        guard enabled else { return }
        engine.refresh(now: Core.now)
        finish()
    }

    func start(app: AppModel) {
        self.app = app
        guard !started else { return }
        started = true
        let center = NotificationCenter.default
        let store = ICloudStore.shared.store
        center.addObserver(self, selector: #selector(storeChanged), name: NSUbiquitousKeyValueStore.didChangeExternallyNotification, object: store)
        center.addObserver(self, selector: #selector(identityChanged), name: .NSUbiquityIdentityDidChange, object: nil)
        #if os(iOS)
        center.addObserver(self, selector: #selector(becameActive), name: UIApplication.didBecomeActiveNotification, object: nil)
        center.addObserver(self, selector: #selector(willResign), name: UIApplication.willResignActiveNotification, object: nil)
        #else
        center.addObserver(self, selector: #selector(becameActive), name: NSApplication.didBecomeActiveNotification, object: nil)
        center.addObserver(self, selector: #selector(willResign), name: NSApplication.willResignActiveNotification, object: nil)
        #endif
        engine.refresh(now: Core.now)
        finish()
    }

    /// 用户改了设置。稍等半秒再上传，连续拖动滑块时不用每一下都传
    func settingsChanged(_ changed: [SyncedSetting]) {
        guard !changed.isEmpty else { return }
        engine.settingsChanged(changed: changed, now: Core.now)
        app?.lanSync.scheduleBroadcast()
        guard enabled else { return }
        flushTask?.cancel()
        flushTask = Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(500))
            guard !Task.isCancelled else { return }
            self.flushSettings()
        }
    }

    func flushSettings() {
        engine.flushSettings(now: Core.now)
        finish()
    }

    /// 本机增删改了服务器之后调用
    func pushLocal() {
        engine.pushLocal(now: Core.now)
        finish()
    }

    @objc nonisolated private func storeChanged(_ note: Notification) {
        let reason = note.userInfo?[NSUbiquitousKeyValueStoreChangeReasonKey] as? Int
        Task { @MainActor in
            self.engine.remoteChanged(quota: reason == NSUbiquitousKeyValueStoreQuotaViolationChange, now: Core.now)
            self.finish()
        }
    }

    @objc nonisolated private func identityChanged() {
        Task { @MainActor in
            self.engine.refresh(now: Core.now)
            self.finish()
        }
    }

    @objc nonisolated private func becameActive() {
        Task { @MainActor in
            self.engine.becameActive(now: Core.now)
            self.finish()
        }
    }

    @objc nonisolated private func willResign() {
        Task { @MainActor in
            self.flushSettings()
        }
    }

    /// 核心做完一轮之后，把它的状态摆给界面，并让应用按新的服务器和设置更新
    private func finish() {
        let snapshot = engine.snapshot()
        let status: CloudSyncStatus = switch snapshot.status {
        case .off: .off
        case .noAccount: .noAccount
        case .synced: .synced
        case .quota: .quota
        case .failed: .failed
        }
        if self.status != status { self.status = status }
        let devices = snapshot.devices.map(SyncDevice.init)
        if self.devices != devices { self.devices = devices }
        let lastSynced = snapshot.lastSynced.map(Date.init(timeIntervalSince1970:))
        if self.lastSynced != lastSynced { self.lastSynced = lastSynced }
        if isOn != snapshot.enabled { isOn = snapshot.enabled }
        app?.syncDidChange()
    }

    static var thisKind: String {
        #if os(macOS)
        "mac"
        #else
        UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "iphone"
        #endif
    }
}

extension SyncDevice {
    var core: OriginCore.SyncDevice {
        OriginCore.SyncDevice(id: id, name: name, kind: kind, seen: seen.timeIntervalSince1970)
    }

    init(_ core: OriginCore.SyncDevice) {
        self.init(id: core.id, name: core.name, kind: core.kind, seen: Date(timeIntervalSince1970: core.seen))
    }
}

import Foundation
import OriginCore
import Security

/// Rust 核心用的偏好存储，落在 UserDefaults 里。键名和旧版本一致，升级后原来的设置都还在。
nonisolated final class DefaultsStore: KeyValueStore, @unchecked Sendable {
    static let shared = DefaultsStore()

    private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    func text(key: String) -> String? {
        switch defaults.object(forKey: key) {
        case let value as String:
            return value
        case let value as Data:
            return String(data: value, encoding: .utf8)
        case let value as [String: Any]:
            // 旧版本直接存字典，核心读的是同样内容的 JSON
            guard JSONSerialization.isValidJSONObject(value), let data = try? JSONSerialization.data(withJSONObject: value) else { return nil }
            return String(data: data, encoding: .utf8)
        default:
            return nil
        }
    }

    func number(key: String) -> Double? {
        (defaults.object(forKey: key) as? NSNumber)?.doubleValue
    }

    func flag(key: String) -> Bool? {
        (defaults.object(forKey: key) as? NSNumber)?.boolValue
    }

    func setText(key: String, value: String?) {
        defaults.set(value, forKey: key)
    }

    func setNumber(key: String, value: Double?) {
        defaults.set(value, forKey: key)
    }

    func setFlag(key: String, value: Bool?) {
        defaults.set(value, forKey: key)
    }
}

/// Rust 核心用的密钥存储，落在钥匙串里。`shared` 那一份是 iCloud 钥匙串
nonisolated final class KeychainSecrets: SecretStore, @unchecked Sendable {
    static let shared = KeychainSecrets()

    func data(key: String, shared: Bool) -> Data? {
        if shared { return Keychain.synchronizableData(for: key) }
        // 文本条目走 string(for:)，它会顺带把 Mac 传统钥匙串里的旧条目搬过来
        return Keychain.data(for: key) ?? Keychain.string(for: key).map { Data($0.utf8) }
    }

    func setData(key: String, value: Data?, shared: Bool) -> Bool {
        let done = shared ? Keychain.setSynchronizableData(value, for: key) : Keychain.setData(value, for: key, synchronizable: false)
        // 删一条本来就没有的不算失败
        return done || value == nil
    }
}

#if os(iOS)
// iOS SDK 没有公开这两个函数，但系统里有。用来判断签名后的描述文件是否还留着 iCloud 键值存储。
private typealias OriginSecTask = OpaquePointer

@_silgen_name("SecTaskCreateFromSelf")
nonisolated private func OriginSecTaskCreateFromSelf(_ allocator: UnsafeMutableRawPointer?) -> OriginSecTask?

@_silgen_name("SecTaskCopyValueForEntitlement")
nonisolated private func OriginSecTaskCopyValueForEntitlement(
    _ task: OriginSecTask,
    _ entitlement: CFString,
    _ error: UnsafeMutableRawPointer?
) -> CFTypeRef?
#endif

/// Rust 核心用的云端存储，落在 iCloud 键值存储里。键名和写法与旧版本一致
nonisolated final class ICloudStore: CloudStore, @unchecked Sendable {
    static let shared = ICloudStore()

    let store = NSUbiquitousKeyValueStore.default

    /// 个人开发团队的描述文件不能包含 iCloud 能力，这时键值存储不会跨设备同步
    private let entitled: Bool = {
        let entitlement = "com.apple.developer.ubiquity-kvstore-identifier" as CFString
        #if os(iOS)
        guard let task = OriginSecTaskCreateFromSelf(nil) else { return false }
        return OriginSecTaskCopyValueForEntitlement(task, entitlement, nil) != nil
        #else
        guard let task = SecTaskCreateFromSelf(nil) else { return false }
        return SecTaskCopyValueForEntitlement(task, entitlement, nil) != nil
        #endif
    }()

    func isAvailable() -> Bool { entitled }

    func hasAccount() -> Bool {
        FileManager.default.ubiquityIdentityToken != nil
    }

    func data(key: String) -> Data? {
        store.data(forKey: key)
    }

    func setData(key: String, value: Data?) {
        if let value {
            store.set(value, forKey: key)
        } else {
            store.removeObject(forKey: key)
        }
    }

    func keys(prefix: String) -> [String] {
        store.dictionaryRepresentation.keys.filter { $0.hasPrefix(prefix) }
    }

    func setting(key: String) -> CloudSetting? {
        guard let entry = store.dictionary(forKey: key),
              let updatedAt = (entry["updatedAt"] as? NSNumber)?.doubleValue,
              let value = entry["value"].flatMap(SettingValue.init(any:)) else { return nil }
        return CloudSetting(updatedAt: updatedAt, value: value)
    }

    func setSetting(key: String, setting: CloudSetting) {
        store.set(["updatedAt": setting.updatedAt, "value": setting.value.any], forKey: key)
    }

    func flush() {
        store.synchronize()
    }
}

extension SettingValue {
    /// 从系统的属性列表值换算。开关和数字在属性列表里都是 NSNumber，要按实际类型分开
    nonisolated init?(any value: Any) {
        if let value = value as? String {
            self = .text(value: value)
        } else if let value = value as? NSNumber {
            if CFGetTypeID(value) == CFBooleanGetTypeID() {
                self = .flag(value: value.boolValue)
            } else if CFNumberIsFloatType(value) {
                self = .number(value: value.doubleValue)
            } else {
                self = .integer(value: value.int64Value)
            }
        } else {
            return nil
        }
    }

    nonisolated var any: Any {
        switch self {
        case let .text(value): value
        case let .integer(value): Int(value)
        case let .number(value): value
        case let .flag(value): value
        }
    }
}

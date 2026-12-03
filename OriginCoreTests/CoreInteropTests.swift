import CryptoKit
import Foundation
import OriginCore
import Testing

/// Rust 核心要和已经装在别的设备上的旧版本互通。这里用系统的 CryptoKit 和 Foundation 编码器
/// 重做一遍旧版本的做法，核对两边算出来、写出来的东西一致。
@MainActor
struct CoreInteropTests {
    private func raw(_ key: SymmetricKey) -> Data {
        key.withUnsafeBytes { Data($0) }
    }

    @Test func pairingSecretsMatchCryptoKit() throws {
        let mine = PairingKey()
        let theirs = Curve25519.KeyAgreement.PrivateKey()
        let requester = mine.publicKey()
        let target = theirs.publicKey.rawRepresentation
        let secrets = try #require(mine.secrets(peer: target, requester: requester, target: target))

        let shared = try theirs.sharedSecretFromKeyAgreement(with: Curve25519.KeyAgreement.PublicKey(rawRepresentation: requester))
        let salt = requester + target
        let session = shared.hkdfDerivedSymmetricKey(using: SHA256.self, salt: salt, sharedInfo: Data("origin-pair".utf8), outputByteCount: 32)
        let check = shared.hkdfDerivedSymmetricKey(using: SHA256.self, salt: salt, sharedInfo: Data("origin-pair-code".utf8), outputByteCount: 4)
        let value = check.withUnsafeBytes { $0.reduce(UInt32(0)) { $0 << 8 | UInt32($1) } } % 1_000_000

        #expect(secrets.session == raw(session))
        #expect(secrets.code == String(format: "%06d", value))
        #expect(mine.commitment() == Data(SHA256.hash(data: requester)))
    }

    @Test func sealedMessagesOpenOnBothSides() throws {
        let key = SymmetricKey(size: .bits256)
        let session = raw(key)

        let fromRust = try #require(pairingSeal(session: session, data: Data()))
        #expect(try ChaChaPoly.open(ChaChaPoly.SealedBox(combined: fromRust), using: key).isEmpty)
        let fromSystem = try ChaChaPoly.seal(Data(), using: key).combined
        #expect(pairingOpen(session: session, sealed: fromSystem) == Data())

        // 旧版本的被请求方：用 CryptoKit 按同样的用途标签确认，再读发起方送来的组密钥
        let requester = PairingAuthorization(session: session, isRequester: true)
        let sent = requester.confirmLocally()
        let proof = try #require(sent)
        let confirmation = try ChaChaPoly.open(
            ChaChaPoly.SealedBox(combined: proof), using: key, authenticating: Data("origin-pair-v2/confirm/requester".utf8)
        )
        #expect(confirmation == Data("origin-pair-confirm-v2".utf8))
        let reply = try ChaChaPoly.seal(confirmation, using: key, authenticating: Data("origin-pair-v2/confirm/target".utf8)).combined
        let accepted = requester.confirmRemotely(proof: reply)
        #expect(accepted)
        #expect(requester.isConfirmed())

        let groupKey = Data(repeating: 7, count: 32)
        let sealed = try #require(requester.sealGroupKey(key: groupKey))
        let opened = try ChaChaPoly.open(
            ChaChaPoly.SealedBox(combined: sealed), using: key, authenticating: Data("origin-pair-v2/group/requester".utf8)
        )
        #expect(opened == groupKey)
        let answer = try ChaChaPoly.seal(groupKey, using: key, authenticating: Data("origin-pair-v2/group/target".utf8)).combined
        #expect(requester.openGroupKey(sealed: answer) == groupKey)
    }

    @Test func groupIdentifiersMatchCryptoKit() {
        let key = Data((0 ..< 32).map { UInt8($0) })
        let fingerprint = SHA256.hash(data: key + Data("origin-group".utf8)).prefix(8).map { String(format: "%02x", $0) }.joined()
        #expect(groupFingerprint(key: key) == fingerprint)
        let psk = Data(HMAC<SHA256>.authenticationCode(for: Data("origin-sync".utf8), using: SymmetricKey(data: key)))
        #expect(groupPsk(key: key, label: "origin-sync") == psk)
    }

    /// 旧版本用 Foundation 默认的编码器发消息：数据是 base64，时间从 2001 年算起
    @Test func lanMessagesMatchFoundationCoding() throws {
        struct OldDevice: Codable, Equatable {
            var id: String
            var name: String
            var kind: String
            var seen: Date
        }
        struct OldMessage: Codable, Equatable {
            var kind: String
            var device: OldDevice?
            var data: Data?
            var publicKey: Data?
            var version: Int?
        }
        let seen = Date(timeIntervalSince1970: 1_780_000_000.25)
        let old = OldMessage(
            kind: "request", device: OldDevice(id: "D1", name: "我的 iPhone", kind: "iphone", seen: seen),
            data: Data([0, 1, 2, 255]), publicKey: nil, version: 2
        )

        let decoded = try #require(decodeLanMessage(body: JSONEncoder().encode(old)))
        #expect(decoded.kind == .request)
        #expect(decoded.data == old.data)
        #expect(decoded.version == 2)
        #expect(decoded.device?.name == "我的 iPhone")
        #expect(decoded.device?.seen == seen.timeIntervalSince1970)

        let frame = try #require(encodeLanFrame(message: decoded))
        #expect(lanFrameLength(header: frame.prefix(4)) == UInt32(frame.count - 4))
        #expect(try JSONDecoder().decode(OldMessage.self, from: frame.dropFirst(4)) == old)
    }

    /// 旧版本用 Codable 保存和同步服务器：地址是字符串，时间是 1970 年起的秒数，令牌表是键值交替的数组
    @Test func syncPayloadMatchesFoundationCoding() throws {
        struct OldLine: Codable, Equatable {
            var id: UUID
            var name: String
            var url: URL
        }
        struct OldAdvanced: Codable, Equatable {
            var timeout: Double
            var allowsInsecureTLS: Bool
        }
        struct OldAccount: Codable, Equatable {
            var id: UUID
            var kind: String
            var name: String
            var baseURL: URL
            var userID: String
            var username: String
            var machineID: String?
            var note: String
            var backupLines: [OldLine]
            var activeLineID: UUID?
            var aggregationDisabled: Bool
            var customSymbol: String?
            var isEncrypted: Bool
            var advanced: OldAdvanced
        }
        struct OldEnvelope: Codable, Equatable {
            var id: UUID
            var updatedAt: Date
            var isDeleted: Bool
            var account: OldAccount?
        }
        struct OldOrder: Codable, Equatable {
            var updatedAt: Date
            var ids: [UUID]
        }
        struct OldSetting: Codable, Equatable {
            var updatedAt: Date
            var text: String?
            var integer: Int?
            var number: Double?
            var flag: Bool?
        }
        struct OldDevice: Codable, Equatable {
            var id: String
            var name: String
            var kind: String
            var seen: Date
        }
        struct OldBlob: Codable, Equatable {
            var accounts: [OldEnvelope]
            var order: OldOrder?
            var settings: [String: OldSetting]
            var devices: [OldDevice]
        }
        struct OldPayload: Codable, Equatable {
            var blob: OldBlob
            var tokens: [UUID: String]
            var tmdbToken: String?
        }

        let line = UUID()
        let account = OldAccount(
            id: UUID(), kind: "fnos", name: "家里的飞牛", baseURL: URL(string: "http://192.168.1.5:8005/影视")!,
            userID: "u1", username: "me", machineID: nil, note: "备注", backupLines: [OldLine(id: line, name: "外网", url: URL(string: "https://nas.example.invalid")!)],
            activeLineID: line, aggregationDisabled: true, customSymbol: "tv", isEncrypted: true,
            advanced: OldAdvanced(timeout: 8, allowsInsecureTLS: true)
        )
        let removed = UUID()
        let stamp = Date(timeIntervalSince1970: 1_780_000_000.5)
        let old = OldPayload(
            blob: OldBlob(
                accounts: [
                    OldEnvelope(id: account.id, updatedAt: stamp, isDeleted: false, account: account),
                    OldEnvelope(id: removed, updatedAt: stamp, isDeleted: true, account: nil),
                ],
                order: OldOrder(updatedAt: stamp, ids: [account.id]),
                settings: [
                    "flag": OldSetting(updatedAt: stamp, flag: true), "integer": OldSetting(updatedAt: stamp, integer: 10),
                    "number": OldSetting(updatedAt: stamp, number: 1.25), "text": OldSetting(updatedAt: stamp, text: "中文"),
                ],
                devices: [OldDevice(id: "D1", name: "Mac", kind: "mac", seen: stamp)]
            ),
            tokens: [account.id: "token"], tmdbToken: "tmdb"
        )
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .secondsSince1970
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .secondsSince1970

        let payload = try #require(decodePeerPayload(data: encoder.encode(old)))
        let restored = try #require(payload.blob.accounts.first?.account.flatMap(ServerAccount.init))
        #expect(restored.id == account.id)
        #expect(restored.kind == .fnos)
        #expect(restored.baseURL == account.baseURL)
        #expect(restored.backupLines == [ServerLine(id: line, name: "外网", url: URL(string: "https://nas.example.invalid")!)])
        #expect(restored.activeLineID == line)
        #expect(restored.advanced == ServerAdvanced(timeout: 8, allowsInsecureTLS: true))
        #expect(payload.tokens == [account.id.uuidString: "token"])
        #expect(payload.blob.settings["integer"]?.integer == 10)

        // 核心写出来的，旧版本的解码器读回去和原来一模一样
        #expect(try decoder.decode(OldPayload.self, from: encodePeerPayload(value: payload)) == old)

        // 本机保存的服务器列表也是同一种写法
        let saved = try #require(ServerAccount.decode(JSONEncoder().encode([account])))
        #expect(saved == [restored])
        #expect(try JSONDecoder().decode([OldAccount].self, from: ServerAccount.encode(saved)) == [account])
    }

    @Test func cloudTokenKeepsItsTimestamp() {
        let stamp = Date(timeIntervalSince1970: 1_780_000_000.125)
        // 旧版本的写法
        let old = "v1\n\(stamp.timeIntervalSince1970)\nsecret"
        let token = decodeSyncToken(raw: old)
        #expect(token.value == "secret")
        #expect(token.stamp == stamp.timeIntervalSince1970)
        // 旧版本的读法
        let parts = encodeSyncToken(value: "secret", stamp: stamp.timeIntervalSince1970).split(separator: "\n", maxSplits: 2, omittingEmptySubsequences: false)
        #expect(parts.count == 3 && parts[0] == "v1" && TimeInterval(parts[1]) == stamp.timeIntervalSince1970 && parts[2] == "secret")
    }

    /// 旧版本直接往 UserDefaults 里存字典和各种类型的值，核心通过同一批键读回来
    @Test func coreReadsWhatOlderVersionsSaved() throws {
        let name = "origin.tests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        defaults.set("automatic", forKey: "skipCredits")
        defaults.set(false, forKey: "autoResume")
        defaults.set(30, forKey: "skipForward")
        defaults.set(1.5, forKey: "defaultRate")
        defaults.set(["http://192.168.1.5:8096": ["https://nas.example.invalid"]], forKey: "origin.remoteEndpoints")

        let store = DefaultsStore(defaults: defaults)
        let settings = SettingsStore(store: store)
        let values = settings.values()
        #expect(values.skipCredits == .automatic)
        #expect(!values.autoResume)
        #expect(values.skipForward == 30)
        #expect(values.defaultRate == 1.5)
        #expect(values.subtitleSize == 22)

        var changed = values
        changed.skipBackward = 5
        #expect(settings.update(values: changed, now: 100).changed.map(\.key) == ["skipBackward"])
        #expect(defaults.integer(forKey: "skipBackward") == 5)
        #expect(defaults.double(forKey: "sync.stamp.skipBackward") == 100)

        final class Silent: RouteProber, @unchecked Sendable {
            func responds(url: String, timeout: Double, allowsInsecureTls: Bool) async -> Bool { false }
        }
        let routes = RouteTable(store: store, prober: Silent())
        #expect(routes.remembered(stored: "http://192.168.1.5:8096") == ["https://nas.example.invalid"])
        routes.remember(remote: "https://second.example.invalid", stored: "http://192.168.1.5:8096")
        #expect(routes.remembered(stored: "http://192.168.1.5:8096") == ["https://nas.example.invalid", "https://second.example.invalid"])
    }

    /// 系统的属性列表里开关和数字都是 NSNumber，送进核心前要分清
    @Test func propertyListValuesKeepTheirType() {
        #expect(SettingValue(any: true) == .flag(value: true))
        #expect(SettingValue(any: NSNumber(value: false)) == .flag(value: false))
        #expect(SettingValue(any: 1) == .integer(value: 1))
        #expect(SettingValue(any: NSNumber(value: 1.0)) == .number(value: 1))
        #expect(SettingValue(any: 1.25) == .number(value: 1.25))
        #expect(SettingValue(any: "auto") == .text(value: "auto"))
        #expect(SettingValue(any: Data()) == nil)
    }

    @Test func addressFormFollowsTheSharedRules() {
        var host = "https://media.example.invalid:8920/emby/"
        var path = ""
        var port = ""
        var scheme = ServerScheme.automatic
        ServerAddress.absorb(host: &host, path: &path, port: &port, scheme: &scheme)
        #expect(host == "media.example.invalid" && path == "emby/" && port == "8920" && scheme == .https)
        #expect(ServerAddress.compose(host: host, path: path, port: port, scheme: scheme)?.absoluteString == "https://media.example.invalid:8920/emby")
        let targets = ServerAddress.probeURLs(host: "192.168.1.5", path: "", port: "", scheme: .automatic, alternatePorts: [8096])
        #expect(targets.map(\.absoluteString) == ["http://192.168.1.5:8096", "http://192.168.1.5", "https://192.168.1.5"])
        #expect(ServerAddress.same(URL(string: "http://a.invalid/")!, as: URL(string: "http://a.invalid")!))
    }
}

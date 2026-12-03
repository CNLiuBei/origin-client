import Foundation
import Testing

@MainActor
struct MediaRequestAuthTests {
    private let serverID = UUID()
    private let base = URL(string: "https://auth-tests.invalid/Media")!

    @Test func credentialsStayInsideRegisteredPath() {
        MediaRequestAuth.register(base, serverID: serverID, headers: ["X-Emby-Token": "test-token"])
        defer { MediaRequestAuth.unregister(serverID: serverID) }
        for path in ["/unrelated/avatar", "/MediaOther/image", "/media/image", "/Media/../outside", "/Media/%2e%2e/outside"] {
            let url = URL(string: "https://auth-tests.invalid" + path)!
            #expect(MediaRequestAuth.request(for: url).value(forHTTPHeaderField: "X-Emby-Token") == nil)
        }
        let resource = base.appendingPathComponent("Items/image")
        #expect(MediaRequestAuth.request(for: resource).value(forHTTPHeaderField: "X-Emby-Token") == "test-token")
    }

    @Test func ambiguousAccountsNeverReceiveEachOthersToken() {
        let otherID = UUID()
        MediaRequestAuth.register(base, serverID: serverID, headers: ["X-Emby-Token": "first"])
        MediaRequestAuth.register(base, serverID: otherID, headers: ["X-Emby-Token": "second"])
        defer {
            MediaRequestAuth.unregister(serverID: serverID)
            MediaRequestAuth.unregister(serverID: otherID)
        }
        #expect(MediaRequestAuth.request(for: base).value(forHTTPHeaderField: "X-Emby-Token") == nil)
        let scoped = MediaRequestAuth.scopedURL(base, serverID: serverID)
        let request = MediaRequestAuth.request(for: scoped)
        #expect(request.value(forHTTPHeaderField: "X-Emby-Token") == "first")
        #expect(request.url?.fragment == nil)
        #expect(MediaRequestAuth.request(for: base, serverID: otherID).value(forHTTPHeaderField: "X-Emby-Token") == "second")
    }

    @Test func deletedServerCannotReregisterFromLateTask() {
        MediaRequestAuth.register(base, serverID: serverID, headers: ["X-Emby-Token": "old"])
        MediaRequestAuth.unregister(serverID: serverID)
        MediaRequestAuth.register(base, serverID: serverID, headers: ["X-Emby-Token": "late"])
        #expect(MediaRequestAuth.request(for: base).value(forHTTPHeaderField: "X-Emby-Token") == nil)
    }

    @Test func lateClientCannotReplaceRefreshedToken() {
        MediaRequestAuth.activate(serverID: serverID, headers: ["X-Emby-Token": "new"])
        defer { MediaRequestAuth.unregister(serverID: serverID) }
        MediaRequestAuth.register(base, serverID: serverID, headers: ["X-Emby-Token": "new"])
        MediaRequestAuth.register(base, serverID: serverID, headers: ["X-Emby-Token": "old"])
        #expect(MediaRequestAuth.request(for: base).value(forHTTPHeaderField: "X-Emby-Token") == "new")
    }

    @Test func certificateExceptionStaysInsideItsRoute() {
        MediaRequestAuth.register(base, serverID: serverID, headers: [:], allowsInsecure: true)
        defer { MediaRequestAuth.unregister(serverID: serverID) }
        #expect(MediaRequestAuth.allowsInsecure(for: base))
        #expect(!MediaRequestAuth.allowsInsecure(for: URL(string: "https://auth-tests.invalid/other")!))
        #expect(!MediaRequestAuth.allowsInsecure(for: URL(string: "https://auth-tests.invalid:444/Media")!))
    }
}

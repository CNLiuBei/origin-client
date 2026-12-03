import Foundation
import Testing

@MainActor
struct ServerEndpointTests {
    @Test func domainsKeepTheirOwnTLSAndHostIdentity() async throws {
        for host in ["first.invalid", "second.invalid"] {
            let original = URL(string: "https://\(host)/media")!
            let reached = try await ServerEndpoint.firstReachable([original]) { $0 }
            #expect(reached == original)
            #expect(!ServerEndpoint.bypassesProxy(reached))
        }
        #expect(ServerEndpoint.bypassesProxy(URL(string: "http://192.0.2.2:8096")!))
    }

    @Test(arguments: ["https://backup.invalid/media", "https://primary.invalid/media"])
    func backupRouteReplacesPrefixAndPreservesQuery(_ destination: String) {
        let source = URL(string: "https://primary.invalid/jellyfin")!
        let original = source.appendingPathComponent("Videos/123/stream").appending(queryItems: [URLQueryItem(name: "static", value: "true")])
        let route = URL(string: destination)!
        let redirected = ServerEndpoint.redirect(original, through: route, from: [source])
        #expect(redirected.host() == route.host())
        #expect(redirected.path() == "/media/Videos/123/stream")
        #expect(redirected.query() == "static=true")
    }
}

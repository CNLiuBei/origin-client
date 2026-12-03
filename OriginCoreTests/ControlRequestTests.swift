import Foundation
import Testing

@MainActor
struct ControlRequestTests {
    private func bytes(_ extra: String = "", body: String = "") -> Data {
        Data("POST /config?engine=auto HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n\(extra)\r\n\(body)".utf8)
    }

    @Test(arguments: ["", "-1", "invalid", "999999999999999999999", "1048577"])
    func invalidLengthIsRejected(_ value: String) {
        #expect(throws: (any Error).self) {
            _ = try ControlRequest(bytes("Content-Length: \(value)\r\n"))
        }
    }

    @Test func incompleteRequestCanFinishWithoutLosingBody() throws {
        let partial = bytes("Content-Length: 2\r\n", body: "{")
        #expect(try ControlRequest(partial) == nil)
        let complete = try #require(try ControlRequest(partial + Data("}".utf8)))
        #expect(complete.method == "POST")
        #expect(complete.string("engine") == "auto")
    }

    @Test(arguments: ["Origin: https://example.invalid\r\n", "Sec-Fetch-Site: cross-site\r\n",
                      "Content-Length: 0\r\nContent-Length: 0\r\n", "Transfer-Encoding: chunked\r\n"])
    func unsafeRequestsAreRejected(_ header: String) {
        #expect(throws: (any Error).self) { _ = try ControlRequest(bytes(header)) }
    }

    @Test func rebindingHostAndOversizedHeaderAreRejected() {
        let rebinding = Data("GET /state HTTP/1.1\r\nHost: attacker.invalid:8765\r\n\r\n".utf8)
        #expect(throws: ControlRequestError.forbidden) { _ = try ControlRequest(rebinding) }
        let oversized = Data(repeating: 0x61, count: ControlRequest.maximumHeaderSize + 1)
        #expect(throws: ControlRequestError.tooLarge) { _ = try ControlRequest(oversized) }
    }
}

#if DEBUG
import Foundation

enum ControlRequestError: Error {
    case malformed
    case tooLarge
    case forbidden
}

struct ControlRequest {
    static let maximumBodySize = 1 << 20
    static let maximumHeaderSize = 16 << 10
    static let maximumSize = maximumBodySize + maximumHeaderSize

    let method: String
    let path: String
    let query: [String: String]
    let body: [String: Any]

    /// 不完整返回 nil；无效请求立即拒绝，不能当成“还没接收完”无限累积。
    init?(_ data: Data) throws {
        guard data.count <= Self.maximumSize else { throw ControlRequestError.tooLarge }
        guard let headerEnd = data.range(of: Data("\r\n\r\n".utf8)) else {
            guard data.count <= Self.maximumHeaderSize else { throw ControlRequestError.tooLarge }
            return nil
        }
        guard headerEnd.upperBound <= Self.maximumHeaderSize else { throw ControlRequestError.tooLarge }
        guard let header = String(data: data[..<headerEnd.lowerBound], encoding: .utf8) else {
            throw ControlRequestError.malformed
        }
        let lines = header.components(separatedBy: "\r\n")
        let parts = lines.first?.split(separator: " ") ?? []
        guard parts.count == 3, parts[2] == "HTTP/1.1",
              parts[1].hasPrefix("/"), !parts[1].hasPrefix("//") else { throw ControlRequestError.malformed }
        var headers: [String: String] = [:]
        for line in lines.dropFirst() {
            let pair = line.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
            guard pair.count == 2 else { throw ControlRequestError.malformed }
            let name = pair[0].lowercased()
            guard !name.isEmpty, !name.contains(where: { $0.isWhitespace }), headers[name] == nil else {
                throw ControlRequestError.malformed
            }
            headers[name] = pair[1].trimmingCharacters(in: .whitespaces)
        }
        // 阻止浏览器跨站请求和 DNS rebinding 访问本机控制接口。
        guard let host = headers["host"], let authority = URLComponents(string: "http://" + host),
              ["127.0.0.1", "localhost"].contains(authority.host?.lowercased() ?? ""),
              authority.user == nil, authority.password == nil, authority.path.isEmpty,
              authority.query == nil, authority.fragment == nil,
              headers["origin"] == nil,
              headers["sec-fetch-site"].map({ $0 == "none" }) ?? true else { throw ControlRequestError.forbidden }
        guard headers["transfer-encoding"] == nil else { throw ControlRequestError.malformed }
        let length: Int
        if let raw = headers["content-length"] {
            guard !raw.isEmpty, raw.allSatisfy({ $0.isASCII && $0.isNumber }), let parsed = Int(raw) else {
                throw ControlRequestError.malformed
            }
            length = parsed
        } else {
            length = 0
        }
        guard length <= Self.maximumBodySize else { throw ControlRequestError.tooLarge }
        let bodyData = data[headerEnd.upperBound...]
        guard bodyData.count >= length else { return nil }
        guard bodyData.count == length else { throw ControlRequestError.malformed }
        method = String(parts[0]).uppercased()
        guard let components = URLComponents(string: String(parts[1])) else { throw ControlRequestError.malformed }
        path = components.path
        var query: [String: String] = [:]
        for item in components.queryItems ?? [] { query[item.name] = item.value ?? "" }
        self.query = query
        if bodyData.isEmpty {
            body = [:]
        } else {
            guard let object = try JSONSerialization.jsonObject(with: Data(bodyData)) as? [String: Any] else {
                throw ControlRequestError.malformed
            }
            body = object
        }
    }

    func string(_ key: String) -> String? {
        if let value = query[key] { return value }
        switch body[key] {
        case let value as String: return value
        case let value as NSNumber: return value.stringValue
        default: return nil
        }
    }

    func double(_ key: String) -> Double? {
        guard let value = string(key).flatMap(Double.init), value.isFinite else { return nil }
        return value
    }
}

struct ControlResponse {
    var status = 200
    var contentType = "application/json; charset=utf-8"
    var body = Data()

    static func json(_ object: Any, status: Int = 200) -> ControlResponse {
        let data = (try? JSONSerialization.data(withJSONObject: object, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])) ?? Data()
        return ControlResponse(status: status, body: data)
    }

    static func text(_ text: String, status: Int = 200) -> ControlResponse {
        ControlResponse(status: status, contentType: "text/plain; charset=utf-8", body: Data(text.utf8))
    }

    static func error(_ message: String, status: Int = 400) -> ControlResponse {
        .json(["ok": false, "error": message], status: status)
    }

    static let ok = ControlResponse.json(["ok": true])

    var encoded: Data {
        var head = "HTTP/1.1 \(status) \(status < 400 ? "OK" : "Error")\r\n"
        head += "Content-Type: \(contentType)\r\nContent-Length: \(body.count)\r\nConnection: close\r\n\r\n"
        return Data(head.utf8) + body
    }
}
#endif

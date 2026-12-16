import Foundation

/// GraphQL operation names and errors behind HTTP 200. Pure, unit-tested; the same
/// rules as the Android SDK.
enum GraphQL {
    struct Operation: Equatable { let name: String; let type: String }
    struct Errors: Equatable { let count: Int; let code: String; let message: String; let partial: Bool }

    private static let opInQuery = try? NSRegularExpression(pattern: "^\\s*(query|mutation|subscription)\\s+([A-Za-z_][A-Za-z0-9_]*)")
    private static let typeInQuery = try? NSRegularExpression(pattern: "^\\s*(query|mutation|subscription)\\b")

    static func operation(body: Data?) -> Operation {
        guard let body = body, !body.isEmpty, body.count <= 262_144,
              let j = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any] else { return Operation(name: "", type: "") }
        let query = j["query"] as? String ?? ""
        var name = j["operationName"] as? String ?? ""
        let range = NSRange(query.startIndex..., in: query)
        if name.isEmpty, let m = opInQuery?.firstMatch(in: query, range: range), let r = Range(m.range(at: 2), in: query) {
            name = String(query[r])
        }
        var type = query.isEmpty && !name.isEmpty ? "" : "query"
        if let m = typeInQuery?.firstMatch(in: query, range: range), let r = Range(m.range(at: 1), in: query) {
            type = String(query[r])
        }
        return Operation(name: Redact.cut(name, 128), type: type)
    }

    /// Errors in a GraphQL response body; `partial` when data came with them.
    static func errors(body: Data?) -> Errors? {
        guard let body = body, body.count <= 512 * 1024,
              let j = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any] else { return nil }
        guard let list = j["errors"] as? [[String: Any]], !list.isEmpty else { return Errors(count: 0, code: "", message: "", partial: false) }
        let first = list[0]
        let ext = first["extensions"] as? [String: Any]
        let code = (ext?["code"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            ?? (ext?["classification"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            ?? "GRAPHQL_ERROR"
        let data = j["data"]
        let partial = data != nil && !(data is NSNull)
        return Errors(count: list.count, code: Redact.cut(code, 64), message: Redact.text(first["message"] as? String, max: 256), partial: partial)
    }
}

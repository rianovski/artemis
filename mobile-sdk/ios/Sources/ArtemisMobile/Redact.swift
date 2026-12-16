import CommonCrypto
import Foundation

/// Keeps personal data out of everything the SDK sends. Pure functions, unit-tested,
/// with the same rules as the Android SDK so both platforms group the same way.
enum Redact {
    private static func re(_ p: String, _ o: NSRegularExpression.Options = []) -> NSRegularExpression {
        // The patterns are constants: a failure here is a programming error caught by the tests.
        return (try? NSRegularExpression(pattern: p, options: o)) ?? NSRegularExpression()
    }

    private static let email = re("[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\\.[A-Za-z]{2,}")
    private static let phone = re("(?<![\\w])(\\+?62|0)8[0-9]{7,12}(?![\\w])")
    private static let secret = re("(bearer\\s+|authorization[=: ]+|password[=: ]+|passwd[=: ]+|token[=: ]+|secret[=: ]+|api[_-]?key[=: ]+)[^\\s,;\"']+", .caseInsensitive)
    private static let jwt = re("eyJ[A-Za-z0-9_-]{8,}\\.[A-Za-z0-9_-]{8,}\\.[A-Za-z0-9_-]{8,}")
    private static let longNumber = re("(?<![\\w])[0-9]{10,}(?![\\w])")
    private static let uuid = re("^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
    private static let hexID = re("^[0-9a-fA-F]{16,}$")
    private static let numeric = re("^[0-9]+$")
    private static let mixedID = re("^(?=.*[0-9])[A-Za-z0-9_-]{12,}$")

    private static func replace(_ s: String, _ r: NSRegularExpression, _ template: String) -> String {
        r.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: template)
    }

    private static func matches(_ s: String, _ r: NSRegularExpression) -> Bool {
        r.firstMatch(in: s, range: NSRange(s.startIndex..., in: s)) != nil
    }

    /// A message or stack line with credentials, emails, phone numbers and long numbers replaced.
    static func text(_ s: String?, max: Int = 1024) -> String {
        guard let s = s, !s.isEmpty else { return "" }
        var out = replace(s, jwt, "[jwt]")
        out = replace(out, secret, "$1[redacted]")
        out = replace(out, email, "[email]")
        out = replace(out, phone, "[phone]")
        out = replace(out, longNumber, "[number]")
        return cut(out, max)
    }

    /// A URL's route template: no scheme, host, query or fragment, and path segments
    /// that are identifiers become `{id}` so requests group.
    static func route(_ url: String) -> String {
        var rest = url
        if let scheme = rest.range(of: "://") {
            if let slash = rest[scheme.upperBound...].firstIndex(of: "/") {
                rest = String(rest[slash...])
            } else {
                rest = "/"
            }
        }
        if let q = rest.firstIndex(where: { $0 == "?" || $0 == "#" }) { rest = String(rest[..<q]) }
        if rest.isEmpty { return "/" }
        return rest.split(separator: "/", omittingEmptySubsequences: false).map { seg -> String in
            let s = String(seg)
            if s.isEmpty { return s }
            if matches(s, numeric) || matches(s, uuid) || matches(s, hexID) || matches(s, mixedID) || s.contains("@") { return "{id}" }
            return s
        }.joined(separator: "/")
    }

    static func cut(_ s: String, _ max: Int) -> String {
        s.count <= max ? s : String(s.prefix(max))
    }

    /// A stable, non-reversible user id: SHA-256 of the input, 16 hex characters.
    static func hashID(_ raw: String) -> String {
        let t = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if t.isEmpty { return "" }
        let data = Data(t.utf8)
        var digest = [UInt8](repeating: 0, count: Int(CC_SHA256_DIGEST_LENGTH))
        data.withUnsafeBytes { _ = CC_SHA256($0.baseAddress, CC_LONG(data.count), &digest) }
        return digest.prefix(8).map { String(format: "%02x", $0) }.joined()
    }

    /// Same length and line breaks, no content: the layout stays readable.
    static func mask(_ s: String) -> String {
        String(s.map { $0 == "\n" || $0 == " " ? $0 : "x" })
    }
}

import Foundation

/// How the app's own names reach the intake, as on Android. Pure, unit-tested.
///
/// The intake keeps an app's values only under `custom.` (attributes become
/// `custom_<key>` on each line, events `kind=custom`), so every app gets the same
/// breakdowns and filters without Artemis Insight knowing its business.
enum Names {
    /// Outcomes that count an event as failed.
    static let failed: Set<String> = ["failure", "failed", "error"]

    /// Fields of an event the intake reads as they are; any other is the app's own.
    private static let eventFields: Set<String> = ["outcome", "error.type", "duration_ms", "journey", "journey.step"]

    private static func clean(_ raw: String, keepDots: Bool, max: Int) -> String? {
        let allowed = CharacterSet(charactersIn: keepDots ? "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_." : "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_")
        let mapped = String(raw.trimmingCharacters(in: .whitespaces).unicodeScalars.map { allowed.contains($0) ? Character($0) : "_" })
        let trim = CharacterSet(charactersIn: "_.")
        let s = String(mapped.trimmingCharacters(in: trim).prefix(max)).trimmingCharacters(in: trim)
        return s.isEmpty ? nil : s
    }

    /// `region` → `custom.region`; `user.*` stays (who the user is).
    static func attribute(_ key: String) -> String? {
        let k = key.trimmingCharacters(in: .whitespaces)
        if k.hasPrefix("user.") { return clean(k, keepDots: true, max: 64) }
        let bare = k.hasPrefix("custom.") ? String(k.dropFirst(7)) : k
        return clean(bare, keepDots: false, max: 48).map { "custom." + $0 }
    }

    /// `new_checkout` → `flag.new_checkout`: a feature flag, a facet on the Mobile page.
    static func flag(_ name: String) -> String? {
        let n = name.trimmingCharacters(in: .whitespaces)
        let bare = n.hasPrefix("flag.") ? String(n.dropFirst(5)) : n
        return clean(bare, keepDots: false, max: 48).map { "flag." + $0 }
    }

    /// The globals a crash keeps for the line sent on the next launch, one
    /// `key=value` per line with no line breaks in either (the signal handler
    /// can only write bytes prepared ahead of time).
    static func crashContext(_ globals: [String: String], max: Int) -> String {
        var out = ""
        for (k, v) in globals.sorted(by: { $0.key < $1.key }) {
            let line = "g." + k + "=" + v.replacingOccurrences(of: "\n", with: " ").replacingOccurrences(of: "\r", with: " ") + "\n"
            if k.contains("=") || k.contains("\n") || out.utf8.count + line.utf8.count > max { continue }
            out += line
        }
        return out
    }

    /// `checkout.submit` → `custom.checkout.submit`; `journey.step` stays.
    static func event(_ name: String) -> String? {
        let n = name.trimmingCharacters(in: .whitespaces)
        if n == "journey.step" { return n }
        let bare = n.hasPrefix("custom.") ? String(n.dropFirst(7)) : n
        return clean(bare, keepDots: true, max: 57).map { "custom." + $0 }
    }

    static func eventAttributes(_ attributes: [String: Any]) -> [String: Any?] {
        var out: [String: Any?] = [:]
        for (k, v) in attributes {
            if eventFields.contains(k) || k.hasPrefix("custom.") { out[k] = v } else if let name = attribute(k) { out[name] = v }
        }
        return out
    }

    /// The CI build id the app passes, else Info.plist `ArtemisBuild` (`$(ARTEMIS_BUILD)`,
    /// written by the pipeline): the server finds the build's dSYMs by it. A setting the
    /// build left unresolved counts as none.
    static func build(_ built: String, plist: String) -> String {
        for s in [built, plist] {
            let v = s.trimmingCharacters(in: .whitespaces)
            if !v.isEmpty && !v.hasPrefix("$(") { return String(v.prefix(64)) }
        }
        return ""
    }

    /// The built address, else the app's Info.plist `ArtemisEndpoint`; no trailing slash.
    static func endpoint(_ built: String, plist: String) -> String {
        var s = built.trimmingCharacters(in: .whitespaces)
        if s.isEmpty { s = plist.trimmingCharacters(in: .whitespaces) }
        while s.hasSuffix("/") { s.removeLast() }
        return s
    }
}

import Foundation

/// One native-generated distributed trace. Contains no collector/session credentials.
public struct RUMNetworkTrace: Sendable {
    let owner: UUID
    let identifier: UUID
    public let traceparent: String
}

func canonicalTraceOrigin(_ value: URL) -> String? {
    guard value.scheme == "https", let host = value.host?.lowercased(),
          !host.isEmpty, value.user == nil, value.password == nil,
          value.query == nil, value.fragment == nil,
          value.path.isEmpty || value.path == "/",
          (1...65535).contains(value.port ?? 443) else { return nil }
    let authority = host.contains(":") && !host.hasPrefix("[") ? "[\(host)]" : host
    return "https://\(authority)" + ((value.port ?? 443) == 443 ? "" : ":\(value.port!)")
}

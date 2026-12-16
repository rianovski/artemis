import Foundation

public enum Attribute: Codable, Sendable, Equatable {
    case string(String), number(Double), boolean(Bool)
    public func encode(to encoder: Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self { case .string(let v): try c.encode(v); case .number(let v): try c.encode(v); case .boolean(let v): try c.encode(v) }
    }
    public init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        if let v = try? c.decode(Bool.self) { self = .boolean(v) }
        else if let v = try? c.decode(Double.self) { self = .number(v) }
        else { self = .string(try c.decode(String.self)) }
    }
}
public enum EventKind: String, Codable, Sendable { case view, action, error, network, vital, lifecycle, custom }
public enum RUMPlatform: String, Codable, Sendable { case ios; case reactNative = "react_native"; case flutter }
public struct RUMOptions: Sendable {
    public var platform: RUMPlatform = .ios
    public var endpoint: URL
    public var projectKey: String
    public var application: String
    public var release: String
    public var buildID: String
    public var allowedAttributes: Set<String> = []
    public var traceHosts: Set<String> = []
    /// Exact HTTPS origins for transports using prepareNetworkTrace. Include non-default ports.
    public var traceOrigins: Set<String> = []
    public var maxQueueItems = 256
    public var maxQueueBytes = 262144
    public var maxBatchItems = 64
    public var maxBatchBytes = 65536
    public var maxEventAge: TimeInterval = 60
    public var maxRetries = 2
    public var retryDelay: TimeInterval = 0.25
    public var requestTimeout: TimeInterval = 10
    public var flushInterval: TimeInterval = 5
    /// Dedicated application-private file. On iOS protected until first unlock; never place in shared storage.
    public var persistenceURL: URL? = nil
    var persistenceBeforeWrite: (@Sendable () -> Void)? = nil
    public init(endpoint: URL, projectKey: String, application: String, release: String, buildID: String) {
        self.endpoint = endpoint; self.projectKey = projectKey; self.application = application; self.release = release; self.buildID = buildID
    }
}
public struct RUMStats: Sendable { public internal(set) var queuedItems = 0, queuedBytes = 0, dropped = 0, sent = 0, retries = 0, failures = 0 }
public enum RUMConfigurationError: Error { case invalidConfiguration }
struct Event: Codable, Sendable {
    let id: String, kind: EventKind
    let wall_time_ms: UInt64, monotonic_ms: UInt64
    let name: String
    let attributes: [String: Attribute]
    let trace_id: String?, span_id: String?
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id); try c.encode(kind, forKey: .kind)
        try c.encode(wall_time_ms, forKey: .wall_time_ms); try c.encode(monotonic_ms, forKey: .monotonic_ms)
        try c.encode(name, forKey: .name); try c.encode(attributes, forKey: .attributes)
        try c.encode(trace_id, forKey: .trace_id); try c.encode(span_id, forKey: .span_id)
    }
}
struct Batch: Encodable { let schema_version = 1; let stream_id: String; let epoch = 0; let batch_id: String; let first_sequence: UInt64; let events: [Event] }
struct Bootstrap: Codable { let session_id: String, ingest_token: String; let expires_at_ms: UInt64 }
struct Receipt: Decodable { let batch_id: String; let first_sequence: UInt64, last_sequence: UInt64; let duplicate: Bool }
func randomID() -> String { UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased() }
func clean(_ value: String, limit: Int = 128) -> String {
    let first = value.split(whereSeparator: { $0 == "?" || $0 == "#" }).first.map(String.init) ?? ""
    var result = ""
    for scalar in first.unicodeScalars where !CharacterSet.controlCharacters.contains(scalar) {
        if result.utf8.count + scalar.utf8.count > limit { break }; result.unicodeScalars.append(scalar)
    }
    return result
}
func sensitive(_ key: String) -> Bool {
    ["clipboard", "password", "passwd", "secret", "token", "authorization", "cookie", "credential", "email", "phone", "address", "user", "session", "body", "header", "stack", "message", "url", "query"].contains { key.lowercased().contains($0) }
}
public protocol RUMTransport: Sendable { func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) }
public final class URLSessionTransport: RUMTransport, @unchecked Sendable {
    private let session: URLSession
    private let authenticationDelegate: (any URLSessionDelegate)?
    /// Custom delegates can supply application-scoped server trust policy. Privacy settings below remain enforced.
    public init(configuration: URLSessionConfiguration = .ephemeral, delegate: (any URLSessionDelegate)? = nil) {
        authenticationDelegate = delegate
        let config = configuration.copy() as! URLSessionConfiguration
        config.httpCookieStorage = nil; config.httpShouldSetCookies = false; config.urlCache = nil; config.httpAdditionalHeaders = nil
        config.urlCredentialStorage = nil; config.timeoutIntervalForResource = 60; config.requestCachePolicy = .reloadIgnoringLocalCacheData
        session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
    }
    public func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let (bytes, response) = try await session.bytes(for: request, delegate: NoRedirect(authenticationDelegate: authenticationDelegate))
        guard let response = response as? HTTPURLResponse, response.expectedContentLength <= 65536 else { bytes.task.cancel(); throw URLError(.badServerResponse) }
        var data = Data()
        for try await byte in bytes {
            guard data.count < 65536 else { bytes.task.cancel(); throw URLError(.dataLengthExceedsMaximum) }
            data.append(byte)
        }
        return (data, response)
    }
    deinit { session.invalidateAndCancel() }
}
final class NoRedirect: NSObject, URLSessionTaskDelegate {
    private let authenticationDelegate: (any URLSessionDelegate)?
    init(authenticationDelegate: (any URLSessionDelegate)?) { self.authenticationDelegate = authenticationDelegate }
    func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust else {
            completionHandler(.cancelAuthenticationChallenge, nil); return
        }
        if let taskHandler = (authenticationDelegate as? any URLSessionTaskDelegate)?.urlSession(_:task:didReceive:completionHandler:) {
            taskHandler(session, task, challenge, completionHandler)
        } else if let handler = authenticationDelegate?.urlSession(_:didReceive:completionHandler:) {
            handler(session, challenge, completionHandler)
        } else { completionHandler(.performDefaultHandling, nil) }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) { completionHandler(nil) }
}

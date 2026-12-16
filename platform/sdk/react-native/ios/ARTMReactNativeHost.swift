import Foundation
import ArtemisRUM

private final class StringReply: @unchecked Sendable {
    let callback: (String?) -> Void
    init(_ callback: @escaping (String?) -> Void) { self.callback = callback }
    func send(_ value: String?) { DispatchQueue.main.async { self.callback(value) } }
}
private final class BoolReply: @unchecked Sendable {
    let callback: (Bool) -> Void
    init(_ callback: @escaping (Bool) -> Void) { self.callback = callback }
    func send(_ value: Bool) { DispatchQueue.main.async { self.callback(value) } }
}

/// Install one existing native actor. JS and native instrumentation use the same session/queue.
@objc(ARTMReactNativeHost) public final class ReactNativeHost: NSObject, @unchecked Sendable {
    private static let guardLock = NSLock()
    nonisolated(unsafe) private static var installed: ReactNativeHost?
    let client: RUMClient
    let labels: Set<String>, metricKeys: Set<String>, traceHosts: Set<String>
    let nativeNetwork: Bool
    let networkSession: URLSession?
    private let networkLock = NSLock()
    private var networkTokens: [String: RUMCaptureLease] = [:]
    func networkToken(_ token: String, lease: RUMCaptureLease?) -> Bool {
        networkLock.lock(); defer { networkLock.unlock() }
        guard nativeNetwork else { return true }
        if let lease {
            guard networkTokens.count < 128 || networkTokens[token] != nil else { return false }
            networkTokens[token] = lease
        } else { networkTokens.removeValue(forKey: token) }
        return true
    }
    func networkLease(_ token: String) -> RUMCaptureLease? {
        networkLock.lock(); defer { networkLock.unlock() }
        guard let lease = networkTokens[token], lease == client.captureLease() else { return nil }
        return lease
    }
    public init(client: RUMClient, labels: Set<String>, metricKeys: Set<String>, traceHosts: Set<String> = [], nativeNetwork: Bool = false, networkSession: URLSession? = nil) throws {
        guard labels.count <= 256, metricKeys.count <= 32, traceHosts.count <= 64,
              labels.allSatisfy({ $0.range(of: "^[A-Za-z0-9_./:{} -]{1,128}\\z", options: .regularExpression) != nil }),
              metricKeys.allSatisfy({ $0.range(of: "^[A-Za-z0-9_.-]{1,64}\\z", options: .regularExpression) != nil && $0.range(of: "password|passwd|secret|token|cookie|authorization|clipboard|request\\.body|response\\.body", options: [.regularExpression, .caseInsensitive]) == nil }),
              traceHosts.allSatisfy({ $0.range(of: "^[a-z0-9.-]{1,253}\\z", options: .regularExpression) != nil }) else { throw RUMConfigurationError.invalidConfiguration }
        guard !nativeNetwork || networkSession != nil else { throw RUMConfigurationError.invalidConfiguration }
        self.client = client; self.labels = labels; self.metricKeys = metricKeys; self.traceHosts = traceHosts; self.nativeNetwork = nativeNetwork; self.networkSession = networkSession
        super.init()
    }
    public func install() throws {
        Self.guardLock.lock(); defer { Self.guardLock.unlock() }
        guard Self.installed == nil || Self.installed?.client === client else { throw RUMConfigurationError.invalidConfiguration }
        Self.installed = self
    }
    @objc public static func connection() -> ReactNativeConnection? {
        guardLock.lock(); defer { guardLock.unlock() }
        return installed.map { ReactNativeConnection(host: $0) }
    }
    @objc public static func handlesNetwork(_ request: URLRequest) -> Bool {
        guardLock.lock(); defer { guardLock.unlock() }
        return installed?.nativeNetwork == true && request.value(forHTTPHeaderField: "X-Artemis-RUM-Route") != nil && ["https", "http"].contains(request.url?.scheme ?? "")
    }
    @objc public static func networkRequest(_ request: URLRequest) -> ReactNativeNetworkRequest? {
        guardLock.lock(); defer { guardLock.unlock() }
        return installed.flatMap { $0.nativeNetwork ? ReactNativeNetworkRequest(host: $0, request: request) : nil }
    }
}

private final class NetworkReply: @unchecked Sendable {
    let callback: (Data?, URLResponse?, NSError?) -> Void
    init(_ callback: @escaping (Data?, URLResponse?, NSError?) -> Void) { self.callback = callback }
}
@objc(ARTMReactNativeNetworkRequest) public final class ReactNativeNetworkRequest: NSObject, @unchecked Sendable {
    private let host: ReactNativeHost
    private let request: URLRequest
    private let label: String?
    private let lease: RUMCaptureLease?
    private let lock = NSLock()
    private var task: Task<Void, Never>?
    private var cancelled = false
    init(host: ReactNativeHost, request: URLRequest) {
        self.host = host
        var clean = request
        label = request.value(forHTTPHeaderField: "X-Artemis-RUM-Route")
        lease = host.networkLease(request.value(forHTTPHeaderField: "X-Artemis-RUM-Lease") ?? "")
        clean.setValue(nil, forHTTPHeaderField: "X-Artemis-RUM-Route")
        clean.setValue(nil, forHTTPHeaderField: "X-Artemis-RUM-Lease")
        self.request = clean
        super.init()
    }
    @objc public func start(_ completion: @escaping (Data?, URLResponse?, NSError?) -> Void) {
        let reply = NetworkReply(completion)
        lock.lock(); defer { lock.unlock() }
        guard task == nil else { return }
        if cancelled { reply.callback(nil, nil, URLError(.cancelled) as NSError); return }
        task = Task { [self] in
            do {
                guard let session = host.networkSession else { throw URLError(.unsupportedURL) }
                let result: (Data, URLResponse)
                if let label, host.labels.contains(label) {
                    result = try await InstrumentedURLSession(client: host.client, session: session).data(for: request, lease: lease)
                } else { result = try await session.data(for: request) }
                reply.callback(result.0, result.1, nil)
            } catch { reply.callback(nil, nil, error as NSError) }
        }
    }
    @objc public func cancel() { lock.lock(); cancelled = true; task?.cancel(); lock.unlock() }
}

@objc(ARTMReactNativeConnection) public final class ReactNativeConnection: NSObject, @unchecked Sendable {
    private let host: ReactNativeHost
    private let lock = NSLock()
    private var token = "", revision = 0
    private var lease: RUMCaptureLease?
    private var invalid = false, running = false
    private var commands: [@Sendable () async -> Void] = []
    private var emergencyControl: (@Sendable () async -> Void)?
    init(host: ReactNativeHost) { self.host = host }
    deinit { _ = host.networkToken(token, lease: nil) }
    private func encoded(_ value: [String: Any]) -> String? {
        guard let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]), data.count <= 65536 else { return nil }
        return String(data: data, encoding: .utf8)
    }
    @objc public func state() -> String? {
        lock.lock(); defer { lock.unlock() }
        guard !invalid else { return nil }
        let current = host.client.captureLease()
        if lease != current {
            _ = host.networkToken(token, lease: nil)
            lease = current; token = current == nil ? "" : UUID().uuidString
        }
        if let current, !host.networkToken(token, lease: current) { return nil }
        return encoded(["enabled": current != nil, "lease": token, "labels": host.labels.sorted(), "metricKeys": host.metricKeys.sorted(), "traceHosts": host.traceHosts.sorted(), "nativeNetwork": host.nativeNetwork])
    }
    private func enqueue(_ work: @escaping @Sendable () async -> Void) -> Bool {
        lock.lock()
        guard !invalid, emergencyControl == nil, commands.count < 128 else { lock.unlock(); return false }
        commands.append(work)
        if !running { running = true; Task { await drain() } }
        lock.unlock(); return true
    }
    private func take() -> (@Sendable () async -> Void)? {
        lock.lock(); defer { lock.unlock() }
        if !commands.isEmpty { return commands.removeFirst() }
        if let work = emergencyControl { emergencyControl = nil; return work }
        running = false; return nil
    }
    private func drain() async { while let next = take() { await next() } }
    private func transition(reserved: Bool, reply: StringReply, operation: @escaping @Sendable (RUMBridgeFence) async -> Bool) {
        lock.lock()
        guard !invalid else { lock.unlock(); reply.send(nil); return }
        _ = host.networkToken(token, lease: nil)
        revision += 1; token = ""; lease = nil
        let version = revision
        let fence = host.client.beginBridgeTransition()
        let work: @Sendable () async -> Void = { [self] in
            let applied = await operation(fence)
            let completed = await host.client.completeBridgeTransition(fence)
            reply.send(applied && completed && live(version) ? state() : nil)
        }
        guard emergencyControl == nil else { lock.unlock(); reply.send(nil); return }
        if commands.count < 128 { commands.append(work) }
        else if reserved { emergencyControl = work }
        else { lock.unlock(); reply.send(nil); return }
        if !running { running = true; Task { await drain() } }
        lock.unlock()
    }
    private func live(_ version: Int) -> Bool { lock.lock(); defer { lock.unlock() }; return !invalid && revision == version }
    @objc public func consent(_ enabled: Bool, completion: @escaping (String?) -> Void) {
        transition(reserved: !enabled, reply: StringReply(completion)) { [self] fence in await host.client.applyBridgeConsent(enabled, fence: fence) }
    }
    @objc public func resetAccount(_ completion: @escaping (String?) -> Void) {
        transition(reserved: true, reply: StringReply(completion)) { [self] fence in await host.client.applyBridgeAccountReset(fence: fence) }
    }
    @objc public func capture(_ received: String, kind: String, label: String, keys: [String], values: [NSNumber], completion: @escaping (Bool) -> Void) {
        let reply = BoolReply(completion)
        guard host.labels.contains(label), keys.count == values.count, keys.count <= 32, Set(keys).count == keys.count,
              keys.allSatisfy(host.metricKeys.contains), values.allSatisfy({ $0.doubleValue.isFinite }), let eventKind = EventKind(rawValue: kind) else { reply.send(false); return }
        if [.view, .action, .error, .lifecycle].contains(eventKind), !keys.isEmpty { reply.send(false); return }
        if eventKind == .network, host.nativeNetwork { reply.send(false); return }
        lock.lock()
        guard !invalid, !token.isEmpty, token == received, let captured = lease, captured == host.client.captureLease() else { lock.unlock(); reply.send(false); return }
        let version = revision
        lock.unlock()
        let attributes = Dictionary(uniqueKeysWithValues: zip(keys, values.map { Attribute.number($0.doubleValue) }))
        if !enqueue({ [self] in
            guard live(version), host.client.captureLease() == captured else { reply.send(false); return }
            await host.client.addEvent(eventKind, name: label, attributes: attributes, lease: captured)
            reply.send(true)
        }) { reply.send(false) }
    }
    @objc public func flush(_ completion: @escaping (Bool) -> Void) {
        let reply = BoolReply(completion)
        if !enqueue({ [self] in await host.client.flush(); let stats = await host.client.getStats(); reply.send(stats.queuedItems == 0) }) { reply.send(false) }
    }
    @objc public func stats(_ completion: @escaping (String?) -> Void) {
        let reply = StringReply(completion)
        if !enqueue({ [self] in
            let stats = await host.client.getStats()
            reply.send(encoded(["queued": stats.queuedItems, "bytes": stats.queuedBytes, "dropped": stats.dropped, "sent": stats.sent, "retries": stats.retries, "failures": stats.failures]))
        }) { reply.send(nil) }
    }
    @objc public func invalidate() { lock.lock(); _ = host.networkToken(token, lease: nil); invalid = true; revision += 1; token = ""; lease = nil; lock.unlock() }
}

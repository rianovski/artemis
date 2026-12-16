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

/// Install one existing native actor. Dart and native instrumentation use the same session/queue.
@objc(ARTMFlutterHost) public final class FlutterHost: NSObject, @unchecked Sendable {
    private static let guardLock = NSLock()
    nonisolated(unsafe) private static var installed: FlutterHost?
    let client: RUMClient
    let labels: Set<String>, metricKeys: Set<String>, traceHosts: Set<String>
    let nativeNetwork: Bool
    let traceOrigins: Set<String>
    public init(client: RUMClient, labels: Set<String>, metricKeys: Set<String>, traceHosts: Set<String> = [], nativeNetwork: Bool = false, traceOrigins: Set<String> = []) throws {
        guard traceOrigins.count <= 64, traceOrigins.allSatisfy({ value in
            guard let url = URL(string: value), url.scheme == "https", let host = url.host?.lowercased(), url.user == nil, url.password == nil, url.query == nil, url.fragment == nil, url.path.isEmpty, (1...65535).contains(url.port ?? 443) else { return false }; return value == "https://" + host + ((url.port ?? 443) == 443 ? "" : ":\(url.port!)")
        }), labels.count <= 256, metricKeys.count <= 32, traceHosts.count <= 64,
              labels.allSatisfy({ $0.range(of: "^[A-Za-z0-9_./:{} -]{1,128}\\z", options: .regularExpression) != nil }),
              metricKeys.allSatisfy({ $0.range(of: "^[A-Za-z0-9_.-]{1,64}\\z", options: .regularExpression) != nil && $0.range(of: "password|passwd|secret|token|cookie|authorization|clipboard|request\\.body|response\\.body", options: [.regularExpression, .caseInsensitive]) == nil }),
              traceHosts.allSatisfy({ $0.range(of: "^[a-z0-9.-]{1,253}\\z", options: .regularExpression) != nil }) else { throw RUMConfigurationError.invalidConfiguration }
        self.client = client; self.labels = labels; self.metricKeys = metricKeys; self.traceHosts = traceHosts; self.nativeNetwork = nativeNetwork; self.traceOrigins = traceOrigins
        super.init()
    }
    public func install() throws {
        Self.guardLock.lock(); defer { Self.guardLock.unlock() }
        guard Self.installed == nil || Self.installed?.client === client else { throw RUMConfigurationError.invalidConfiguration }
        Self.installed = self
    }
    @objc public static func connection() -> FlutterConnection? {
        guardLock.lock(); defer { guardLock.unlock() }
        return installed.map { FlutterConnection(host: $0) }
    }
}

@objc(ARTMFlutterConnection) public final class FlutterConnection: NSObject, @unchecked Sendable {
    private let host: FlutterHost
    private let lock = NSLock()
    private struct Network { let context: RUMNetworkTrace; let route: String; let start: TimeInterval }
    private var networks: [String: Network] = [:]
    private var token = "", revision = 0
    private var lease: RUMCaptureLease?
    private var invalid = false, running = false
    private var commands: [@Sendable () async -> Void] = []
    private var emergencyControl: (@Sendable () async -> Void)?
    init(host: FlutterHost) { self.host = host }
    private func encoded(_ value: [String: Any]) -> String? {
        guard let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]), data.count <= 65536 else { return nil }
        return String(data: data, encoding: .utf8)
    }
    @objc public func state() -> String? {
        lock.lock(); defer { lock.unlock() }
        guard !invalid else { return nil }
        let current = host.client.captureLease()
        if lease != current { lease = current; token = current == nil ? "" : UUID().uuidString }
        return encoded(["enabled": current != nil, "lease": token, "labels": host.labels.sorted(), "metricKeys": host.metricKeys.sorted(), "traceOrigins": host.traceOrigins.sorted(), "traceHosts": host.traceHosts.sorted(), "nativeNetwork": host.nativeNetwork])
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
        revision += 1; networks.removeAll(); token = ""; lease = nil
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
        if eventKind == .vital, keys.count != 1 { reply.send(false); return }
        if eventKind == .network {
            let numbers = Dictionary(uniqueKeysWithValues: zip(keys, values.map { $0.doubleValue }))
            guard !host.nativeNetwork, Set(keys).isSubset(of: ["network.duration_ms", "network.status"]),
                  let duration = numbers["network.duration_ms"], duration >= 0,
                  numbers["network.status"].map({ $0.rounded() == $0 && (100...599).contains($0) }) ?? true else { reply.send(false); return }
        }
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
    @objc public func networkPrepare(_ received: String, origin: String, route: String, completion: @escaping (String?) -> Void) {
        let reply = StringReply(completion)
        lock.lock()
        let current = host.client.captureLease()
        guard !invalid, !host.nativeNetwork, token == received, !token.isEmpty, let captured = lease, captured == current,
              host.labels.contains(route), host.traceOrigins.contains(origin), let url = URL(string: origin) else { lock.unlock(); reply.send(nil); return }
        let version = revision
        lock.unlock()
        if !enqueue({ [self] in
            guard live(version), let context = await host.client.prepareNetworkTrace(origin: url, lease: captured) else { reply.send(nil); return }
            let response = retainNetwork(context, route: route, version: version)
            reply.send(response)
        }) { reply.send(nil) }
    }
    private func retainNetwork(_ context: RUMNetworkTrace, route: String, version: Int) -> String? {
        lock.lock(); defer { lock.unlock() }
        let now = ProcessInfo.processInfo.systemUptime
        networks = networks.filter { now - $0.value.start <= 120 }
        guard !invalid, revision == version, networks.count < 64 else { return nil }
        let handle = UUID().uuidString
        networks[handle] = Network(context: context, route: route, start: now)
        return encoded(["handle": handle, "traceparent": context.traceparent])
    }
    @objc public func networkComplete(_ received: String, handle: String, status: NSNumber?, completion: @escaping (Bool) -> Void) {
        let reply = BoolReply(completion)
        lock.lock()
        guard let entry = networks.removeValue(forKey: handle), !invalid, token == received, !token.isEmpty,
              status.map({ $0.doubleValue.isFinite && $0.doubleValue.rounded() == $0.doubleValue && (100...599).contains($0.intValue) }) ?? true else { lock.unlock(); reply.send(false); return }
        let version = revision
        lock.unlock()
        if !enqueue({ [self] in
            guard live(version) else { reply.send(false); return }
            reply.send(await host.client.completeNetworkTrace(entry.context, route: entry.route, status: status?.intValue))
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
    @objc public func invalidate() { lock.lock(); invalid = true; revision += 1; networks.removeAll(); token = ""; lease = nil; lock.unlock() }
}

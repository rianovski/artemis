import Foundation

/// One consent-scoped producer. Event labels and allowlisted values must be application-owned safe metadata.
public actor RUMClient {
    private nonisolated let captureGate = CaptureGate()
    private let options: RUMOptions
    private let transport: any RUMTransport
    private let persistence: PersistenceWorker?
    private var persistenceTimer: Task<Void, Never>?
    private var consent = false
    private var generation = 0
    private var queue: [Entry] = []
    private var stream = randomID()
    private var sequence: UInt64 = 0
    private var bootstrapID = randomID(), capability = randomID() + randomID()
    private var session: Bootstrap?
    private var origin = ProcessInfo.processInfo.systemUptime
    private var delivery: Task<Void, Never>?
    private var timer: Task<Void, Never>?
    private var stats = RUMStats()
    private var pending: Pending?
    private var pausedAfterFailure = false
    private let networkTraceOwner = UUID()
    private struct NetworkTraceEntry {
        let lease: RUMCaptureLease
        let start: TimeInterval
        let trace: String
        let span: String
    }
    private var networkTraces: [UUID: NetworkTraceEntry] = [:]
    private struct Pending: Codable, Sendable { let body: Data; let id: String; let first: UInt64; let count: Int }
    private struct Spool: Codable, Sendable {
        let application: String, release: String, build: String
        let platform: RUMPlatform
        let endpoint: String
        let projectKey: String
        let allowedAttributes: Set<String>
        let queue: [Entry]
        let stream: String, bootstrapID: String, capability: String
        let sequence: UInt64
        let session: Bootstrap?
        let pending: Pending?
        let origin: TimeInterval
        let saved: TimeInterval
    }
    private struct Entry: Codable, Sendable { let event: Event; let bytes: Int; let at: TimeInterval }
    public init(options: RUMOptions, transport: any RUMTransport = URLSessionTransport()) throws {
        let u = options.endpoint
        let loopback = ["localhost", "127.0.0.1", "::1", "[::1]"].contains(u.host ?? "")
        guard u.scheme == "https" || (u.scheme == "http" && loopback), u.host != nil,
              u.user == nil, u.password == nil, u.query == nil, u.fragment == nil,
              (32...256).contains(options.projectKey.utf8.count), options.projectKey.utf8.allSatisfy({ (33...126).contains($0) }),
              [options.application, options.release, options.buildID].allSatisfy({ !$0.isEmpty && $0.utf8.count <= 128 && clean($0) == $0 }),
              (1...4096).contains(options.maxQueueItems), (1024...4194304).contains(options.maxQueueBytes),
              (1...256).contains(options.maxBatchItems), (1024...262144).contains(options.maxBatchBytes),
              options.maxEventAge.isFinite, (1...3600).contains(options.maxEventAge),
              (0...5).contains(options.maxRetries), options.retryDelay.isFinite, (0...30).contains(options.retryDelay),
              options.requestTimeout.isFinite, (0.01...60).contains(options.requestTimeout),
              options.flushInterval.isFinite, (0...60).contains(options.flushInterval) else { throw RUMConfigurationError.invalidConfiguration }
        self.options = options; self.transport = transport
        persistence = options.persistenceURL.map { PersistenceWorker(url: $0, byteLimit: options.maxQueueBytes * 3 + 4096, beforeWrite: options.persistenceBeforeWrite) }
    }
    deinit { delivery?.cancel(); timer?.cancel(); persistenceTimer?.cancel() }
    public func setConsent(rum: Bool) async {
        let supersededBridge = captureGate.beginNativeTransition()
        if supersededBridge && rum {
            // A direct native grant overtakes queued bridge controls only after purging their old context.
            consent = false; reset()
            let version = generation
            await persistence?.barrier()
            guard generation == version else { return }
        }
        await applyConsent(rum: rum)
    }
    private func applyConsent(rum: Bool) async {
        if !rum { consent = false; reset(); await persistence?.barrier(); return }
        if consent { captureGate.update(generation: generation, enabled: true); return }
        generation += 1
        captureGate.update(generation: generation, enabled: false)
        let version = generation
        persistence?.fence(version, purge: false)
        let options = options
        let restored = await persistence?.read { Self.readSpool(options: options) }
        guard version == generation else { return }
        if let value = restored {
            queue = value.queue; stream = value.stream; bootstrapID = value.bootstrapID; capability = value.capability
            sequence = value.sequence; session = value.session; pending = value.pending; origin = value.origin; sync()
        }
        consent = true; captureGate.update(generation: generation, enabled: true); schedule()
    }
    /// Completes after all previously scheduled disk work is fenced and the account spool is purged.
    public func resetAccount() async { _ = captureGate.beginNativeTransition(); reset(); await persistence?.barrier() }
    public func stop() async { _ = captureGate.beginNativeTransition(); consent = false; reset(); await persistence?.barrier() }
    private func reset() {
        networkTraces.removeAll()
        generation += 1; captureGate.update(generation: generation, enabled: consent); delivery?.cancel(); delivery = nil; timer?.cancel(); timer = nil
        persistenceTimer?.cancel(); persistenceTimer = nil
        persistence?.fence(generation, purge: true)
        stats.dropped += queue.count; queue.removeAll(); session = nil
        bootstrapID = randomID(); capability = randomID() + randomID(); stream = randomID(); sequence = 0
        origin = ProcessInfo.processInfo.systemUptime; pending = nil; pausedAfterFailure = false; sync()
    }
    private func sync() { stats.queuedItems = queue.count; stats.queuedBytes = queue.reduce(0) { $0 + $1.bytes } }
    public func getStats() -> RUMStats { var result = stats; result.failures += persistence?.snapshotStats().failures ?? 0; return result }
    /// Synchronous privacy fence for a host-owned, ordered language bridge. Cancels active delivery
    /// and invalidates callback leases. Follow with awaited setConsent/resetAccount to apply policy
    /// and purge; this transient fence alone does not delete queued or persisted events.
    public nonisolated func pauseCaptureForBridge() { captureGate.pause() }
    /// Holds capture and delivery across queued consent/account controls, including async disk work.
    public nonisolated func beginBridgeTransition() -> RUMBridgeFence { captureGate.beginBridgeTransition() }
    @discardableResult public func applyBridgeConsent(_ rum: Bool, fence: RUMBridgeFence) async -> Bool {
        guard captureGate.permitsBridgeControl(fence) else { return false }
        await applyConsent(rum: rum)
        return captureGate.permitsBridgeControl(fence)
    }
    @discardableResult public func applyBridgeAccountReset(fence: RUMBridgeFence) async -> Bool {
        guard captureGate.permitsBridgeControl(fence) else { return false }
        reset(); await persistence?.barrier()
        return captureGate.permitsBridgeControl(fence)
    }
    @discardableResult public func completeBridgeTransition(_ fence: RUMBridgeFence) -> Bool {
        let current = captureGate.completeBridgeTransition(fence)
        if current { schedule() }
        return current
    }
    nonisolated func fenceForBridge() { pauseCaptureForBridge() }
    public nonisolated func captureLease() -> RUMCaptureLease? { captureGate.snapshot() }
    private func accepts(_ lease: RUMCaptureLease) -> Bool {
        consent && lease.generation == generation && captureGate.owns(lease) && captureGate.enabled(for: generation)
    }
    /// For an explicit transport that disables automatic redirects and strips context on every hop.
    /// Only exact, host-configured HTTPS origins are accepted. At most 64 contexts live for 120 seconds.
    public func prepareNetworkTrace(origin: URL, lease: RUMCaptureLease) -> RUMNetworkTrace? {
        let now = ProcessInfo.processInfo.systemUptime
        networkTraces = networkTraces.filter { now - $0.value.start <= 120 && accepts($0.value.lease) }
        guard accepts(lease), networkTraces.count < 64, options.traceOrigins.count <= 64,
              let canonical = canonicalTraceOrigin(origin), options.traceOrigins.contains(canonical) else { return nil }
        let identifier = UUID(), trace = randomID(), span = String(randomID().prefix(16))
        networkTraces[identifier] = NetworkTraceEntry(lease: lease, start: now, trace: trace, span: span)
        return RUMNetworkTrace(owner: networkTraceOwner, identifier: identifier, traceparent: "00-\(trace)-\(span)-01")
    }
    /// Consumes a context once, including when it has become stale or completion metadata is invalid.
    @discardableResult public func completeNetworkTrace(_ context: RUMNetworkTrace, route: String, status: Int?) -> Bool {
        guard context.owner == networkTraceOwner,
              let entry = networkTraces.removeValue(forKey: context.identifier), accepts(entry.lease) else { return false }
        let elapsed = ProcessInfo.processInfo.systemUptime - entry.start
        guard elapsed >= 0, elapsed <= 120, status.map({ (100...599).contains($0) }) ?? true,
              !route.isEmpty, route.utf8.count <= 128, clean(route) == route else { return false }
        var attributes: [String: Attribute] = ["network.duration_ms": .number(elapsed * 1000), "provenance": .string("explicit_trace_transport")]
        if let status { attributes["network.status"] = .number(Double(status)) }
        enqueue(.network, name: route, attributes: attributes, trusted: true, trace: entry.trace, span: entry.span)
        return true
    }
    public func addEvent(_ kind: EventKind, name: String, attributes: [String: Attribute] = [:], lease: RUMCaptureLease) {
        guard accepts(lease) else { return }; enqueue(kind, name: name, attributes: attributes, trusted: false)
    }
    func callbackEvent(_ lease: RUMCaptureLease, kind: EventKind, name: String, attributes: [String: Attribute] = [:]) {
        guard accepts(lease) else { return }; enqueue(kind, name: name, attributes: attributes, trusted: true)
    }
    func flush(ifCurrent lease: RUMCaptureLease) async { guard accepts(lease) else { return }; await flush() }
    public func startView(_ safeRoute: String) { addEvent(.view, name: safeRoute) }
    public func addAction(_ safeName: String, attributes: [String: Attribute] = [:]) { addEvent(.action, name: safeName, attributes: attributes) }
    /// Raw NSError description, failure reason and stack are deliberately excluded.
    public func captureError(_ error: Error) { addEvent(.error, name: "handled_error") }
    public func addEvent(_ kind: EventKind, name: String, attributes: [String: Attribute] = [:]) {
        enqueue(kind, name: name, attributes: attributes, trusted: false)
    }
    func internalEvent(_ kind: EventKind, name: String, attributes: [String: Attribute] = [:], trace: String? = nil, span: String? = nil) {
        enqueue(kind, name: name, attributes: attributes, trusted: true, trace: trace, span: span)
    }
    private func enqueue(_ kind: EventKind, name: String, attributes: [String: Attribute], trusted: Bool, trace: String? = nil, span: String? = nil) {
        guard consent, captureGate.enabled(for: generation) else { return }
        let now = ProcessInfo.processInfo.systemUptime
        if now - origin > 604800 { reset() }
        let safeName = clean(name); guard !safeName.isEmpty else { return }
        var safe: [String: Attribute] = [:]
        for key in attributes.keys.sorted() where safe.count < 32 {
            guard (trusted || options.allowedAttributes.contains(key)), !sensitive(key), !key.isEmpty, key.utf8.count <= 64,
                  key.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || [45,46,95].contains($0) }), let value = attributes[key] else { continue }
            switch value { case .string(let v): safe[key] = .string(clean(v, limit: 256)); case .number(let v): if v.isFinite { safe[key] = value }; case .boolean: safe[key] = value }
        }
        let event = Event(id: randomID(), kind: kind, wall_time_ms: UInt64(Date().timeIntervalSince1970 * 1000), monotonic_ms: UInt64(max(0, now - origin) * 1000), name: safeName, attributes: safe, trace_id: trace, span_id: span)
        guard let bytes = try? JSONEncoder().encode(event).count, bytes + 512 <= options.maxBatchBytes,
              queue.count < options.maxQueueItems, stats.queuedBytes + bytes <= options.maxQueueBytes else { stats.dropped += 1; return }
        queue.append(Entry(event: event, bytes: bytes, at: now)); stats.queuedItems += 1; stats.queuedBytes += bytes; persist(); schedule()
    }
    private func schedule() {
        guard timer == nil, !pausedAfterFailure, consent, captureGate.enabled(for: generation), !queue.isEmpty, options.flushInterval > 0 else { return }
        let delay = options.flushInterval, version = generation
        timer = Task { [weak self] in
            do { try await Task.sleep(nanoseconds: UInt64(delay * 1e9)) } catch { return }
            await self?.scheduledFlush(version)
        }
    }
    private func scheduledFlush(_ version: Int) async { guard generation == version else { return }; timer = nil; await flush() }
    public func flush() async {
        guard consent else { return }
        if let delivery { await delivery.value; return }
        timer?.cancel(); timer = nil
        pausedAfterFailure = false
        let version = generation
        let task = Task { await self.drain(version) }; delivery = task
        captureGate.registerCancellation(generation: version) { task.cancel() }
        await task.value
        captureGate.clearCancellation(generation: version)
        if generation == version {
            delivery = nil
            if captureGate.enabled(for: version) { await checkpointPersistence(); if generation == version { schedule() } }
        }
    }
    private func live(_ version: Int) -> Bool { consent && version == generation && captureGate.enabled(for: version) && !Task.isCancelled }
    private func request(path: String, body: Data, version: Int, bootstrap: Bool = false) async throws -> (Data, HTTPURLResponse) {
        var request = URLRequest(url: options.endpoint.appendingPathComponent(path))
        request.httpMethod = "POST"; request.httpBody = body; request.timeoutInterval = options.requestTimeout
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(options.projectKey, forHTTPHeaderField: "X-Artemis-Project-Key")
        request.setValue("Bearer \(capability)", forHTTPHeaderField: "Authorization")
        if bootstrap { request.setValue(bootstrapID, forHTTPHeaderField: "X-Artemis-Session-Id") }
        for attempt in 0...options.maxRetries {
            guard live(version) else { throw CancellationError() }
            do {
                let response = try await transport.send(request)
                guard live(version) else { throw CancellationError() }
                if response.1.statusCode < 500 && response.1.statusCode != 429 { return response }
                if attempt == options.maxRetries { return response }
                let retry = response.1.value(forHTTPHeaderField: "Retry-After").flatMap(Double.init) ?? 0
                try await pause(max(retry, options.retryDelay * pow(2, Double(attempt))))
            } catch {
                guard live(version), attempt < options.maxRetries else { throw error }
                try await pause(options.retryDelay * pow(2, Double(attempt)))
            }
            stats.retries += 1
        }
        throw URLError(.cannotConnectToHost)
    }
    private func pause(_ delay: Double) async throws { try await Task.sleep(nanoseconds: UInt64(min(30, max(0, delay)) * Double.random(in: 1...1.2) * 1e9)) }
    private struct TerminalStatus: Error {}
    private func reject(_ status: Int) throws {
        if (400...499).contains(status), status != 429 { throw TerminalStatus() }
    }
    private func drain(_ version: Int) async {
        do {
            while live(version), !queue.isEmpty {
                if let session, session.expires_at_ms <= UInt64(Date().timeIntervalSince1970 * 1000) { reset(); return }
                if session == nil {
                    // Persist the bootstrap identity/capability before a potentially ambiguous commit.
                    await checkpointPersistence()
                    guard live(version) else { return }
                    let body = try JSONSerialization.data(withJSONObject: ["schema_version": 1, "platform": options.platform.rawValue, "application": options.application, "release": options.release, "build_id": options.buildID, "consent": ["rum": true, "replay": false]])
                    let (data, response) = try await request(path: "v1/rum/sessions", body: body, version: version, bootstrap: true)
                    guard live(version) else { return }
                    guard response.statusCode == 201 else { try reject(response.statusCode); throw URLError(.badServerResponse) }
                    let value = try JSONDecoder().decode(Bootstrap.self, from: data)
                    guard value.session_id == bootstrapID, value.ingest_token == capability, value.expires_at_ms > UInt64(Date().timeIntervalSince1970 * 1000) else { throw URLError(.badServerResponse) }
                    session = value; persist()
                }
                let now = ProcessInfo.processInfo.systemUptime
                if pending != nil, let first = queue.first, now - first.at > options.maxEventAge { reset(); return }
                while pending == nil, let first = queue.first, now - first.at > options.maxEventAge { queue.removeFirst(); stats.dropped += 1 }
                sync(); guard !queue.isEmpty else { return }
                var selected: [Event] = []; var size = 512
                for entry in queue.prefix(options.maxBatchItems) {
                    if size + entry.bytes > options.maxBatchBytes { break }; selected.append(entry.event); size += entry.bytes
                }
                if pending == nil {
                    let batch = Batch(stream_id: stream, batch_id: randomID(), first_sequence: sequence, events: selected)
                    pending = Pending(body: try JSONEncoder().encode(batch), id: batch.batch_id, first: sequence, count: selected.count)
                    await checkpointPersistence()
                    guard live(version) else { return }
                }
                guard let batch = pending else { return }
                let (data, response) = try await request(path: "v1/rum/sessions/\(bootstrapID)/events", body: batch.body, version: version)
                guard live(version) else { return }
                guard response.statusCode == 200 else { try reject(response.statusCode); throw URLError(.badServerResponse) }
                let receipt = try JSONDecoder().decode(Receipt.self, from: data)
                guard receipt.batch_id == batch.id, receipt.first_sequence == sequence, receipt.last_sequence == sequence + UInt64(batch.count) - 1 else { throw URLError(.badServerResponse) }
                queue.removeFirst(batch.count); sequence += UInt64(batch.count); stats.sent += batch.count; pending = nil; sync(); persist()
            }
        } catch {
            // Retain immutable ambiguous delivery for an explicit reconnect flush; no timer retry storm.
            if live(version) {
                stats.failures += 1
                if error is TerminalStatus { reset(); await persistence?.barrier() }
                else { pausedAfterFailure = true; await checkpointPersistence() }
            }
        }
    }
    private func persist() {
        guard consent, captureGate.enabled(for: generation), persistence != nil, persistenceTimer == nil else { return }
        let version = generation
        persistenceTimer = Task { [weak self] in
            do { try await Task.sleep(nanoseconds: 100_000_000) } catch { return }
            await self?.submitScheduledPersistence(version)
        }
    }
    private func submitScheduledPersistence(_ version: Int) {
        guard consent, generation == version else { return }
        persistenceTimer = nil; _ = submitPersistence()
    }
    private func submitPersistence() -> UInt64? {
        guard consent, captureGate.enabled(for: generation), let persistence else { return nil }
        let spool = Spool(application: options.application, release: options.release, build: options.buildID, platform: options.platform,
            endpoint: options.endpoint.absoluteString, projectKey: options.projectKey, allowedAttributes: options.allowedAttributes,
            queue: queue, stream: stream, bootstrapID: bootstrapID, capability: capability, sequence: sequence,
            session: session, pending: pending, origin: origin, saved: Date().timeIntervalSince1970)
        return persistence.submit(generation: generation) {
            spool.queue.isEmpty ? nil : try JSONEncoder().encode(spool)
        }
    }
    /// Await a durable-at-the-file-API checkpoint; used on app background and before suspending the process.
    /// Does not promise fsync or storage replication. Captures remain nonblocking while this awaits I/O.
    public func checkpointPersistence() async {
        persistenceTimer?.cancel(); persistenceTimer = nil
        if let revision = submitPersistence() { await persistence?.wait(until: revision) }
    }
    func persistenceStats() -> PersistenceWorker.Stats? { persistence?.snapshotStats() }
    private struct RestoredBatch: Decodable {
        let schema_version: Int, epoch: Int
        let stream_id: String, batch_id: String
        let first_sequence: UInt64
        let events: [Event]
    }
    private static func validHex(_ text: String, count: Int) -> Bool {
        text.utf8.count == count && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) } && text.contains(where: { $0 != "0" })
    }
    private static func readSpool(options: RUMOptions) -> Spool? {
        guard let url = options.persistenceURL else { return nil }
        func removeSpool() { try? FileManager.default.removeItem(at: url) }
        do {
            let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
            guard let size = attributes[.size] as? NSNumber, size.intValue <= options.maxQueueBytes * 3 + 4096 else { removeSpool(); return nil }
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            let data = try handle.read(upToCount: options.maxQueueBytes * 3 + 4097) ?? Data()
            guard data.count <= options.maxQueueBytes * 3 + 4096 else { removeSpool(); return nil }
            let value = try JSONDecoder().decode(Spool.self, from: data)
            let age = Date().timeIntervalSince1970 - value.saved
            guard age.isFinite, age >= 0, age <= options.maxEventAge, value.application == options.application,
                value.release == options.release, value.build == options.buildID, value.endpoint == options.endpoint.absoluteString,
                value.projectKey == options.projectKey, value.platform == options.platform, value.allowedAttributes == options.allowedAttributes,
                value.queue.count <= options.maxQueueItems, value.origin.isFinite, value.origin >= 0,
                value.origin <= ProcessInfo.processInfo.systemUptime, validHex(value.stream, count: 32),
                validHex(value.bootstrapID, count: 32), validHex(value.capability, count: 64),
                value.sequence <= UInt64.max - UInt64(options.maxQueueItems) else { removeSpool(); return nil }
            var total = 0
            var ids = Set<String>()
            let trustedKeys: Set<String> = ["duration_ms", "provenance", "status_code", "samples", "delayed_callbacks", "max_interval_ms"]
            for entry in value.queue {
                let event = entry.event
                guard entry.at.isFinite, entry.at >= value.origin, entry.at <= ProcessInfo.processInfo.systemUptime,
                    ProcessInfo.processInfo.systemUptime - entry.at <= options.maxEventAge,
                    validHex(event.id, count: 32), ids.insert(event.id).inserted,
                    event.wall_time_ms <= 253402300799000, event.monotonic_ms <= 604800000,
                    !event.name.isEmpty, clean(event.name) == event.name, event.attributes.count <= 32,
                    event.trace_id.map({ validHex($0, count: 32) }) ?? true,
                    event.span_id.map({ validHex($0, count: 16) && event.trace_id != nil }) ?? true else { removeSpool(); return nil }
                for (key, attribute) in event.attributes {
                    guard !sensitive(key), !key.isEmpty, key.utf8.count <= 64,
                        key.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || [45,46,95].contains($0) }),
                        options.allowedAttributes.contains(key) || trustedKeys.contains(key) else { removeSpool(); return nil }
                    if !options.allowedAttributes.contains(key) {
                        if key == "provenance" {
                            guard case .string(let provenance) = attribute,
                                ["URLSession_adapter", "UIApplication_notification", "CADisplayLink_callback_interval", "application_launch_boundary"].contains(provenance) else { removeSpool(); return nil }
                        } else {
                            guard case .number = attribute, event.kind == .network || event.kind == .vital else { removeSpool(); return nil }
                        }
                    }
                    switch attribute {
                    case .number(let number): guard number.isFinite else { removeSpool(); return nil }
                    case .string(let text): guard clean(text, limit: 256) == text else { removeSpool(); return nil }
                    case .boolean: break
                    }
                }
                let actualBytes = try JSONEncoder().encode(event).count
                guard actualBytes == entry.bytes, actualBytes + 512 <= options.maxBatchBytes,
                    total <= options.maxQueueBytes - actualBytes else { removeSpool(); return nil }
                total += actualBytes
            }
            if let session = value.session {
                guard session.session_id == value.bootstrapID, session.ingest_token == value.capability,
                    session.expires_at_ms > UInt64(Date().timeIntervalSince1970 * 1000), session.expires_at_ms <= 253402300799000 else { removeSpool(); return nil }
            }
            if let pending = value.pending {
                guard value.session != nil, pending.count > 0, pending.count <= options.maxBatchItems, pending.count <= value.queue.count,
                    pending.first == value.sequence, validHex(pending.id, count: 32), pending.body.count <= options.maxBatchBytes else { removeSpool(); return nil }
                let expected = Batch(stream_id: value.stream, batch_id: pending.id, first_sequence: value.sequence, events: value.queue.prefix(pending.count).map(\.event))
                let decoded = try JSONDecoder().decode(RestoredBatch.self, from: pending.body)
                guard decoded.schema_version == 1, decoded.epoch == 0,
                    let actualObject = try JSONSerialization.jsonObject(with: pending.body) as? NSDictionary,
                    let expectedObject = try JSONSerialization.jsonObject(with: JSONEncoder().encode(expected)) as? NSDictionary,
                    actualObject == expectedObject else { removeSpool(); return nil }
            }
            return value
        } catch { removeSpool(); return nil }
    }
    /// Supply the monotonic timestamp captured by the host at its chosen launch boundary.
    public func recordStartup(since uptime: TimeInterval) {
        let duration = ProcessInfo.processInfo.systemUptime - uptime
        guard duration.isFinite, (0...600).contains(duration) else { return }
        internalEvent(.vital, name: "startup", attributes: ["duration_ms": .number(duration * 1000), "provenance": .string("application_launch_boundary")])
    }
    func deliverDiagnostics(_ lease: RUMCaptureLease, action: @Sendable () -> Void) { if accepts(lease) { action() } }
    func networkContext(host: String?, lease: RUMCaptureLease?) -> (Bool, Int, Bool) { (lease.map(accepts) ?? false, generation, host.map { options.traceHosts.contains($0.lowercased()) } ?? false) }
    func networkCompleted(lease: RUMCaptureLease?, generation version: Int, duration: Double, status: Int?, trace: String?, span: String?) {
        guard let lease, accepts(lease), live(version) else { return }
        var attributes: [String: Attribute] = ["duration_ms": .number(duration), "provenance": .string("URLSession_adapter")]
        if let status { attributes["status_code"] = .number(Double(status)) }
        internalEvent(.network, name: "http_request", attributes: attributes, trace: trace, span: span)
    }
}

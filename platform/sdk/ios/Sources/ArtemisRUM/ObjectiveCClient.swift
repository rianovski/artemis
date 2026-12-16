#if canImport(ObjectiveC)
import Foundation
import CoreFoundation

@objc(ARTMEventKind) public enum ObjectiveCEventKind: Int {
    case view, action, error, network, vital, lifecycle, custom
    var native: EventKind? {
        let kinds: [EventKind] = [.view, .action, .error, .network, .vital, .lifecycle, .custom]
        return kinds.indices.contains(rawValue) ? kinds[rawValue] : nil
    }
}

/// Objective-C facade over the same actor core. Await grant completion before producing events.
/// Accepted controls finish FIFO on the main queue; producer admission and privacy fences are synchronous.
@objc(ARTMClient) public final class ObjectiveCClient: NSObject, @unchecked Sendable {
    public typealias Completion = @Sendable (NSError?) -> Void
    private enum Command: Sendable {
        case consent(Int, RUMBridgeFence, Bool, Completion), reset(Int, RUMBridgeFence, Completion), flush(Int, Completion)
        case stats(@Sendable (NSDictionary?, NSError?) -> Void)
        case event(Int, RUMCaptureLease, EventKind, String, [String: Attribute])
    }
    private let core: RUMClient
    private let allowed: Set<String>
    private let lock = NSLock()
    private var commands: [Command] = []
    private var emergencyRevoke: Command?
    private var running = false, enabled = false
    private var epoch = 0
    private var dropped = 0
    private let commandLimit = 128
    @objc(initWithEndpoint:projectKey:application:release:buildID:allowedAttributes:error:)
    public init(endpoint: URL, projectKey: String, application: String, release: String, buildID: String, allowedAttributes: [String]) throws {
        var options = RUMOptions(endpoint: endpoint, projectKey: projectKey, application: application, release: release, buildID: buildID)
        options.allowedAttributes = Set(allowedAttributes)
        core = try RUMClient(options: options); allowed = options.allowedAttributes
        super.init()
    }
    init(options: RUMOptions, transport: any RUMTransport) throws {
        core = try RUMClient(options: options, transport: transport); allowed = options.allowedAttributes; super.init()
    }
    private static func error(_ code: Int) -> NSError { NSError(domain: "ArtemisRUMBridge", code: code, userInfo: nil) }
    private static func complete(_ callback: @escaping Completion, error: NSError? = nil) {
        DispatchQueue.main.async { callback(error) }
    }
    private func appendLocked(_ command: Command) -> Bool {
        guard commands.count < commandLimit, emergencyRevoke == nil else { return false }
        commands.append(command)
        if !running { running = true; Task { await self.drain() } }
        return true
    }
    private func purgeProducersLocked() {
        let before = commands.count
        commands.removeAll { if case .event = $0 { return true }; return false }
        dropped += before - commands.count
    }
    /// YES means accepted. Errors: 1 saturated control queue, 2 superseded consent/account generation.
    @objc(setRUMConsent:completion:) @discardableResult
    public func setRUMConsent(_ rum: Bool, completion: @escaping Completion) -> Bool {
        lock.lock(); epoch += 1; enabled = false
        let fence = core.beginBridgeTransition()
        purgeProducersLocked()
        let command = Command.consent(epoch, fence, rum, completion)
        var accepted = appendLocked(command)
        // One reserved denial slot guarantees purge even when normal controls are saturated.
        if !accepted && !rum && emergencyRevoke == nil { emergencyRevoke = command; accepted = true }
        lock.unlock()
        if !accepted { Self.complete(completion, error: Self.error(1)) }
        return accepted
    }
    @objc(resetAccountWithCompletion:) @discardableResult
    public func resetAccount(completion: @escaping Completion) -> Bool {
        lock.lock(); epoch += 1; enabled = false; let fence = core.beginBridgeTransition()
        purgeProducersLocked()
        let command = Command.reset(epoch, fence, completion)
        var accepted = appendLocked(command)
        if !accepted && emergencyRevoke == nil { emergencyRevoke = command; accepted = true }
        lock.unlock()
        if !accepted { Self.complete(completion, error: Self.error(1)) }
        return accepted
    }
    @objc(stopWithCompletion:) @discardableResult
    public func stop(completion: @escaping Completion) -> Bool { setRUMConsent(false, completion: completion) }
    @objc(flushWithCompletion:) @discardableResult
    public func flush(completion: @escaping Completion) -> Bool {
        lock.lock(); let accepted = appendLocked(.flush(epoch, completion)); lock.unlock()
        if !accepted { Self.complete(completion, error: Self.error(1)) }; return accepted
    }
    @objc(getStatsWithCompletion:) @discardableResult
    public func getStats(completion: @escaping @Sendable (NSDictionary?, NSError?) -> Void) -> Bool {
        lock.lock(); let accepted = appendLocked(.stats(completion)); lock.unlock()
        if !accepted { DispatchQueue.main.async { completion(nil, Self.error(1)) } }; return accepted
    }
    @objc(recordView:) public func recordView(_ safeRoute: String) { recordEvent(.view, name: safeRoute, attributes: [:]) }
    @objc(recordAction:attributes:) public func recordAction(_ safeName: String, attributes: [String: Any]) { recordEvent(.action, name: safeName, attributes: attributes) }
    @objc(recordHandledError:) public func recordHandledError(_ error: NSError) { recordEvent(.error, name: "handled_error", attributes: [:]) }
    @objc(recordEvent:name:attributes:)
    public func recordEvent(_ kind: ObjectiveCEventKind, name: String, attributes: [String: Any]) {
        let safeName = clean(name); guard !safeName.isEmpty, let eventKind = kind.native else { return }
        var safe: [String: Attribute] = [:]
        for (key, value) in attributes.prefix(64) where safe.count < 32 && allowed.contains(key) && !sensitive(key) {
            guard !key.isEmpty, key.utf8.count <= 64, key.utf8.allSatisfy({ (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) || [45, 46, 95].contains($0) }) else { continue }
            if let text = value as? String { safe[key] = .string(clean(text, limit: 256)) }
            else if let number = value as? NSNumber {
                if CFGetTypeID(number) == CFBooleanGetTypeID() { safe[key] = .boolean(number.boolValue) }
                else if number.doubleValue.isFinite { safe[key] = .number(number.doubleValue) }
            }
        }
        lock.lock(); defer { lock.unlock() }
        guard enabled, let lease = core.captureLease() else { return }
        if !appendLocked(.event(epoch, lease, eventKind, safeName, safe)) { dropped += 1 }
    }
    private func next() -> Command? {
        lock.lock(); defer { lock.unlock() }
        if !commands.isEmpty { return commands.removeFirst() }
        if let command = emergencyRevoke { emergencyRevoke = nil; return command }
        running = false; return nil
    }
    private func current(_ generation: Int) -> Bool { lock.lock(); defer { lock.unlock() }; return epoch == generation }
    private func finishTransition(_ generation: Int, enabled: Bool) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard epoch == generation else { return false }
        self.enabled = enabled && core.captureLease() != nil; return true
    }
    private func localDropped() -> Int { lock.lock(); defer { lock.unlock() }; return dropped }
    private func drain() async {
        while let command = next() {
            switch command {
            case let .consent(generation, fence, rum, callback):
                let applied = await core.applyBridgeConsent(rum, fence: fence)
                let completed = await core.completeBridgeTransition(fence)
                let active = applied && completed && finishTransition(generation, enabled: rum)
                Self.complete(callback, error: active ? nil : Self.error(2))
            case let .reset(generation, fence, callback):
                let applied = await core.applyBridgeAccountReset(fence: fence)
                let completed = await core.completeBridgeTransition(fence)
                let active = applied && completed && finishTransition(generation, enabled: true)
                Self.complete(callback, error: active ? nil : Self.error(2))
            case let .flush(generation, callback):
                if current(generation) { await core.flush() }
                Self.complete(callback, error: current(generation) ? nil : Self.error(2))
            case let .event(generation, lease, kind, name, attributes):
                if current(generation) { await core.addEvent(kind, name: name, attributes: attributes, lease: lease) }
            case let .stats(callback):
                let stats = await core.getStats()
                let values = ["queuedItems": stats.queuedItems, "queuedBytes": stats.queuedBytes, "dropped": stats.dropped + localDropped(), "sent": stats.sent, "retries": stats.retries, "failures": stats.failures]
                DispatchQueue.main.async { callback(values as NSDictionary, nil) }
            }
        }
    }
}
#endif

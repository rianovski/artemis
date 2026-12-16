import Foundation

/// Every event is an OTLP log record with `event.name` (the names the intake knows),
/// carrying the session and the global attributes. Records are batched for 5 s and
/// written to the disk queue as OTLP/JSON, the format the intake reads.
final class Telemetry {
    static let sdkVersion = "0.6.0"
    static let scope = "com.example.artemis.mobile"

    private let resource: [String: String]
    private let queue: DiskQueue
    private let session: Session
    private let work = DispatchQueue(label: "artemis.telemetry", qos: .utility)
    private var pending: [[String: Any]] = []
    private var timer: DispatchSourceTimer?

    private let globalsLock = NSLock()
    private var globals: [String: String] = [:]
    /// Told every change of the globals (the crash reporter keeps a copy for the
    /// crash line, which is sent on the next launch, when they are the new run's).
    var onGlobals: (([String: String]) -> Void)?

    init(resource: [String: String], queue: DiskQueue, session: Session) {
        self.resource = resource.filter { !$0.value.isEmpty }
        self.queue = queue
        self.session = session
        let t = DispatchSource.makeTimerSource(queue: work)
        t.schedule(deadline: .now() + 5, repeating: 5)
        t.setEventHandler { [weak self] in self?.writeLocked() }
        t.resume()
        timer = t
    }

    // MARK: Globals: user, the app's own attributes, network, place.

    func setGlobal(_ key: String, _ value: String?) {
        globalsLock.lock()
        if let v = value, !v.isEmpty { globals[key] = v } else { globals.removeValue(forKey: key) }
        let copy = globals
        globalsLock.unlock()
        onGlobals?(copy)
    }

    func removeGlobals(where match: (String) -> Bool) {
        globalsLock.lock()
        for k in globals.keys where match(k) { globals.removeValue(forKey: k) }
        let copy = globals
        globalsLock.unlock()
        onGlobals?(copy)
    }

    func globalCount(prefix: String) -> Int {
        globalsLock.lock(); defer { globalsLock.unlock() }
        return globals.keys.filter { $0.hasPrefix(prefix) }.count
    }

    func global(_ key: String) -> String? {
        globalsLock.lock(); defer { globalsLock.unlock() }
        return globals[key]
    }

    private func globalsCopy() -> [String: String] {
        globalsLock.lock(); defer { globalsLock.unlock() }
        return globals
    }

    // MARK: Events

    /// One event. Values may be String, Int, Double or Bool; nil and empty strings are
    /// left out. `sessionID` overrides the current session (a crash reported on the
    /// next launch belongs to the session that crashed), and `context` the globals
    /// (that run's user, place, attributes and flags).
    func event(_ name: String, _ attrs: [String: Any?] = [:], time: Date = Date(), sessionID: String? = nil, traceID: String? = nil, context: [String: String]? = nil) {
        let sid: String
        if let given = sessionID {
            sid = given
        } else {
            sid = session.touch()
            if !session.current.sampled { return }
        }
        var list: [[String: Any]] = [Telemetry.kv("event.name", name), Telemetry.kv("session.id", sid)]
        let given = Set(attrs.keys)
        for (k, v) in context ?? globalsCopy() where !v.isEmpty && !given.contains(k) { list.append(Telemetry.kv(k, v)) }
        for (k, v) in attrs { if let one = Telemetry.kvOrNil(k, v) { list.append(one) } }
        if let t = traceID, !t.isEmpty { list.append(Telemetry.kv("trace_id", t)) }
        let record: [String: Any] = [
            "timeUnixNano": String(UInt64(max(0, time.timeIntervalSince1970) * 1_000_000_000)),
            "eventName": name,
            "attributes": list,
        ]
        work.async { [weak self] in
            guard let self = self else { return }
            self.pending.append(record)
            if self.pending.count >= 512 { self.writeLocked() }
        }
    }

    /// Writes what is batched to disk now (backgrounding, crashes).
    func flush(sync: Bool = false) {
        if sync { work.sync { writeLocked() } } else { work.async { [weak self] in self?.writeLocked() } }
    }

    private func writeLocked() {
        if pending.isEmpty { return }
        let records = pending
        pending.removeAll()
        if let body = Telemetry.body(resource: resource, records: records) {
            queue.put(.logs, body)
        }
    }

    // MARK: OTLP/JSON

    static func body(resource: [String: String], records: [[String: Any]]) -> Data? {
        let res = resource.sorted { $0.key < $1.key }.map { kv($0.key, $0.value) }
        let payload: [String: Any] = [
            "resourceLogs": [[
                "resource": ["attributes": res],
                "scopeLogs": [["scope": ["name": scope, "version": sdkVersion], "logRecords": records]],
            ]],
        ]
        return try? JSONSerialization.data(withJSONObject: payload)
    }

    static func kv(_ key: String, _ value: String) -> [String: Any] {
        ["key": key, "value": ["stringValue": value]]
    }

    static func kvOrNil(_ key: String, _ value: Any?) -> [String: Any]? {
        guard let value = value else { return nil }
        switch value {
        case let s as String: return s.isEmpty ? nil : kv(key, s)
        case let b as Bool: return ["key": key, "value": ["boolValue": b]]
        case let i as Int: return ["key": key, "value": ["intValue": i]]
        case let i as Int64: return ["key": key, "value": ["intValue": i]]
        case let d as Double: return d.isFinite ? ["key": key, "value": ["doubleValue": d]] : nil
        case let f as Float: return f.isFinite ? ["key": key, "value": ["doubleValue": Double(f)]] : nil
        default: return kv(key, String(describing: value))
        }
    }
}

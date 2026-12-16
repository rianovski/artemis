import Foundation

/// One session per visit: a new one after 15 minutes without activity or 4 hours
/// in all, as on Android, so a tablet left on the counter all day is not one session.
final class Session {
    static let inactivity: TimeInterval = 15 * 60
    static let maxLength: TimeInterval = 4 * 60 * 60

    private let lock = NSLock()
    private var sampleRate: Double
    private var replayRate: Double
    private let clock: () -> Date
    var onNew: ((Session) -> Void)?

    private(set) var id = ""
    private(set) var startedAt = Date(timeIntervalSince1970: 0)
    private(set) var sampled = false
    private(set) var replaySampled = false
    private var lastActivity = Date(timeIntervalSince1970: 0)

    init(sampleRate: Double, replayRate: Double, clock: @escaping () -> Date = Date.init) {
        self.sampleRate = sampleRate
        self.replayRate = replayRate
        self.clock = clock
    }

    /// Called for every event; returns the session it belongs to.
    @discardableResult
    func touch() -> String {
        var renewed = false
        lock.lock()
        let now = clock()
        if id.isEmpty || now.timeIntervalSince(lastActivity) > Session.inactivity || now.timeIntervalSince(startedAt) > Session.maxLength {
            renewLocked(now)
            renewed = true
        }
        lastActivity = now
        let current = id
        lock.unlock()
        if renewed { onNew?(self) }
        return current
    }

    /// New rates (percent) for sessions that start from now on.
    func setRates(sample: Double, replay: Double) {
        lock.lock(); defer { lock.unlock() }
        sampleRate = sample
        replayRate = replay
    }

    var current: (id: String, sampled: Bool, replay: Bool) {
        lock.lock(); defer { lock.unlock() }
        return (id, sampled, replaySampled)
    }

    private func renewLocked(_ now: Date) {
        id = Session.newID()
        startedAt = now
        lastActivity = now
        sampled = Double.random(in: 0..<100) < sampleRate
        replaySampled = sampled && Double.random(in: 0..<100) < replayRate
    }

    static func newID() -> String {
        var g = SystemRandomNumberGenerator()
        return (0..<16).map { _ in String(format: "%02x", UInt8.random(in: 0...255, using: &g)) }.joined()
    }
}

import Foundation

/// One serial I/O lane, one active immutable snapshot and one replaceable latest snapshot.
/// Encoding closures run only on the lane, never on the capture actor.
final class PersistenceWorker: @unchecked Sendable {
    struct Stats: Sendable { var submitted = 0, encoded = 0, writes = 0, failures = 0, maximumSnapshots = 0 }
    private struct Work { let generation: Int; let revision: UInt64; let encode: @Sendable () throws -> Data? }
    private let io = DispatchQueue(label: "artemis.rum.persistence", qos: .utility)
    private let lock = NSLock()
    private let url: URL
    private let byteLimit: Int
    private let beforeWrite: (@Sendable () -> Void)?
    private var generation = 0
    private var revision: UInt64 = 0, completed: UInt64 = 0
    private var latest: Work?
    private var running = false, active = false
    private var waiters: [(UInt64, CheckedContinuation<Void, Never>)] = []
    private var stats = Stats()
    init(url: URL, byteLimit: Int, beforeWrite: (@Sendable () -> Void)? = nil) {
        self.url = url; self.byteLimit = byteLimit; self.beforeWrite = beforeWrite
    }
    func fence(_ generation: Int, purge: Bool) {
        lock.lock()
        self.generation = generation; latest = nil
        let retired = revision
        if purge {
            // Queue insertion under the same lock orders purge ahead of all new-generation jobs.
            io.async { [self] in
                do { if FileManager.default.fileExists(atPath: url.path) { try FileManager.default.removeItem(at: url) } }
                catch { recordFailure() }
                finish(revision: retired)
            }
        }
        lock.unlock()
    }
    @discardableResult func submit(generation: Int, encode: @escaping @Sendable () throws -> Data?) -> UInt64 {
        lock.lock(); defer { lock.unlock() }
        guard generation == self.generation else { return revision }
        revision += 1; stats.submitted += 1
        latest = Work(generation: generation, revision: revision, encode: encode)
        stats.maximumSnapshots = max(stats.maximumSnapshots, (active ? 1 : 0) + 1)
        if !running { running = true; io.async { self.run() } }
        return revision
    }
    func wait(until target: UInt64) async {
        await withCheckedContinuation { continuation in
            lock.lock()
            if completed >= target { lock.unlock(); continuation.resume() }
            else { waiters.append((target, continuation)); lock.unlock() }
        }
    }
    func barrier() async { await withCheckedContinuation { continuation in io.async { continuation.resume() } } }
    func read<T: Sendable>(_ operation: @escaping @Sendable () -> T) async -> T {
        await withCheckedContinuation { continuation in io.async { continuation.resume(returning: operation()) } }
    }
    func snapshotStats() -> Stats { lock.lock(); defer { lock.unlock() }; return stats }
    private func recordFailure() { lock.lock(); stats.failures += 1; lock.unlock() }
    private func finish(revision: UInt64) {
        lock.lock(); completed = max(completed, revision)
        let ready = waiters.filter { $0.0 <= completed }; waiters.removeAll { $0.0 <= completed }
        lock.unlock(); ready.forEach { $0.1.resume() }
    }
    private func run() {
        lock.lock()
        guard let work = latest else { running = false; lock.unlock(); return }
        latest = nil; active = true
        lock.unlock()
        do {
            let data = try work.encode()
            lock.lock(); stats.encoded += 1; let valid = generation == work.generation; lock.unlock()
            if valid {
                beforeWrite?()
                // A concurrent fence may happen here. Its serial purge barrier still runs after this write.
                if let data {
                    guard data.count <= byteLimit else { throw RUMConfigurationError.invalidConfiguration }
                    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
                    var writeOptions: Data.WritingOptions = [.atomic]
                    #if os(iOS)
                    writeOptions.insert(.completeFileProtectionUntilFirstUserAuthentication)
                    #endif
                    try data.write(to: url, options: writeOptions)
                    try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
                    var excluded = url; var values = URLResourceValues(); values.isExcludedFromBackup = true; try excluded.setResourceValues(values)
                } else if FileManager.default.fileExists(atPath: url.path) { try FileManager.default.removeItem(at: url) }
                lock.lock(); stats.writes += 1; lock.unlock()
            }
        } catch { recordFailure() }
        finish(revision: work.revision)
        lock.lock(); active = false
        if latest != nil { io.async { self.run() } } else { running = false }
        lock.unlock()
    }
}

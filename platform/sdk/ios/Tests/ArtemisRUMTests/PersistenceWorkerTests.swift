import XCTest
@testable import ArtemisRUM

private final class WriteGate: @unchecked Sendable {
    private let lock = NSLock()
    private var first = true
    private let started = DispatchSemaphore(value: 0), released = DispatchSemaphore(value: 0)
    func beforeWrite() {
        lock.lock(); let block = first; first = false; lock.unlock()
        if block { started.signal(); _ = released.wait(timeout: .now() + 10) }
    }
    func waitUntilStarted() async -> Bool {
        await withCheckedContinuation { continuation in
            DispatchQueue.global().async { continuation.resume(returning: self.started.wait(timeout: .now() + 5) == .success) }
        }
    }
    func release() { released.signal() }
}
final class PersistenceWorkerTests: XCTestCase {
    private func options(_ url: URL) -> RUMOptions {
        var options = RUMOptions(endpoint: URL(string: "https://rum.example")!, projectKey: String(repeating: "k", count: 32), application: "app", release: "1", buildID: "build")
        options.flushInterval = 0; options.persistenceURL = url
        return options
    }
    func testSlowWriteCannotRecreateRevokedSpoolOrMixRegrant() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let gate = WriteGate(); var options = options(directory.appendingPathComponent("spool.json"))
        options.persistenceBeforeWrite = { gate.beforeWrite() }
        let client = try RUMClient(options: options, transport: MockTransport())
        await client.setConsent(rum: true); await client.addAction("old_account")
        let checkpoint = Task { await client.checkpointPersistence() }
        let started = await gate.waitUntilStarted(); XCTAssertTrue(started)
        let revoke = Task { await client.setConsent(rum: false) }
        for _ in 0..<1000 { if await client.getStats().queuedItems == 0 { break }; await Task.yield() }
        // Regrant waits behind the in-flight old write and its queued purge barrier.
        let regrant = Task { await client.setConsent(rum: true) }
        gate.release(); await revoke.value; await regrant.value; await checkpoint.value
        XCTAssertFalse(FileManager.default.fileExists(atPath: options.persistenceURL!.path))
        await client.addAction("new_account"); await client.checkpointPersistence()
        let contents = try String(contentsOf: options.persistenceURL!)
        XCTAssertFalse(contents.contains("old_account")); XCTAssertTrue(contents.contains("new_account"))
        let workerStats = await client.persistenceStats(); XCTAssertLessThanOrEqual(workerStats!.maximumSnapshots, 2)
        await client.stop(); XCTAssertFalse(FileManager.default.fileExists(atPath: options.persistenceURL!.path))
    }
    func testWorkerKeepsOnlyActiveAndLatestSnapshot() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("spool.json"), gate = WriteGate()
        let worker = PersistenceWorker(url: url, byteLimit: 1024, beforeWrite: { gate.beforeWrite() })
        worker.fence(1, purge: false)
        worker.submit(generation: 1) { Data("first".utf8) }
        let started = await gate.waitUntilStarted(); XCTAssertTrue(started)
        var revision: UInt64 = 0
        for number in 0..<1000 { revision = worker.submit(generation: 1) { Data("latest-\(number)".utf8) } }
        let blocked = worker.snapshotStats(); XCTAssertEqual(blocked.maximumSnapshots, 2); XCTAssertEqual(blocked.encoded, 1)
        gate.release(); await worker.wait(until: revision)
        XCTAssertEqual(try String(contentsOf: url), "latest-999")
        let completed = worker.snapshotStats(); XCTAssertEqual(completed.encoded, 2); XCTAssertEqual(completed.writes, 2)
    }
    func testCaptureCostAndDebounceWithGrowingQueue() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let gate = WriteGate(); var options = options(directory.appendingPathComponent("spool.json"))
        options.maxQueueItems = 4096; options.maxQueueBytes = 4 * 1024 * 1024
        options.persistenceBeforeWrite = { gate.beforeWrite() }
        let client = try RUMClient(options: options, transport: MockTransport())
        await client.setConsent(rum: true); await client.addAction("initial")
        let checkpoint = Task { await client.checkpointPersistence() }
        let started = await gate.waitUntilStarted(); XCTAssertTrue(started)
        var measurements: [Double] = []
        for _ in 0..<4 {
            let start = ProcessInfo.processInfo.systemUptime
            for _ in 0..<1000 { await client.addAction("bounded_event") }
            measurements.append((ProcessInfo.processInfo.systemUptime - start) * 1000)
        }
        // Capture reaches the cap while the worker is blocked; no capture awaits disk or whole-spool encoding.
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 4001)
        let workerStats = await client.persistenceStats(); XCTAssertLessThanOrEqual(workerStats!.maximumSnapshots, 2)
        print("Artemis capture: 1000 events at queue sizes 1/1001/2001/3001, milliseconds: \(measurements)")
        gate.release(); await checkpoint.value; await client.checkpointPersistence()
        let final = await client.persistenceStats(); XCTAssertLessThan(final!.encoded, 20)
        await client.stop()
    }
}

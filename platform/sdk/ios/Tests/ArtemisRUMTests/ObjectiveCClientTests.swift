#if canImport(ObjectiveC)
import XCTest
@testable import ArtemisRUM

private final class OrderedCallbacks: @unchecked Sendable {
    private let lock = NSLock()
    private var entries: [String] = []
    func append(_ name: String) { lock.lock(); entries.append(name); lock.unlock() }
    var values: [String] { lock.lock(); defer { lock.unlock() }; return entries }
}
final class ObjectiveCClientTests: XCTestCase {
    private func options() -> RUMOptions {
        var o = RUMOptions(endpoint: URL(string: "https://rum.example")!, projectKey: String(repeating: "k", count: 32), application: "objc", release: "1", buildID: "fixture")
        o.flushInterval = 0; o.allowedAttributes = ["safe", "password"]; return o
    }
    private func grant(_ client: ObjectiveCClient, _ enabled: Bool) async -> NSError? {
        await withCheckedContinuation { continuation in client.setRUMConsent(enabled) { continuation.resume(returning: $0) } }
    }
    private func flush(_ client: ObjectiveCClient) async -> NSError? {
        await withCheckedContinuation { continuation in client.flush { continuation.resume(returning: $0) } }
    }
    private func stats(_ client: ObjectiveCClient) async -> [String: Int] {
        await withCheckedContinuation { continuation in client.getStats { value, error in continuation.resume(returning: value as? [String: Int] ?? [:]) } }
    }
    func testOrderedConsentCompletionAndPrequeueMasking() async throws {
        let transport = MockTransport(), log = OrderedCallbacks()
        let client = try ObjectiveCClient(options: options(), transport: transport)
        client.recordView("before_grant")
        let finished = expectation(description: "ordered controls"); finished.expectedFulfillmentCount = 3
        XCTAssertTrue(client.setRUMConsent(true) { _ in XCTAssertTrue(Thread.isMainThread); log.append("grant1"); finished.fulfill() })
        XCTAssertTrue(client.setRUMConsent(false) { _ in XCTAssertTrue(Thread.isMainThread); log.append("revoke"); finished.fulfill() })
        XCTAssertTrue(client.setRUMConsent(true) { error in XCTAssertNil(error); log.append("grant2"); finished.fulfill() })
        await fulfillment(of: [finished], timeout: 3)
        XCTAssertEqual(log.values, ["grant1", "revoke", "grant2"])
        client.recordView("/safe/:id?PRIVATE_SENTINEL")
        client.recordAction("tap", attributes: ["safe": "ok?PRIVATE_SENTINEL", "password": "PRIVATE_SENTINEL"])
        client.recordHandledError(NSError(domain: "PRIVATE_SENTINEL", code: 1, userInfo: [NSLocalizedDescriptionKey: "PRIVATE_SENTINEL"]))
        let error = await flush(client); XCTAssertNil(error)
        let current = await stats(client); XCTAssertEqual(current["sent"], 3)
        let requests = await transport.snapshot()
        XCTAssertFalse(requests.contains { String(decoding: $0.httpBody ?? Data(), as: UTF8.self).contains("PRIVATE_SENTINEL") })
        let stopped = await grant(client, false); XCTAssertNil(stopped)
    }
    func testRevokeFencesQueuedProducersAndInterruptsFlushBeforeRegrant() async throws {
        let transport = MockTransport(); await transport.configure(hold: true)
        let client = try ObjectiveCClient(options: options(), transport: transport)
        let granted = await grant(client, true); XCTAssertNil(granted)
        client.recordAction("old_account", attributes: [:])
        let flushed = expectation(description: "old flush cancelled")
        client.flush { error in XCTAssertEqual(error?.code, 2); flushed.fulfill() }
        for _ in 0..<1000 { if await transport.snapshot().count > 0 { break }; await Task.yield() }
        for _ in 0..<150 { client.recordAction("queued_old_account", attributes: [:]) }
        let revoked = expectation(description: "revoked"), regranted = expectation(description: "regranted")
        XCTAssertTrue(client.setRUMConsent(false) { _ in revoked.fulfill() })
        client.recordView("must_not_cross_revoke")
        XCTAssertTrue(client.setRUMConsent(true) { error in XCTAssertNil(error); regranted.fulfill() })
        client.recordAction("before_regrant_completion", attributes: [:])
        await transport.release()
        await fulfillment(of: [flushed, revoked, regranted], timeout: 3)
        await transport.configure()
        client.recordAction("fresh_account", attributes: [:]); let error = await flush(client); XCTAssertNil(error)
        let requests = await transport.snapshot()
        let eventBodies = requests.filter { $0.url!.path.hasSuffix("/events") }.compactMap(\.httpBody)
        XCTAssertEqual(eventBodies.count, 1)
        XCTAssertTrue(String(decoding: eventBodies[0], as: UTF8.self).contains("fresh_account"))
        XCTAssertFalse(String(decoding: eventBodies[0], as: UTF8.self).contains("old_account"))
        let current = await stats(client); XCTAssertEqual(current["sent"], 1); XCTAssertGreaterThan(current["dropped"] ?? 0, 0)
    }
}
#endif

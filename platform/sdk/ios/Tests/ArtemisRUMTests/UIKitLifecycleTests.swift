#if canImport(UIKit)
import UIKit
import XCTest
@testable import ArtemisRUM

private final class DeferredCallbacks: @unchecked Sendable {
    private let lock = NSLock()
    private var operations: [@Sendable () async -> Void] = []
    func append(_ operation: @escaping @Sendable () async -> Void) { lock.lock(); operations.append(operation); lock.unlock() }
    private func take() -> [@Sendable () async -> Void] { lock.lock(); defer { lock.unlock() }; let pending = operations; operations = []; return pending }
    func deliver() async { for operation in take() { await operation() } }
}
final class UIKitLifecycleTests: XCTestCase {
    @MainActor func testDelayedBackgroundNotificationCannotFlushRegrantedSession() async throws {
        var options = RUMOptions(endpoint: URL(string: "https://rum.example")!, projectKey: String(repeating: "k", count: 32), application: "fixture", release: "1", buildID: "test")
        options.flushInterval = 0
        let transport = MockTransport(); let client = try RUMClient(options: options, transport: transport)
        let center = NotificationCenter(), deferred = DeferredCallbacks()
        let observer = UIKitLifecycleObserver(client: client, center: center, dispatch: { deferred.append($0) })
        await client.setConsent(rum: true)
        center.post(name: UIApplication.didEnterBackgroundNotification, object: nil)
        await client.setConsent(rum: false); await client.setConsent(rum: true)
        await client.addAction("new_account_pending")
        await deferred.deliver()
        let requests = await transport.snapshot(); XCTAssertTrue(requests.isEmpty)
        let before = await client.getStats(); XCTAssertEqual(before.queuedItems, 1)
        center.post(name: UIApplication.didBecomeActiveNotification, object: nil)
        await deferred.deliver()
        let after = await client.getStats(); XCTAssertEqual(after.queuedItems, 2)
        withExtendedLifetime(observer) {}
    }
    @MainActor func testLifecycleNotificationsRespectConsent() async throws {
        var options = RUMOptions(endpoint: URL(string: "https://rum.example")!, projectKey: String(repeating: "k", count: 32), application: "fixture", release: "1", buildID: "test")
        options.flushInterval = 0
        let transport = MockTransport(); let client = try RUMClient(options: options, transport: transport)
        let center = NotificationCenter(); let observer = UIKitLifecycleObserver(client: client, center: center)
        await client.setConsent(rum: true)
        center.post(name: UIApplication.didBecomeActiveNotification, object: nil)
        for _ in 0..<100 { if await client.getStats().queuedItems > 0 { break }; await Task.yield() }
        await client.flush()
        let stats = await client.getStats(); XCTAssertEqual(stats.sent, 1)
        await client.setConsent(rum: false)
        center.post(name: UIApplication.didBecomeActiveNotification, object: nil)
        await Task.yield(); let after = await client.getStats(); XCTAssertEqual(after.queuedItems, 0)
        withExtendedLifetime(observer) {}
    }
}
#endif

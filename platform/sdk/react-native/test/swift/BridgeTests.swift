import XCTest
import ArtemisRUM
@testable import ArtemisRUMReactNative

private actor HeldTransport: RUMTransport {
    private var waiter: CheckedContinuation<Void, Never>?
    private var started: CheckedContinuation<Void, Never>?
    private var requests = 0
    func waitForRequest() async {
        if requests > 0 { return }
        await withCheckedContinuation { started = $0 }
    }
    func release() { waiter?.resume(); waiter = nil }
    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        requests += 1
        await withCheckedContinuation { continuation in
            waiter = continuation; started?.resume(); started = nil
        }
        throw URLError(.cancelled)
    }
}

final class BridgeTests: XCTestCase {
    private func fixture(_ transport: HeldTransport) throws -> (RUMClient, ReactNativeConnection) {
        var options = RUMOptions(endpoint: URL(string: "https://rum.example")!, projectKey: String(repeating: "p", count: 32), application: "test", release: "1", buildID: "1")
        options.platform = .reactNative; options.maxRetries = 0; options.flushInterval = 0
        let client = try RUMClient(options: options, transport: transport)
        let host = try ReactNativeHost(client: client, labels: ["old", "new"], metricKeys: [])
        return (client, ReactNativeConnection(host: host))
    }

    @MainActor func testSupersededDenialStillPurgesBeforeGrant() async throws {
        let transport = HeldTransport()
        let (client, connection) = try fixture(transport)
        await client.setConsent(rum: true); await client.addAction("old")
        let oldLease = try XCTUnwrap(client.captureLease())
        let flushed = expectation(description: "held flush completed")
        connection.flush { _ in flushed.fulfill() }
        await transport.waitForRequest()
        let denied = expectation(description: "denial applied but reply superseded")
        let granted = expectation(description: "grant applied")
        connection.consent(false) { value in XCTAssertNil(value); denied.fulfill() }
        connection.consent(true) { value in XCTAssertNotNil(value); granted.fulfill() }
        XCTAssertNil(client.captureLease())
        await transport.release()
        await fulfillment(of: [flushed, denied, granted], timeout: 5)
        let stats = await client.getStats()
        XCTAssertEqual(stats.queuedItems, 0)
        XCTAssertEqual(stats.sent, 0)
        XCTAssertNotNil(client.captureLease())
        await client.addEvent(.action, name: "old", lease: oldLease)
        let unchanged = await client.getStats(); XCTAssertEqual(unchanged.queuedItems, 0)
    }

    @MainActor func testResetCannotBeSkippedByGrant() async throws {
        let transport = HeldTransport()
        let (client, connection) = try fixture(transport)
        await client.setConsent(rum: true); await client.addAction("old")
        let flushed = expectation(description: "flush")
        connection.flush { _ in flushed.fulfill() }; await transport.waitForRequest()
        let reset = expectation(description: "reset")
        let granted = expectation(description: "grant")
        connection.resetAccount { value in XCTAssertNil(value); reset.fulfill() }
        connection.consent(true) { value in XCTAssertNotNil(value); granted.fulfill() }
        await transport.release(); await fulfillment(of: [flushed,reset,granted], timeout: 5)
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        XCTAssertNotNil(client.captureLease())
    }

    @MainActor func testSaturatedControlQueueStillAppliesReservedDenial() async throws {
        let transport = HeldTransport()
        let (client, connection) = try fixture(transport)
        await client.setConsent(rum: true); await client.addAction("old")
        let flushed = expectation(description: "flush")
        connection.flush { _ in flushed.fulfill() }; await transport.waitForRequest()
        let statsRead = expectation(description: "bounded accepted stats"); statsRead.expectedFulfillmentCount = 128
        for _ in 0..<128 { connection.stats { value in XCTAssertNotNil(value); statsRead.fulfill() } }
        let denied = expectation(description: "reserved denial")
        connection.consent(false) { value in XCTAssertNil(value); denied.fulfill() }
        let rejected = expectation(description: "grant rejected under saturation")
        connection.consent(true) { value in XCTAssertNil(value); rejected.fulfill() }
        XCTAssertNil(client.captureLease())
        await transport.release()
        await fulfillment(of: [flushed, statsRead, denied, rejected], timeout: 5)
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        XCTAssertNil(client.captureLease())
    }
    @MainActor func testDirectNativeConsentSupersedesQueuedBridgeControl() async throws {
        for nativeConsent in [false, true] {
            let transport = HeldTransport()
            let (client, connection) = try fixture(transport)
            await client.setConsent(rum: true); await client.addAction("old")
            let flushed = expectation(description: "flush")
            connection.flush { _ in flushed.fulfill() }; await transport.waitForRequest()
            let superseded = expectation(description: "native transition supersedes bridge reply")
            connection.consent(!nativeConsent) { value in XCTAssertNil(value); superseded.fulfill() }
            await client.setConsent(rum: nativeConsent)
            await transport.release()
            await fulfillment(of: [flushed, superseded], timeout: 5)
            let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
            XCTAssertEqual(client.captureLease() != nil, nativeConsent)
        }
    }
}

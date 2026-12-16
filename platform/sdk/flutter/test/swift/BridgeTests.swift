import XCTest
import ArtemisRUM
@testable import ArtemisRUMFlutterHost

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
    private func fixture(_ transport: HeldTransport) throws -> (RUMClient, FlutterConnection) {
        var options = RUMOptions(endpoint: URL(string: "https://rum.example")!, projectKey: String(repeating: "p", count: 32), application: "test", release: "1", buildID: "1")
        options.traceOrigins = ["https://api.example:8443"]; options.platform = .flutter; options.maxRetries = 0; options.flushInterval = 0
        let client = try RUMClient(options: options, transport: transport)
        let host = try FlutterHost(client: client, labels: ["old", "new"], metricKeys: [], traceOrigins: ["https://api.example:8443"])
        return (client, FlutterConnection(host: host))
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
    @MainActor func testTraceHandlesAreOneShotAndAccountBound() async throws {
        let (client, connection) = try fixture(HeldTransport())
        await client.setConsent(rum: true)
        let state = try XCTUnwrap(connection.state())
        let info = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(state.utf8)) as? [String: Any])
        let token = try XCTUnwrap(info["lease"] as? String)
        let prepared = expectation(description: "prepared trace")
        var handle = ""
        connection.networkPrepare(token, origin: "https://api.example:8443", route: "old") { result in
            if let result, let value = try? JSONSerialization.jsonObject(with: Data(result.utf8)) as? [String: String] {
                handle = value["handle"] ?? ""
                XCTAssertTrue(value["traceparent"]?.hasPrefix("00-") == true)
            }
            prepared.fulfill()
        }
        await fulfillment(of: [prepared], timeout: 5)
        XCTAssertFalse(handle.isEmpty)
        let completed = expectation(description: "completed trace")
        connection.networkComplete(token, handle: handle, status: 200) { value in XCTAssertTrue(value); completed.fulfill() }
        await fulfillment(of: [completed], timeout: 5)
        let duplicate = expectation(description: "duplicate trace")
        connection.networkComplete(token, handle: handle, status: 200) { value in XCTAssertFalse(value); duplicate.fulfill() }
        await fulfillment(of: [duplicate], timeout: 5)
        let denied = expectation(description: "wrong port")
        connection.networkPrepare(token, origin: "https://api.example:9443", route: "old") { value in XCTAssertNil(value); denied.fulfill() }
        await fulfillment(of: [denied], timeout: 5)
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 1)
        await client.resetAccount()
        let stale = expectation(description: "stale lease")
        connection.networkPrepare(token, origin: "https://api.example:8443", route: "old") { value in XCTAssertNil(value); stale.fulfill() }
        await fulfillment(of: [stale], timeout: 5)
    }

}

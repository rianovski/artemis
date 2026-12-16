import XCTest
@testable import ArtemisRUM

final class NetworkTraceTests: XCTestCase {
    private func client() throws -> RUMClient {
        var options = RUMOptions(endpoint: URL(string: "https://collector.invalid")!, projectKey: String(repeating: "p", count: 32), application: "trace-tests", release: "1", buildID: "1")
        options.traceOrigins = ["https://api.example:8443"]; options.flushInterval = 0
        return try RUMClient(options: options)
    }
    func testExactOriginDefaultDenialAndMalformedOrigins() async throws {
        let client = try client()
        XCTAssertNil(client.captureLease())
        await client.setConsent(rum: true)
        let lease = try XCTUnwrap(client.captureLease())
        for value in ["http://api.example:8443", "https://api.example", "https://api.example:9443", "https://other.example:8443", "https://api.example:8443/private", "https://user@api.example:8443", "https://api.example:8443?secret=x"] {
            let context = await client.prepareNetworkTrace(origin: URL(string: value)!, lease: lease)
            XCTAssertNil(context, value)
        }
        let accepted = await client.prepareNetworkTrace(origin: URL(string: "https://api.example:8443")!, lease: lease)
        XCTAssertNotNil(accepted)
        XCTAssertNotNil(accepted?.traceparent.range(of: "^00-[a-f0-9]{32}-[a-f0-9]{16}-01$", options: .regularExpression))
    }
    func testOwnerBoundOneShotCompletion() async throws {
        let first = try client(), other = try client()
        await first.setConsent(rum: true); await other.setConsent(rum: true)
        let prepared = await first.prepareNetworkTrace(origin: URL(string: "https://api.example:8443")!, lease: try XCTUnwrap(first.captureLease()))
        let context = try XCTUnwrap(prepared)
        let foreign = await other.completeNetworkTrace(context, route: "/orders/{id}", status: 200)
        XCTAssertFalse(foreign)
        let completed = await first.completeNetworkTrace(context, route: "/orders/{id}", status: 200)
        XCTAssertTrue(completed)
        let duplicate = await first.completeNetworkTrace(context, route: "/orders/{id}", status: 200)
        XCTAssertFalse(duplicate)
        let stats = await first.getStats(); XCTAssertEqual(stats.queuedItems, 1)
    }
    func testStaleLeaseAndBoundedPendingContexts() async throws {
        let client = try client(); await client.setConsent(rum: true)
        let lease = try XCTUnwrap(client.captureLease())
        var contexts: [RUMNetworkTrace] = []
        for _ in 0..<64 {
            let value = await client.prepareNetworkTrace(origin: URL(string: "https://api.example:8443")!, lease: lease)
            contexts.append(try XCTUnwrap(value))
        }
        let overflow = await client.prepareNetworkTrace(origin: URL(string: "https://api.example:8443")!, lease: lease)
        XCTAssertNil(overflow)
        await client.resetAccount()
        let stale = await client.completeNetworkTrace(contexts[0], route: "/orders/{id}", status: 200)
        XCTAssertFalse(stale)
        let oldLease = await client.prepareNetworkTrace(origin: URL(string: "https://api.example:8443")!, lease: lease)
        XCTAssertNil(oldLease)
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
    }
}

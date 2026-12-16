import XCTest
import ArtemisRUM
@testable import ArtemisRUMReactNative

private final class CapturedRequests: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [URLRequest] = []
    func append(_ request: URLRequest) { lock.lock(); values.append(request); lock.unlock() }
    func snapshot() -> [URLRequest] { lock.lock(); defer { lock.unlock() }; return values }
}
private final class FixtureNetworkProtocol: URLProtocol, @unchecked Sendable {
    static let requests = CapturedRequests()
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Self.requests.append(request)
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data("original response".utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}
private struct NoCollector: RUMTransport {
    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) { throw URLError(.notConnectedToInternet) }
}
final class NetworkTests: XCTestCase {
    @MainActor func testFetchStartedBeforeAccountResetCannotCaptureNewAccount() async throws {
        var options = RUMOptions(endpoint: URL(string: "https://collector.example")!, projectKey: String(repeating: "p", count: 32), application: "fixture", release: "1", buildID: "1")
        options.traceHosts = ["api.example"]; options.flushInterval = 0
        let client = try RUMClient(options: options, transport: NoCollector())
        let configuration = URLSessionConfiguration.ephemeral; configuration.protocolClasses = [FixtureNetworkProtocol.self]
        let session = URLSession(configuration: configuration); defer { session.invalidateAndCancel() }
        let host = try ReactNativeHost(client: client, labels: ["/orders/{id}"], metricKeys: [], nativeNetwork: true, networkSession: session)
        await client.setConsent(rum: true)
        XCTAssertTrue(host.networkToken("old-account", lease: try XCTUnwrap(client.captureLease())))
        var request = URLRequest(url: URL(string: "https://api.example/private")!)
        request.setValue("/orders/{id}", forHTTPHeaderField: "X-Artemis-RUM-Route")
        request.setValue("old-account", forHTTPHeaderField: "X-Artemis-RUM-Lease")
        let token = ReactNativeNetworkRequest(host: host, request: request)
        await client.resetAccount()
        XCTAssertNotNil(client.captureLease())
        let completed = expectation(description: "old request still completes")
        token.start { data, _, error in XCTAssertNil(error); XCTAssertNotNil(data); completed.fulfill() }
        await fulfillment(of: [completed], timeout: 5)
        let received = try XCTUnwrap(FixtureNetworkProtocol.requests.snapshot().last)
        XCTAssertNil(received.value(forHTTPHeaderField: "traceparent"))
        XCTAssertNil(received.value(forHTTPHeaderField: "X-Artemis-RUM-Lease"))
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
    }
    @MainActor func testNativeFetchStripsRoutingMarkerAndRespectsConsent() async throws {
        var options = RUMOptions(endpoint: URL(string: "https://collector.example")!, projectKey: String(repeating: "p", count: 32), application: "fixture", release: "1", buildID: "1")
        options.traceHosts = ["api.example"]; options.flushInterval = 0
        let client = try RUMClient(options: options, transport: NoCollector())
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [FixtureNetworkProtocol.self]
        let session = URLSession(configuration: configuration)
        defer { session.invalidateAndCancel() }
        let host = try ReactNativeHost(client: client, labels: ["/orders/{id}"], metricKeys: [], nativeNetwork: true, networkSession: session)
        await client.setConsent(rum: true)
        for consent in [true, false] {
            if !consent { await client.setConsent(rum: false) }
            var request = URLRequest(url: URL(string: "https://api.example/user?PRIVATE_SENTINEL=1")!)
            request.setValue("/orders/{id}", forHTTPHeaderField: "X-Artemis-RUM-Route")
            if let lease = client.captureLease() { XCTAssertTrue(host.networkToken("fixture-lease", lease: lease)); request.setValue("fixture-lease", forHTTPHeaderField: "X-Artemis-RUM-Lease") }
            request.httpMethod = "POST"; request.httpBody = Data("PRIVATE_BODY_SENTINEL".utf8)
            let token = ReactNativeNetworkRequest(host: host, request: request)
            let completed = expectation(description: "native request completion")
            token.start { data, response, error in
                XCTAssertNil(error); XCTAssertEqual(data, Data("original response".utf8)); XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200); completed.fulfill()
            }
            await fulfillment(of: [completed], timeout: 5)
            let received = try XCTUnwrap(FixtureNetworkProtocol.requests.snapshot().last)
            XCTAssertNil(received.value(forHTTPHeaderField: "X-Artemis-RUM-Route"))
            XCTAssertNil(received.value(forHTTPHeaderField: "X-Artemis-RUM-Lease"))
            XCTAssertEqual(received.httpMethod, "POST")
            if consent { XCTAssertNotNil(received.value(forHTTPHeaderField: "traceparent")) }
            else { XCTAssertNil(received.value(forHTTPHeaderField: "traceparent")) }
            let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, consent ? 1 : 0)
        }
    }
}

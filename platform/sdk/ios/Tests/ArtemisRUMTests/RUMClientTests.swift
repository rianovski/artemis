import XCTest
@testable import ArtemisRUM

actor MockTransport: RUMTransport {
    var requests: [URLRequest] = []
    var failFirstBatch = false
    var alwaysFail = false
    var bootstrapStatus = 201, batchStatus = 200
    var includeDuplicate = true
    func status(bootstrap: Int = 201, batch: Int = 200, duplicate: Bool = true) { bootstrapStatus = bootstrap; batchStatus = batch; includeDuplicate = duplicate }
    var batchAttempts = 0
    var holdBootstrap = false
    var continuation: CheckedContinuation<Void, Never>?
    func configure(retry: Bool = false, hold: Bool = false) { failFirstBatch = retry; holdBootstrap = hold }
    func failAll(_ enabled: Bool) { alwaysFail = enabled }
    func release() { continuation?.resume(); continuation = nil }
    func snapshot() -> [URLRequest] { requests }
    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        requests.append(request)
        if alwaysFail { throw URLError(.notConnectedToInternet) }
        let bootstrap = request.url!.path.hasSuffix("/sessions")
        if bootstrap && holdBootstrap { await withCheckedContinuation { continuation = $0 } }
        let body = try JSONSerialization.jsonObject(with: request.httpBody!) as! [String: Any]
        let data: Data
        var status = bootstrap ? bootstrapStatus : batchStatus
        if bootstrap {
            data = try JSONSerialization.data(withJSONObject: ["session_id": request.value(forHTTPHeaderField: "X-Artemis-Session-Id")!, "ingest_token": String(request.value(forHTTPHeaderField: "Authorization")!.dropFirst(7)), "expires_at_ms": UInt64(Date().timeIntervalSince1970 * 1000) + 60000])
        } else {
            batchAttempts += 1
            if failFirstBatch && batchAttempts == 1 { status = 503 }
            let first = body["first_sequence"] as! Int
            var receipt: [String: Any] = ["batch_id": body["batch_id"]!, "first_sequence": first, "last_sequence": first + (body["events"] as! [Any]).count - 1]
            if includeDuplicate { receipt["duplicate"] = false }
            data = try JSONSerialization.data(withJSONObject: receipt)
        }
        return (data, HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: nil, headerFields: [:])!)
    }
}
final class RUMClientTests: XCTestCase {
    func options() -> RUMOptions {
        var options = RUMOptions(endpoint: URL(string: "https://rum.example")!, projectKey: String(repeating: "k", count: 32), application: "app", release: "1", buildID: "build")
        options.flushInterval = 0; options.retryDelay = 0
        return options
    }
    func testConsentPrivacyAndSequence() async throws {
        let transport = MockTransport(); var o = options(); o.allowedAttributes = ["safe", "password", "notFinite"]
        let client = try RUMClient(options: o, transport: transport)
        await client.addAction("before"); await client.flush()
        let empty = await transport.snapshot(); XCTAssertTrue(empty.isEmpty)
        await client.setConsent(rum: true)
        await client.addAction("checkout?SECRET", attributes: ["safe": .string("ok?SECRET"), "password": .string("SECRET"), "notFinite": .number(.infinity), "raw": .string("SECRET")])
        await client.captureError(NSError(domain: "SECRET", code: 1, userInfo: [NSLocalizedDescriptionKey: "SECRET"]))
        await client.flush(); await client.addAction("next"); await client.flush()
        let requests = await transport.snapshot()
        XCTAssertEqual(requests.count, 3)
        XCTAssertFalse(requests.compactMap(\.httpBody).contains { String(decoding: $0, as: UTF8.self).contains("SECRET") })
        let second = try JSONSerialization.jsonObject(with: requests[2].httpBody!) as! [String: Any]
        XCTAssertEqual(second["first_sequence"] as? Int, 2)
        let stats = await client.getStats(); XCTAssertEqual(stats.sent, 3); XCTAssertEqual(stats.queuedItems, 0)
    }
    func testOnlyLatestBridgeTicketCanReopenNativeCaptureAndDelivery() async throws {
        let transport = MockTransport()
        let client = try RUMClient(options: options(), transport: transport)
        await client.setConsent(rum: true); await client.addAction("old")
        let old = try XCTUnwrap(client.captureLease())
        let first = client.beginBridgeTransition()
        let latest = client.beginBridgeTransition()
        await client.applyBridgeConsent(true, fence: first)
        let stale = await client.completeBridgeTransition(first); XCTAssertFalse(stale)
        XCTAssertNil(client.captureLease())
        await client.addAction("between"); await client.flush()
        let requests = await transport.snapshot(); XCTAssertTrue(requests.isEmpty)
        await client.applyBridgeConsent(false, fence: first); await client.applyBridgeConsent(true, fence: latest)
        XCTAssertNil(client.captureLease())
        let completed = await client.completeBridgeTransition(latest); XCTAssertTrue(completed)
        let reused = await client.completeBridgeTransition(latest); XCTAssertFalse(reused)
        XCTAssertNotNil(client.captureLease())
        await client.addEvent(.action, name: "stale", lease: old)
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        let other = try RUMClient(options: options(), transport: transport)
        let foreign = other.beginBridgeTransition()
        let held = client.beginBridgeTransition()
        let wrong = await client.completeBridgeTransition(foreign); XCTAssertFalse(wrong)
        XCTAssertNil(client.captureLease())
        await client.completeBridgeTransition(held)
    }
    func testNativeConsentOvertakesQueuedBridgeControlsWithoutRevivingOldAccount() async throws {
        let client = try RUMClient(options: options(), transport: MockTransport())
        await client.setConsent(rum: true); await client.addAction("old")
        let queuedGrant = client.beginBridgeTransition()
        await client.setConsent(rum: false)
        let staleGrant = await client.applyBridgeConsent(true, fence: queuedGrant)
        XCTAssertFalse(staleGrant)
        let reopened = await client.completeBridgeTransition(queuedGrant)
        XCTAssertFalse(reopened); XCTAssertNil(client.captureLease())
        await client.setConsent(rum: true); await client.addAction("old-again")
        let queuedDeny = client.beginBridgeTransition()
        await client.setConsent(rum: true)
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        XCTAssertNotNil(client.captureLease())
        let staleDeny = await client.applyBridgeConsent(false, fence: queuedDeny)
        XCTAssertFalse(staleDeny); XCTAssertNotNil(client.captureLease())
    }
    func testIdenticalRetryAndCoalescedFlush() async throws {
        let transport = MockTransport(); await transport.configure(retry: true)
        let client = try RUMClient(options: options(), transport: transport)
        await client.setConsent(rum: true); await client.addAction("tap")
        async let a: Void = client.flush(); async let b: Void = client.flush(); _ = await (a, b)
        let requests = await transport.snapshot()
        XCTAssertEqual(requests.count, 3); XCTAssertEqual(requests[1].httpBody, requests[2].httpBody)
        let stats = await client.getStats(); XCTAssertEqual(stats.sent, 1); XCTAssertEqual(stats.retries, 1)
    }
    func testRevocationDuringBootstrapDiscardsLateResponse() async throws {
        let transport = MockTransport(); await transport.configure(hold: true)
        let client = try RUMClient(options: options(), transport: transport)
        await client.setConsent(rum: true); await client.addAction("old_account")
        let flushing = Task { await client.flush() }
        for _ in 0..<1000 { if await transport.snapshot().count > 0 { break }; await Task.yield() }
        await client.setConsent(rum: false); await transport.release(); await flushing.value
        let requests = await transport.snapshot(); XCTAssertEqual(requests.count, 1)
        let stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0); XCTAssertEqual(stats.sent, 0)
    }
    func testQueueBoundAndAccountReset() async throws {
        var o = options(); o.maxQueueItems = 1
        let transport = MockTransport(); let client = try RUMClient(options: o, transport: transport)
        await client.setConsent(rum: true); await client.addAction("old"); await client.addAction("overflow")
        await client.resetAccount(); await client.addAction("new"); await client.flush()
        let stats = await client.getStats(); XCTAssertEqual(stats.sent, 1); XCTAssertEqual(stats.dropped, 2)
        let requests = await transport.snapshot(); XCTAssertFalse(String(decoding: requests.last!.httpBody!, as: UTF8.self).contains("old"))
    }
    func testPersistentOfflineRecoveryAndRevocationDeletesFile() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var o = options(); o.persistenceURL = directory.appendingPathComponent("spool.json"); o.maxRetries = 0
        let offline = MockTransport(); await offline.failAll(true)
        let first = try RUMClient(options: o, transport: offline)
        await first.setConsent(rum: true); await first.addAction("queued"); await first.flush()
        XCTAssertTrue(FileManager.default.fileExists(atPath: o.persistenceURL!.path))
        let transport = MockTransport(); let restored = try RUMClient(options: o, transport: transport)
        await restored.flush()
        let noRequests = await transport.snapshot(); XCTAssertTrue(noRequests.isEmpty)
        await restored.setConsent(rum: true); await restored.flush()
        let stats = await restored.getStats(); XCTAssertEqual(stats.sent, 1)
        let attempts = await offline.snapshot(); let requests = await transport.snapshot()
        XCTAssertEqual(attempts[0].value(forHTTPHeaderField: "X-Artemis-Session-Id"), requests[0].value(forHTTPHeaderField: "X-Artemis-Session-Id"))
        await restored.addAction("erase"); await restored.checkpointPersistence(); XCTAssertTrue(FileManager.default.fileExists(atPath: o.persistenceURL!.path))
        await restored.setConsent(rum: false); XCTAssertFalse(FileManager.default.fileExists(atPath: o.persistenceURL!.path))
    }
    func testAmbiguousBatchSurvivesRelaunchWithSameIdentity() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var o = options(); o.persistenceURL = directory.appendingPathComponent("spool.json"); o.maxRetries = 0
        let transport = MockTransport(); await transport.configure(retry: true)
        let first = try RUMClient(options: o, transport: transport)
        await first.setConsent(rum: true); await first.addAction("ambiguous"); await first.flush()
        let before = await transport.snapshot(); XCTAssertEqual(before.count, 2)
        let recoveredTransport = MockTransport(); let recovered = try RUMClient(options: o, transport: recoveredTransport)
        await recovered.setConsent(rum: true); await recovered.flush()
        let after = await recoveredTransport.snapshot(); XCTAssertEqual(after.count, 1)
        XCTAssertEqual(before.last?.httpBody, after.first?.httpBody)
        XCTAssertEqual(before.last?.value(forHTTPHeaderField: "Authorization"), after.first?.value(forHTTPHeaderField: "Authorization"))
        let stats = await recovered.getStats(); XCTAssertEqual(stats.sent, 1)
    }
    func testExplicitDefaultDenialPurgesPreviousSpool() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var o = options(); o.persistenceURL = directory.appendingPathComponent("spool.json")
        let first = try RUMClient(options: o, transport: MockTransport())
        await first.setConsent(rum: true); await first.addAction("previous_launch"); await first.checkpointPersistence()
        XCTAssertTrue(FileManager.default.fileExists(atPath: o.persistenceURL!.path))
        let relaunched = try RUMClient(options: o, transport: MockTransport())
        await relaunched.setConsent(rum: false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: o.persistenceURL!.path))
        await relaunched.setConsent(rum: true)
        let stats = await relaunched.getStats(); XCTAssertEqual(stats.queuedItems, 0)
    }
    func testTamperedSpoolIsRejectedWithoutTrapping() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var o = options(); o.persistenceURL = directory.appendingPathComponent("spool.json"); o.maxRetries = 0
        let transport = MockTransport(); await transport.configure(retry: true)
        let first = try RUMClient(options: o, transport: transport)
        await first.setConsent(rum: true); await first.addAction("legitimate"); await first.flush()
        let original = try JSONSerialization.jsonObject(with: Data(contentsOf: o.persistenceURL!)) as! [String: Any]
        for variant in 0..<6 {
            var object = original
            if variant == 0 || variant == 3 || variant == 4 {
                var queue = object["queue"] as! [[String: Any]]
                if variant == 0 { queue[0]["bytes"] = Int.min }
                else {
                    var event = queue[0]["event"] as! [String: Any]
                    if variant == 3 { event["id"] = "invalid" }
                    else { event["attributes"] = ["password": "SENTINEL"] }
                    queue[0]["event"] = event
                }
                object["queue"] = queue
            } else if variant == 1 || variant == 2 {
                var pending = object["pending"] as! [String: Any]
                if variant == 1 { pending["count"] = Int.max }
                else { pending["body"] = Data("{}".utf8).base64EncodedString() }
                object["pending"] = pending
            } else { object["capability"] = "invalid" }
            try JSONSerialization.data(withJSONObject: object).write(to: o.persistenceURL!)
            let restored = try RUMClient(options: o, transport: MockTransport()); await restored.setConsent(rum: true)
            let stats = await restored.getStats(); XCTAssertEqual(stats.queuedItems, 0, "variant \(variant)")
            XCTAssertFalse(FileManager.default.fileExists(atPath: o.persistenceURL!.path))
        }
    }
    func testPersistentPolicyChangeDropsOldSpool() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var o = options(); o.persistenceURL = directory.appendingPathComponent("spool.json"); o.allowedAttributes = ["safe"]
        let first = try RUMClient(options: o, transport: MockTransport())
        await first.setConsent(rum: true); await first.addAction("old", attributes: ["safe": .string("old_value")]); await first.checkpointPersistence()
        o.allowedAttributes = []
        let restored = try RUMClient(options: o, transport: MockTransport()); await restored.setConsent(rum: true)
        let stats = await restored.getStats(); XCTAssertEqual(stats.queuedItems, 0)
    }
    func testPermanentClientStatusesRetireSession() async throws {
        for status in [400, 401, 404, 409, 413] {
            let transport = MockTransport(); await transport.status(batch: status)
            let client = try RUMClient(options: options(), transport: transport)
            await client.setConsent(rum: true); await client.addAction("invalid"); await client.flush()
            let retired = await client.getStats(); XCTAssertEqual(retired.queuedItems, 0); XCTAssertEqual(retired.failures, 1)
            await transport.status(); await client.addAction("fresh"); await client.flush()
            let requests = await transport.snapshot(); XCTAssertEqual(requests.count, 4)
            XCTAssertNotEqual(requests[0].value(forHTTPHeaderField: "X-Artemis-Session-Id"), requests[2].value(forHTTPHeaderField: "X-Artemis-Session-Id"))
        }
    }
    func testStrictStatusesAndRequiredReceiptDuplicate() async throws {
        let badBootstrap = MockTransport(); await badBootstrap.status(bootstrap: 200)
        let client = try RUMClient(options: options(), transport: badBootstrap)
        await client.setConsent(rum: true); await client.addAction("tap"); await client.flush()
        let bootstrapRequests = await badBootstrap.snapshot(); XCTAssertEqual(bootstrapRequests.count, 1)
        let bootstrapStats = await client.getStats(); XCTAssertEqual(bootstrapStats.sent, 0)
        for (status, duplicate) in [(201, true), (200, false)] {
            let transport = MockTransport(); await transport.status(batch: status, duplicate: duplicate)
            let client = try RUMClient(options: options(), transport: transport)
            await client.setConsent(rum: true); await client.addAction("tap"); await client.flush()
            let before = await client.getStats(); XCTAssertEqual(before.sent, 0); XCTAssertEqual(before.queuedItems, 1)
            await transport.status(); await client.flush()
            let requests = await transport.snapshot(); XCTAssertEqual(requests[1].httpBody, requests[2].httpBody)
            let after = await client.getStats(); XCTAssertEqual(after.sent, 1)
        }
    }
    func testDelayedCallbackLeasesCannotCrossConsentOrAccountOrClient() async throws {
        let client = try RUMClient(options: options(), transport: MockTransport())
        XCTAssertNil(client.captureLease())
        await client.setConsent(rum: true)
        let original = try XCTUnwrap(client.captureLease())
        // The callback fires now, but its Task is deliberately delivered only after revoke/regrant.
        await client.setConsent(rum: false); XCTAssertNil(client.captureLease())
        await client.setConsent(rum: true)
        await client.callbackEvent(original, kind: .lifecycle, name: "stale_notification")
        await client.addEvent(.view, name: "stale_appearance", lease: original)
        var stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        let regranted = try XCTUnwrap(client.captureLease())
        await client.callbackEvent(regranted, kind: .lifecycle, name: "current_notification")
        stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 1)
        await client.resetAccount()
        await client.callbackEvent(regranted, kind: .vital, name: "previous_account_display_intervals")
        stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        let other = try RUMClient(options: options(), transport: MockTransport()); await other.setConsent(rum: true)
        let foreign = try XCTUnwrap(other.captureLease())
        await client.callbackEvent(foreign, kind: .lifecycle, name: "foreign_client")
        stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        let current = try XCTUnwrap(client.captureLease())
        await client.addEvent(.view, name: "current_appearance", lease: current)
        stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 1)
    }
    func testPlatformBootstrapAndPersistentBinding() async throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        var o = options(); o.platform = .reactNative; o.persistenceURL = directory.appendingPathComponent("spool.json")
        let transport = MockTransport(); let client = try RUMClient(options: o, transport: transport)
        await client.setConsent(rum: true); await client.addAction("rn_action"); await client.flush()
        let requests = await transport.snapshot()
        let start = try JSONSerialization.jsonObject(with: requests[0].httpBody!) as! [String: Any]
        XCTAssertEqual(start["platform"] as? String, "react_native")
        await client.addAction("rn_offline"); await client.checkpointPersistence()
        o.platform = .ios
        let native = try RUMClient(options: o, transport: MockTransport()); await native.setConsent(rum: true)
        let stats = await native.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        XCTAssertFalse(FileManager.default.fileExists(atPath: o.persistenceURL!.path))
    }
    func testBridgePauseInvalidatesOldLeaseEvenAfterIdempotentGrant() async throws {
        let client = try RUMClient(options: options(), transport: MockTransport())
        await client.setConsent(rum: true)
        let old = try XCTUnwrap(client.captureLease())
        client.pauseCaptureForBridge(); XCTAssertNil(client.captureLease())
        await client.addAction("must_not_capture_while_paused")
        await client.setConsent(rum: true)
        let current = try XCTUnwrap(client.captureLease()); XCTAssertNotEqual(old, current)
        await client.addEvent(.action, name: "stale_bridge_callback", lease: old)
        await client.networkCompleted(lease: old, generation: old.generation, duration: 1, status: 200, trace: nil, span: nil)
        var stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        await client.addEvent(.action, name: "current_bridge_callback", lease: current)
        stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 1)
        client.pauseCaptureForBridge(); await client.resetAccount()
        stats = await client.getStats(); XCTAssertEqual(stats.queuedItems, 0)
        XCTAssertNotNil(client.captureLease())
    }
    func testRejectsInvalidConfiguration() {
        var o = options(); o.endpoint = URL(string: "http://remote.example")!
        XCTAssertThrowsError(try RUMClient(options: o))
        o = options(); o.requestTimeout = .nan; XCTAssertThrowsError(try RUMClient(options: o))
    }
}

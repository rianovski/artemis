import Foundation
import Security
import ArtemisRUM

private struct FixtureStageFailure: Error { let stage: String; let code: Int }
private enum FixtureFailure: Error { case invalidEnvironment, assertion }

/// This fixture anchors only the provided test CA and preserves HTTPS hostname verification.
/// It is never installed globally and is not part of the ArtemisRUM library.
private final class FixtureTrust: NSObject, URLSessionDelegate, @unchecked Sendable {
    let certificate: SecCertificate
    init(certificate: SecCertificate) { self.certificate = certificate }
    func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let trust = challenge.protectionSpace.serverTrust,
              SecTrustSetPolicies(trust, SecPolicyCreateSSL(true, challenge.protectionSpace.host as CFString)) == errSecSuccess,
              SecTrustSetAnchorCertificates(trust, [certificate] as CFArray) == errSecSuccess,
              SecTrustSetAnchorCertificatesOnly(trust, true) == errSecSuccess,
              SecTrustEvaluateWithError(trust, nil) else {
            completionHandler(.cancelAuthenticationChallenge, nil); return
        }
        completionHandler(.useCredential, URLCredential(trust: trust))
    }
}
private actor ObservedTransport: RUMTransport {
    let transport: URLSessionTransport
    var requests = 0
    var statuses: [Int] = []
    var errorCodes: [Int] = []
    var sessionID: String?
    init(transport: URLSessionTransport) { self.transport = transport }
    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        requests += 1
        if let value = request.value(forHTTPHeaderField: "X-Artemis-Session-Id") { sessionID = value }
        do {
            let response = try await transport.send(request); statuses.append(response.1.statusCode); return response
        } catch { errorCodes.append((error as NSError).code); throw error }
    }
}
private func required(_ name: String) throws -> String {
    guard let value = ProcessInfo.processInfo.environment[name], !value.isEmpty else { throw FixtureFailure.invalidEnvironment }
    return value
}
private func certificate(at path: String) throws -> SecCertificate {
    let input = try Data(contentsOf: URL(fileURLWithPath: path))
    let der: Data
    if let pem = String(data: input, encoding: .utf8), pem.contains("-----BEGIN CERTIFICATE-----") {
        let encoded = pem.replacingOccurrences(of: "-----BEGIN CERTIFICATE-----", with: "")
            .replacingOccurrences(of: "-----END CERTIFICATE-----", with: "").filter { !$0.isWhitespace }
        guard let data = Data(base64Encoded: encoded) else { throw FixtureFailure.invalidEnvironment }; der = data
    } else { der = input }
    guard let certificate = SecCertificateCreateWithData(nil, der as CFData) else { throw FixtureFailure.invalidEnvironment }
    return certificate
}
private func runFixture() async throws {
    var stage = "environment"
    do {
    guard let endpoint = URL(string: try required("ARTEMIS_RUM_ENDPOINT")), endpoint.scheme == "https" else { throw FixtureFailure.invalidEnvironment }
    let projectKey = try String(contentsOfFile: required("ARTEMIS_RUM_PUBLIC_KEY_FILE"), encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
    let trust = FixtureTrust(certificate: try certificate(at: required("ARTEMIS_RUM_TEST_CA_FILE")))
    let transport = ObservedTransport(transport: URLSessionTransport(delegate: trust))
    let directory = FileManager.default.temporaryDirectory.appendingPathComponent("artemis-ios-fixture-" + UUID().uuidString)
    defer { try? FileManager.default.removeItem(at: directory) }
    let spool = directory.appendingPathComponent("spool.json")
    let backend = ProcessInfo.processInfo.environment["ARTEMIS_RUM_BACKEND_URL"].flatMap(URL.init(string:)) ?? endpoint.appendingPathComponent("health")
    guard backend.scheme == "https" else { throw FixtureFailure.invalidEnvironment }
    var options = RUMOptions(endpoint: endpoint, projectKey: projectKey, application: "ios-collector-fixture", release: "internal", buildID: "swift-integration-1")
    options.flushInterval = 0; options.persistenceURL = spool; options.allowedAttributes = ["fixture"]
    options.traceHosts = Set([endpoint.host, backend.host].compactMap { $0?.lowercased() })
    let client = try RUMClient(options: options, transport: transport)
    await client.addAction("must_not_capture"); await client.flush(); await client.checkpointPersistence()
    let defaultRequests = await transport.requests
    guard defaultRequests == 0, !FileManager.default.fileExists(atPath: spool.path) else { throw FixtureFailure.assertion }
    stage = "grant"
    await client.setConsent(rum: true)
    await client.startView("/fixture/:screen")
    await client.addAction("fixture_action")
    await client.captureError(NSError(domain: "ARTEMIS_IOS_PRIVATE_SENTINEL", code: 1, userInfo: [NSLocalizedDescriptionKey: "ARTEMIS_IOS_PRIVATE_SENTINEL"]))
    await client.addEvent(.custom, name: "fixture_custom", attributes: ["fixture": .string("safe"), "password": .string("ARTEMIS_IOS_PRIVATE_SENTINEL")])
    let config = URLSessionConfiguration.ephemeral
    config.httpCookieStorage = nil; config.httpShouldSetCookies = false; config.urlCache = nil; config.urlCredentialStorage = nil
    let networkSession = URLSession(configuration: config, delegate: trust, delegateQueue: nil)
    defer { networkSession.invalidateAndCancel() }
    let network = InstrumentedURLSession(client: client, session: networkSession)
    stage = "instrumented-network"
    _ = try await network.data(for: URLRequest(url: backend))
    stage = "rum-flush"
    await client.flush()
    let sent = await client.getStats()
    stage = "rum-receipt"
    if sent.sent != 5 || sent.failures != 0 {
        let statuses = await transport.statuses, codes = await transport.errorCodes
        let diagnostic = "Artemis iOS collector fixture receipt sent:\(sent.sent) failures:\(sent.failures) statuses:\(statuses.map(String.init).joined(separator: ":")) codes:\(codes.map(String.init).joined(separator: ":"))\n"
        FileHandle.standardError.write(Data(diagnostic.utf8))
    }
    guard sent.sent == 5, sent.failures == 0, let sessionID = await transport.sessionID else { throw FixtureFailure.assertion }
    stage = "revocation"
    // Create an unsent protected spool, then verify revocation removes it and denies later producers.
    await client.addAction("revoke_unsent"); await client.checkpointPersistence()
    guard FileManager.default.fileExists(atPath: spool.path) else { throw FixtureFailure.assertion }
    let priorRequests = await transport.requests
    await client.setConsent(rum: false)
    await client.addAction("must_not_capture_after_revoke"); await client.flush()
    let final = await client.getStats(), finalRequests = await transport.requests
    let revoked = !FileManager.default.fileExists(atPath: spool.path) && final.queuedItems == 0 && finalRequests == priorRequests
    guard revoked else { throw FixtureFailure.assertion }
    let result: [String: Any] = ["session_id": sessionID, "sent": sent.sent, "revoked": revoked]
    let data = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
    print(String(decoding: data, as: UTF8.self))
    } catch { throw FixtureStageFailure(stage: stage, code: (error as NSError).code) }
}
Task {
    do { try await runFixture(); exit(0) }
    catch {
        let failure = error as? FixtureStageFailure
        FileHandle.standardError.write(Data("Artemis iOS collector fixture failed stage:\(failure?.stage ?? "unknown") code:\(failure?.code ?? 0)\n".utf8)); exit(1)
    }
}
dispatchMain()

import UIKit
import React
import ArtemisRUM
import ArtemisRUMReactNative
import Security

private struct OfflineTransport: RUMTransport {
  func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) { throw URLError(.notConnectedToInternet) }
}
private final class FixtureTrust: NSObject, URLSessionDelegate, @unchecked Sendable {
  let certificate: SecCertificate
  init(pem: String) throws {
    let encoded = pem.replacingOccurrences(of: "-----BEGIN CERTIFICATE-----", with: "").replacingOccurrences(of: "-----END CERTIFICATE-----", with: "").filter { !$0.isWhitespace }
    guard let data = Data(base64Encoded: encoded), let certificate = SecCertificateCreateWithData(nil, data as CFData) else { throw RUMConfigurationError.invalidConfiguration }
    self.certificate = certificate
  }
  func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge, completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
    guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
      let trust = challenge.protectionSpace.serverTrust,
      SecTrustSetPolicies(trust, SecPolicyCreateSSL(true, challenge.protectionSpace.host as CFString)) == errSecSuccess,
      SecTrustSetAnchorCertificates(trust, [certificate] as CFArray) == errSecSuccess,
      SecTrustSetAnchorCertificatesOnly(trust, true) == errSecSuccess,
      SecTrustEvaluateWithError(trust, nil) else { completionHandler(.cancelAuthenticationChallenge, nil); return }
    completionHandler(.useCredential, URLCredential(trust: trust))
  }
}
private final class CollectorFixtureTransport: RUMTransport, @unchecked Sendable {
  let transport: URLSessionTransport
  let backendSession: URLSession
  let backend: URL
  var client: RUMClient?
  private let lock = NSLock()
  private var ambiguousBatch: Data?
  init(ca: String, backend: URL) throws {
    let trust = try FixtureTrust(pem: ca)
    transport = URLSessionTransport(delegate: trust)
    self.backend = backend
    let configuration = URLSessionConfiguration.ephemeral
    configuration.httpCookieStorage = nil; configuration.httpShouldSetCookies = false; configuration.urlCache = nil; configuration.urlCredentialStorage = nil
    backendSession = URLSession(configuration: configuration, delegate: trust, delegateQueue: nil)
  }
  func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
    if let identity = request.value(forHTTPHeaderField: "X-Artemis-Session-Id") {
      FileHandle.standardOutput.write(Data(("ARTEMIS_RN_COLLECTOR_SESSION " + identity + "\n").utf8))
    }
    let result = try await transport.send(request)
    if result.1.statusCode == 200, request.url?.path.hasSuffix("/events") == true {
      let verified = lock.withLock {
        if let previous = ambiguousBatch { return previous == request.httpBody }
        ambiguousBatch = request.httpBody
        return false
      }
      if !verified { throw URLError(.networkConnectionLost) }
      FileHandle.standardOutput.write(Data("ARTEMIS_RN_COLLECTOR_RETRY_VERIFIED\n".utf8))
    }
    return result
  }
}
@main
class AppDelegate: UIResponder, UIApplicationDelegate {
  var rum: RUMClient?
  var rumHost: ReactNativeHost?
  var collectorBackend: String?
  func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
    RCTSetLogThreshold(.info)
    RCTSetLogFunction { _, _, _, _, message in
      if let message, message.hasPrefix("ARTEMIS_RN_FIXTURE") { FileHandle.standardOutput.write(Data((message + "\n").utf8)) }
    }
    do {
      let labels: Set<String> = ["Home", "Details", "tap", "handled_error", "unhandled_exception", "unhandled_rejection", "timing", "/orders/{id}", "native_action"]
      let metrics: Set<String> = ["network.duration_ms", "network.status", "ui.frame_duration_ms", "ui.frame_interval_max_ms", "js.event_loop_delay_ms", "js.frame_interval_max_ms"]
      let configuration = try ProcessInfo.processInfo.environment["ARTEMIS_RN_COLLECTOR_CONFIG"].map { path -> [String: String] in
        try JSONDecoder().decode([String: String].self, from: Data(contentsOf: URL(fileURLWithPath: path)))
      }
      var options = RUMOptions(endpoint: URL(string: configuration?["endpoint"] ?? "https://collector.invalid")!, projectKey: configuration?["public_key"] ?? String(repeating: "p", count: 32), application: "react-native-fixture", release: "1", buildID: "rn-0881")
      options.platform = .reactNative; options.allowedAttributes = metrics; options.flushInterval = 0
      let collector = try configuration.map { config -> CollectorFixtureTransport in
        guard let backend = config["backend"].flatMap(URL.init(string:)), backend.scheme == "https", let host = backend.host, let ca = config["ca"] else { throw RUMConfigurationError.invalidConfiguration }
        options.traceHosts = [host]
        return try CollectorFixtureTransport(ca: ca, backend: backend)
      }
      let transport: any RUMTransport = collector.map { $0 as any RUMTransport } ?? OfflineTransport()
      let client = try RUMClient(options: options, transport: transport)
      collector?.client = client
      collectorBackend = configuration?["backend"]
      rum = client
      let host = try ReactNativeHost(client: client, labels: labels, metricKeys: metrics, nativeNetwork: collector != nil, networkSession: collector?.backendSession)
      try host.install(); rumHost = host
      return true
    } catch { return false }
  }
}

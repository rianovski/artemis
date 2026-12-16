import Flutter
import UIKit
import ArtemisRUM
import artemis_rum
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
  var dartNetwork = false
  private let lock = NSLock()
  private var started = false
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
      FileHandle.standardOutput.write(Data(("ARTEMIS_FLUTTER_COLLECTOR_SESSION " + identity + "\n").utf8))
    }
    let first = lock.withLock { if started { return false }; started = true; return true }
    if first, !dartNetwork, let client {
      let network = InstrumentedURLSession(client: client, session: backendSession)
      let (_, response) = try await network.data(for: URLRequest(url: backend))
      guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw URLError(.badServerResponse) }
    }
    let result = try await transport.send(request)
    if result.1.statusCode == 200, request.url?.path.hasSuffix("/events") == true {
      let verified = lock.withLock {
        if let previous = ambiguousBatch { return previous == request.httpBody }
        ambiguousBatch = request.httpBody; return false
      }
      if !verified { throw URLError(.networkConnectionLost) }
      FileHandle.standardOutput.write(Data("ARTEMIS_FLUTTER_COLLECTOR_RETRY_VERIFIED\n".utf8))
    }
    return result
  }
}
@main
@objc class AppDelegate: FlutterAppDelegate, FlutterImplicitEngineDelegate {
    var rum: RUMClient?
    var networkConfiguration: [String: String]?
    override func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        do {
            let labels: Set<String> = ["Home", "tap", "framework_error", "async_error", "isolate_error", "timing", "/orders/{id}", "native_action"]
            let metrics: Set<String> = ["network.duration_ms", "network.status", "flutter.build_ms", "flutter.raster_ms"]
      let configuration = try ProcessInfo.processInfo.environment["ARTEMIS_FLUTTER_COLLECTOR_CONFIG"].map { path -> [String: String] in
        try JSONDecoder().decode([String: String].self, from: Data(contentsOf: URL(fileURLWithPath: path)))
      }
      var options = RUMOptions(endpoint: URL(string: configuration?["endpoint"] ?? "https://collector.invalid")!, projectKey: configuration?["public_key"] ?? String(repeating: "p", count: 32), application: "flutter-fixture", release: "1", buildID: "flutter-3501")
      options.platform = .flutter; options.allowedAttributes = metrics; options.flushInterval = 0
      let collector = try configuration.map { config -> CollectorFixtureTransport in
        guard let backend = config["backend"].flatMap(URL.init(string:)), backend.scheme == "https", let host = backend.host, let ca = config["ca"] else { throw RUMConfigurationError.invalidConfiguration }
        options.traceHosts = [host]
        options.traceOrigins = ["https://" + host.lowercased() + ((backend.port ?? 443) == 443 ? "" : ":\(backend.port!)")]
        return try CollectorFixtureTransport(ca: ca, backend: backend)
      }
      let transport: any RUMTransport = collector.map { $0 as any RUMTransport } ?? OfflineTransport()
      let client = try RUMClient(options: options, transport: transport)
      collector?.client = client
      collector?.dartNetwork = !(configuration?["dart_network"] ?? "").isEmpty
      if let configuration, !(configuration["dart_network"] ?? "").isEmpty {
        networkConfiguration = ["backend": configuration["backend"]!, "ca": configuration["ca"]!, "mode": configuration["dart_network"]!]
      }

            rum = client
            try FlutterHost(client: client, labels: labels, metricKeys: metrics, traceOrigins: options.traceOrigins).install()
        } catch { return false }
        return super.application(application, didFinishLaunchingWithOptions: launchOptions)
    }
    func didInitializeImplicitFlutterEngine(_ engineBridge: FlutterImplicitEngineBridge) {
        GeneratedPluginRegistrant.register(with: engineBridge.pluginRegistry)
        guard let registrar = engineBridge.pluginRegistry.registrar(forPlugin: "ArtemisFixture") else { return }
        FlutterMethodChannel(name: "io.artemis/fixture", binaryMessenger: registrar.messenger()).setMethodCallHandler { [weak self] call, reply in
            if call.method == "networkConfiguration" { reply(self?.networkConfiguration); return }
            if call.method == "report", let checks = call.arguments as? [String: Bool], checks.count <= 32, checks.keys.allSatisfy({ $0.count <= 32 }), let data = try? JSONSerialization.data(withJSONObject: checks, options: [.sortedKeys]) {
                FileHandle.standardOutput.write(Data("ARTEMIS_FLUTTER_FIXTURE ".utf8) + data + Data("\n".utf8)); reply(true); return
            }
            guard call.method == "nativeAction", let client = self?.rum else { reply(false); return }
            Task { await client.addAction("native_action"); reply(true) }
        }
    }
}

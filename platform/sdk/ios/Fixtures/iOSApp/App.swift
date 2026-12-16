import UIKit
import SwiftUI
import ArtemisRUM

actor FixtureTransport: RUMTransport {
    var bodies: [Data] = [], sessions: Set<String> = []
    func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let body = request.httpBody!; bodies.append(body)
        let object = try JSONSerialization.jsonObject(with: body) as! [String: Any]
        let bootstrap = request.url!.path.hasSuffix("/sessions")
        let reply: [String: Any]
        if bootstrap {
            let id = request.value(forHTTPHeaderField: "X-Artemis-Session-Id")!; sessions.insert(id)
            reply = ["session_id": id, "ingest_token": String(request.value(forHTTPHeaderField: "Authorization")!.dropFirst(7)), "expires_at_ms": UInt64(Date().timeIntervalSince1970 * 1000) + 600000]
        } else {
            let first = object["first_sequence"] as! Int
            reply = ["batch_id": object["batch_id"]!, "first_sequence": first, "last_sequence": first + (object["events"] as! [Any]).count - 1, "duplicate": false]
        }
        return (try JSONSerialization.data(withJSONObject: reply), HTTPURLResponse(url: request.url!, statusCode: bootstrap ? 201 : 200, httpVersion: nil, headerFields: [:])!)
    }
    func requestCount() -> Int { bodies.count }
    func sessionCount() -> Int { sessions.count }
    func audit() -> Bool {
        sessions.count >= 2 && !bodies.contains { data in
            let text = String(decoding: data, as: UTF8.self)
            return text.contains("PRIVATE_SENTINEL") || text.contains("TYPED_SECRET") || text.contains("PRIVATE_PASSWORD")
        }
    }
    func lifecycleCount() -> Int {
        bodies.compactMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }
            .flatMap { ($0["events"] as? [[String: Any]]) ?? [] }.filter { $0["kind"] as? String == "lifecycle" }.count
    }
}
@main final class AppDelegate: UIResponder, UIApplicationDelegate {
    var window: UIWindow?
    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        let window = UIWindow(frame: UIScreen.main.bounds)
        window.rootViewController = UINavigationController(rootViewController: FixtureHome()); window.makeKeyAndVisible(); self.window = window
        return true
    }
    func applicationDidBecomeActive(_ application: UIApplication) {
        let navigation = window?.rootViewController as? UINavigationController
        (navigation?.viewControllers.first as? FixtureHome)?.foregroundReady()
    }
}
@MainActor final class FixtureHome: UIViewController, UITextFieldDelegate {
    let transport = FixtureTransport()
    let client: RUMClient
    var observer: UIKitLifecycleObserver?
    let status = UILabel()
    private var switchedAccount = false
    func foregroundReady() { if switchedAccount { status.text = "FOREGROUND_READY" } }
    init() {
        var options = RUMOptions(endpoint: URL(string: "https://internal-fixture.invalid")!, projectKey: String(repeating: "p", count: 32), application: "uikit-swiftui-fixture", release: "internal", buildID: "xcode-26.1.1")
        options.flushInterval = 0; options.allowedAttributes = ["safe"]
        client = try! RUMClient(options: options, transport: transport)
        super.init(nibName: nil, bundle: nil)
        observer = UIKitLifecycleObserver(client: client)
    }
    required init?(coder: NSCoder) { fatalError("fixture uses code initialization") }
    override func viewDidLoad() {
        super.viewDidLoad(); title = "Artemis internal fixture"; view.backgroundColor = .systemBackground
        let stack = UIStackView(); stack.axis = .vertical; stack.spacing = 12; stack.translatesAutoresizingMaskIntoConstraints = false; view.addSubview(stack)
        NSLayoutConstraint.activate([stack.leadingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 20), stack.trailingAnchor.constraint(equalTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -20), stack.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 10)])
        let note = UILabel(); note.text = "Internal RUM fixture · replay unavailable"; stack.addArrangedSubview(note)
        status.text = "denied"; status.accessibilityIdentifier = "status"; stack.addArrangedSubview(status)
        let text = UITextField(); text.borderStyle = .roundedRect; text.placeholder = "Private fixture input"; text.text = "PRIVATE_SENTINEL"; text.accessibilityIdentifier = "private-input"; text.returnKeyType = .done; text.delegate = self; stack.addArrangedSubview(text)
        let password = UITextField(); password.isSecureTextEntry = true; password.text = "PRIVATE_PASSWORD"; stack.addArrangedSubview(password)
        addButton("Default-off probe", id: "default-probe", stack: stack, action: #selector(defaultProbe))
        addButton("Grant RUM", id: "grant", stack: stack, action: #selector(grant))
        addButton("UIKit screen", id: "uikit-route", stack: stack, action: #selector(uikitRoute))
        addButton("SwiftUI screen", id: "swiftui-route", stack: stack, action: #selector(swiftuiRoute))
        addButton("Switch account", id: "switch-account", stack: stack, action: #selector(switchAccount))
        addButton("Audit", id: "audit", stack: stack, action: #selector(verifyCapture))
        addButton("Revoke RUM", id: "revoke", stack: stack, action: #selector(revoke))
    }
    private func addButton(_ name: String, id: String, stack: UIStackView, action: Selector) {
        let button = UIButton(type: .system); button.setTitle(name, for: .normal); button.accessibilityIdentifier = id; button.addTarget(self, action: action, for: .touchUpInside); button.heightAnchor.constraint(greaterThanOrEqualToConstant: 44).isActive = true; stack.addArrangedSubview(button)
    }
    func textFieldShouldReturn(_ textField: UITextField) -> Bool { textField.resignFirstResponder(); return true }
    @objc func defaultProbe() { Task { await client.addAction("denied_probe"); await client.flush(); status.text = await transport.requestCount() == 0 ? "DEFAULT_OFF_PASS" : "FAIL" } }
    @objc func grant() { Task { await client.setConsent(rum: true); await client.startView("/fixture/home"); status.text = "granted" } }
    @objc func uikitRoute() { navigationController?.pushViewController(UIKitDetail(client: client), animated: true) }
    @objc func swiftuiRoute() { navigationController?.pushViewController(UIHostingController(rootView: SwiftUIDetail(client: client)), animated: true) }
    @objc func switchAccount() { Task { await client.resetAccount(); await client.startView("/fixture/new-account"); await client.addAction("new_account"); await client.flush(); switchedAccount = true; status.text = "ACCOUNT_PASS" } }
    @objc func verifyCapture() { status.text = "AUDIT_TAP"; Task { status.text = "AUDIT_Q\(await client.getStats().queuedItems)"; await client.flush(); let privacy = await transport.audit(), lifecycle = await transport.lifecycleCount(); status.text = privacy && lifecycle > 0 ? "AUDIT_PASS" : "FAIL_s\(await transport.sessionCount())_l\(lifecycle)_p\(privacy)" } }
    @objc func revoke() { Task { await client.setConsent(rum: false); let previous = await transport.requestCount(); await client.addAction("denied_after_revoke"); await client.flush(); status.text = await transport.requestCount() == previous ? "REVOKE_PASS" : "FAIL" } }
}
@MainActor final class UIKitDetail: UIViewController {
    let client: RUMClient
    let status = UILabel()
    init(client: RUMClient) { self.client = client; super.init(nibName: nil, bundle: nil) }
    required init?(coder: NSCoder) { fatalError("fixture uses code initialization") }
    override func viewDidLoad() {
        super.viewDidLoad(); title = "UIKit"; view.backgroundColor = .systemBackground
        let button = UIButton(type: .system); button.setTitle("UIKit action", for: .normal); button.accessibilityIdentifier = "uikit-action"; button.addTarget(self, action: #selector(action), for: .touchUpInside)
        let stack = UIStackView(arrangedSubviews: [button, status]); stack.axis = .vertical; stack.frame = CGRect(x: 20, y: 160, width: 300, height: 100); view.addSubview(stack); status.accessibilityIdentifier = "uikit-status"
    }
    override func viewDidAppear(_ animated: Bool) { super.viewDidAppear(animated); guard let lease = client.captureLease() else { return }; Task { await client.addEvent(.view, name: "/fixture/uikit/:screen", lease: lease) } }
    @objc func action() { guard let lease = client.captureLease() else { return }; Task { await client.addEvent(.action, name: "uikit_action", attributes: ["safe": .string("approved"), "password": .string("PRIVATE_SENTINEL")], lease: lease); await client.flush(); status.text = "UIKIT_PASS" } }
}
struct SwiftUIDetail: View {
    let client: RUMClient
    @State var status = "ready"
    var body: some View {
        VStack(spacing: 24) {
            Text("SwiftUI route")
            Button("SwiftUI action") {
                guard let lease = client.captureLease() else { return }
                Task { await client.addEvent(.action, name: "swiftui_action", lease: lease); await client.flush(); status = "SWIFTUI_PASS" }
            }.accessibilityIdentifier("swiftui-action")
            Text(status).accessibilityIdentifier("swiftui-status")
        }.artemisScreen("/fixture/swiftui/:screen", client: client)
    }
}

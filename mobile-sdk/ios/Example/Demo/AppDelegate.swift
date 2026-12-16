import ArtemisMobile
import UIKit

// A two-screen UIKit app that exercises the SDK, installed without code: screens, taps (one named by an
// accessibility identifier, one by its title), a text field (masked in the replay),
// a request that fails, a GraphQL-shaped call and a handled error.
@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    var window: UIWindow?

    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        let env = ProcessInfo.processInfo.environment
        // No ArtemisMobile.start: the SDK starts itself from Info.plist (ArtemisAppKey,
        // ArtemisEndpoint, …). The calls below are optional extras.
        ArtemisMobile.setUser(id: "demo-001", name: "Demo User", email: "demo.user@example.com", attributes: ["user.role": "tester"])
        ArtemisMobile.setAttribute("region", "north")
        ArtemisMobile.setFeatureFlag("new_checkout", "on")
        let w = UIWindow(frame: UIScreen.main.bounds)
        w.rootViewController = UINavigationController(rootViewController: HomeViewController())
        w.makeKeyAndVisible()
        window = w
        if env["ARTEMIS_DEMO_CRASH"] == "1" {
            // Only when a test asks: a Swift trap two seconds in, to check that the
            // crash comes back on the next launch with its binary images.
            DispatchQueue.main.asyncAfter(deadline: .now() + 2) { Checkout.submit(nil) }
        }
        return true
    }
}

enum Checkout {
    @inline(never)
    static func submit(_ order: [String: Int]?) {
        print("total", order!["total"] ?? 0)
    }
}

final class HomeViewController: UIViewController {
    private let status = UILabel()

    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Orders"
        view.backgroundColor = .systemBackground
        let field = UITextField()
        field.placeholder = "Customer name"
        field.borderStyle = .roundedRect
        field.text = "Budi Santoso"
        let load = UIButton(type: .system)
        load.setTitle("Load orders", for: .normal)
        load.accessibilityIdentifier = "btn_load_orders"
        load.addTarget(self, action: #selector(loadOrders), for: .touchUpInside)
        let next = UIButton(type: .system)
        next.setTitle("Open detail", for: .normal)
        next.backgroundColor = .systemBlue
        next.setTitleColor(.white, for: .normal)
        next.layer.cornerRadius = 10
        next.addTarget(self, action: #selector(openDetail), for: .touchUpInside)
        status.text = "Ready"
        status.textColor = .secondaryLabel
        let stack = UIStackView(arrangedSubviews: [field, load, next, status])
        stack.axis = .vertical
        stack.spacing = 16
        stack.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
            stack.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 24),
            next.heightAnchor.constraint(equalToConstant: 48),
        ])
    }

    @objc private func loadOrders() {
        // The intake answers a GET with 405: a failed first-party call carrying traceparent.
        var req = URLRequest(url: URL(string: "https://intake.example.com/artemis/mobile/v1/logs")!)
        req.httpMethod = "GET"
        URLSession.shared.dataTask(with: req) { [weak self] _, response, _ in
            let code = (response as? HTTPURLResponse)?.statusCode ?? 0
            DispatchQueue.main.async { self?.status.text = "Orders: HTTP \(code)" }
            ArtemisMobile.event("orders.load", attributes: ["outcome": code >= 400 ? "failure" : "success",
                                                         "error.type": "HTTP \(code)", "source": "demo"])
        }.resume()
        ArtemisMobile.addError(NSError(domain: "Demo", code: 42, userInfo: [NSLocalizedDescriptionKey: "Order list empty for budi@example.com"]))
    }

    @objc private func openDetail() {
        navigationController?.pushViewController(DetailViewController(), animated: true)
    }
}

final class DetailViewController: UIViewController {
    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Order detail"
        view.backgroundColor = .systemGroupedBackground
        let card = UIView()
        card.backgroundColor = .secondarySystemGroupedBackground
        card.layer.cornerRadius = 12
        card.translatesAutoresizingMaskIntoConstraints = false
        let label = UILabel()
        label.text = "Order 2026-0001 · 3 items"
        label.translatesAutoresizingMaskIntoConstraints = false
        let toggle = UISwitch()
        toggle.isOn = true
        toggle.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(card)
        card.addSubview(label)
        card.addSubview(toggle)
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            card.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
            card.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 24),
            card.heightAnchor.constraint(equalToConstant: 96),
            label.leadingAnchor.constraint(equalTo: card.leadingAnchor, constant: 16),
            label.centerYAnchor.constraint(equalTo: card.centerYAnchor),
            toggle.trailingAnchor.constraint(equalTo: card.trailingAnchor, constant: -16),
            toggle.centerYAnchor.constraint(equalTo: card.centerYAnchor),
        ])
        ArtemisMobile.event("journey.step", attributes: ["journey.name": "order", "journey.step": "detail"])
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        ArtemisMobile.reportFullyDrawn()
    }
}

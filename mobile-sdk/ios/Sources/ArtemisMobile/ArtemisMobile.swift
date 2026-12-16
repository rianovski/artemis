#if canImport(UIKit)
import UIKit

/// Artemis Mobile for iOS: RUM, crashes, hangs and session replay for Artemis Insight
/// Observability, with the same events and the same Mobile page as the Android SDK.
///
/// ```swift
/// ArtemisMobile.start(ArtemisConfig(endpoint: "",   // empty: Info.plist ArtemisEndpoint
///                                 appKey: "<app key>", serviceName: "orders-ios"))
/// ```
/// Call it first thing in `application(_:didFinishLaunchingWithOptions:)` or the SwiftUI
/// `App`'s `init()`. Nothing in here may break the app: every hook guards itself.
public enum ArtemisMobile {
    private static let lock = NSLock()
    private static var started: Core?
    /// The running SDK. With Info.plist auto-start armed, the app's first call
    /// (setUser in didFinishLaunching, say) starts it there, so nothing is lost.
    static var core: Core? {
        if let c = started { return c }
        if let pending = AutoStart.take() { start(pending) }
        return started
    }
    private static let hidden = NSHashTable<UIView>.weakObjects()

    public static func start(_ config: ArtemisConfig) {
        AutoStart.cancel() // a start in code wins over Info.plist
        lock.lock(); defer { lock.unlock() }
        guard started == nil else { return }
        let start = { started = Core(config: config); started?.start() }
        if Thread.isMainThread { start() } else { DispatchQueue.main.sync(execute: start) }
    }

    /// Stops (false) or resumes (true) all collection; stopping also deletes what is not yet sent.
    public static func setTrackingConsent(_ granted: Bool) { core?.setConsent(granted) }

    /// Who is using the app: id, name and email as the app knows them, shown on the
    /// Mobile page so an issue can be traced to the people it hit. An administrator can
    /// have the hub keep only a hash of them. `attributes` are as `setAttribute`.
    public static func setUser(id: String?, name: String? = nil, email: String? = nil, attributes: [String: String?] = [:]) {
        guard let c = core else { return }
        for (key, value) in [("user.id", id), ("user.name", name), ("user.email", email)] {
            if let v = value?.trimmingCharacters(in: .whitespaces), !v.isEmpty {
                c.telemetry.setGlobal(key, Redact.cut(v, 128))
            } else {
                c.telemetry.setGlobal(key, nil)
            }
        }
        for (k, v) in attributes { setAttribute(k, v) }
    }

    public static func clearUser() {
        guard let c = core else { return }
        let own = c.userKeys
        c.telemetry.removeGlobals { $0 == "user.id" || $0.hasPrefix("user.") || own.contains($0) }
        c.userKeys.removeAll()
    }

    /// A value of the app's own on every following event (`region`, `plan`): a
    /// breakdown and a filter on the Mobile page. Up to 20 keys; codes, not personal data.
    public static func setAttribute(_ key: String, _ value: String?) {
        guard let c = core, let k = Names.attribute(key) else { return }
        if let v = value, !v.trimmingCharacters(in: .whitespaces).isEmpty {
            c.telemetry.setGlobal(k, Redact.cut(v, 128))
            c.userKeys.insert(k)
        } else {
            c.telemetry.setGlobal(k, nil)
            c.userKeys.remove(k)
        }
    }

    /// A feature flag the app evaluated (`new_checkout` = `on`, `variant_b`): every
    /// following event carries it as `flag.<name>`, a facet and a filter on the Mobile
    /// page, so a crash or a slow screen can be tied to a rollout. Up to 20 flags; nil
    /// removes one.
    public static func setFeatureFlag(_ name: String, _ value: String?) {
        guard let c = core, let k = Names.flag(name) else { return }
        if let v = value?.trimmingCharacters(in: .whitespaces), !v.isEmpty {
            if c.telemetry.global(k) == nil && c.telemetry.globalCount(prefix: "flag.") >= 20 { return }
            c.telemetry.setGlobal(k, Redact.cut(v, 64))
        } else {
            c.telemetry.setGlobal(k, nil)
        }
    }

    public static func clearFeatureFlags() {
        core?.telemetry.removeGlobals { $0.hasPrefix("flag.") }
    }

    /// A screen the SDK cannot name on its own (a SwiftUI view); the newest wins.
    /// SwiftUI: `.artemisView("Checkout")` calls this for you.
    public static func startView(_ name: String) {
        DispatchQueue.main.async { core?.screens.startView(Redact.cut(name, 128), kind: "route") }
    }

    public static func stopView() {
        DispatchQueue.main.async { core?.screens.stopView() }
    }

    /// The current screen now shows its data: its time to full display.
    public static func reportFullyDrawn() { core?.screens.reportFullyDrawn() }

    /// A handled error worth seeing.
    public static func addError(_ error: Error, attributes: [String: Any] = [:]) {
        guard let c = core else { return }
        c.screens.errorSeen()
        c.actions.errorSeen()
        let ns = error as NSError
        var attrs: [String: Any?] = attributes
        attrs["exception.type"] = "\(ns.domain)(\(ns.code))"
        attrs["exception.message"] = Redact.text(ns.localizedDescription)
        attrs["exception.stacktrace"] = Redact.text(Thread.callStackSymbols.dropFirst().joined(separator: "\n"), max: 16_384)
        attrs["screen.name"] = c.screens.currentName()
        c.telemetry.event("app.error", attrs)
    }

    /// An error from another runtime (React Native's JavaScript, Flutter's Dart) with that
    /// runtime's own stack: `type` is its class (`TypeError`), `stack` as the runtime prints it.
    public static func addError(type: String, message: String, stack: String, attributes: [String: Any] = [:]) {
        guard let c = core else { return }
        c.screens.errorSeen()
        c.actions.errorSeen()
        var attrs: [String: Any?] = attributes
        attrs["exception.type"] = Redact.cut(type, 128)
        attrs["exception.message"] = Redact.text(message)
        attrs["exception.stacktrace"] = Redact.text(stack, max: 16_384)
        attrs["screen.name"] = c.screens.currentName()
        c.telemetry.event("app.error", attrs)
    }

    /// An event of the app's own (`checkout.submit`), sent as `custom.<name>`. Give it
    /// `outcome` (`success`, `failure`, `cancelled`), `error.type` and `duration_ms`: the
    /// Mobile page counts runs and failures and shows what failures have in common.
    public static func event(_ name: String, attributes: [String: Any] = [:]) {
        guard let c = core, let event = Names.event(name) else { return }
        if let outcome = attributes["outcome"] as? String, Names.failed.contains(outcome) {
            c.screens.errorSeen()
            c.actions.errorSeen()
        }
        var attrs = Names.eventAttributes(attributes)
        attrs["screen.name"] = c.screens.currentName()
        c.telemetry.event(event, attrs)
    }

    /// Keeps a view out of the replay (a placeholder is recorded instead). A view whose
    /// accessibility identifier starts with `artemis-hidden` is kept out too.
    public static func hide(_ view: UIView) {
        lock.lock(); defer { lock.unlock() }
        hidden.add(view)
    }

    static func isHidden(_ view: UIView) -> Bool {
        if let id = view.accessibilityIdentifier, id.hasPrefix("artemis-hidden") { return true }
        lock.lock(); defer { lock.unlock() }
        return hidden.contains(view)
    }

    /// The current session id (to link a support ticket to its replay).
    public static var sessionID: String { core?.session.current.id ?? "" }

    /// Sends what is waiting now (e.g. before a test ends). What is waiting is on disk when
    /// this returns, so it is sent on the next launch if the app dies first (a fatal
    /// JavaScript error ends the app right after its handler).
    public static func flush() {
        core?.telemetry.flush(sync: true)
        core?.queue.kick()
    }
}

final class Core {
    let config: ArtemisConfig
    let queue: DiskQueue
    let session: Session
    let telemetry: Telemetry
    let screens: ScreenTracker
    let actions: ActionTracker
    var userKeys = Set<String>()
    private var consent: Bool
    private let endpoint: String
    private let remoteLock = NSLock()
    private var remoteValue = Remote()
    private var remoteConfig: RemoteConfig?
    private var crash: CrashReporter?
    private var replay: ReplayRecorder?
    private var network: NetworkTracker?
    private let surroundings: Surroundings
    private let vitals: DeviceVitals

    init(config: ArtemisConfig) {
        self.config = config
        consent = config.trackingConsent
        let base = (FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSTemporaryDirectory())).appendingPathComponent("artemis", isDirectory: true)
        endpoint = Names.endpoint(config.endpoint, plist: Bundle.main.object(forInfoDictionaryKey: "ArtemisEndpoint") as? String ?? "")
        var endpointsOf: () -> [String] = { [] }
        queue = DiskQueue(root: base.appendingPathComponent("queue"), endpoints: { endpointsOf() }, appKey: config.appKey)
        session = Session(sampleRate: config.sessionSampleRate, replayRate: config.replaySampleRate)
        telemetry = Telemetry(resource: Core.resource(config), queue: queue, session: session)
        screens = ScreenTracker(telemetry: telemetry)
        actions = ActionTracker(telemetry: telemetry, screens: screens)
        surroundings = Surroundings(telemetry: telemetry, collectLocation: config.collectLocation)
        vitals = DeviceVitals(telemetry: telemetry)
        crash = CrashReporter(telemetry: telemetry, dir: base.appendingPathComponent("crash"), screen: { [weak screens] in screens?.currentName() ?? "" }) { [weak self] in
            self?.replay?.flush()
            self?.telemetry.flush(sync: true)
        }
        endpointsOf = { [weak self] in self?.endpoints() ?? [] }
        telemetry.onGlobals = { CrashState.update(context: Names.crashContext($0, max: CrashState.contextCapacity)) }
        remoteConfig = RemoteConfig(dir: base.appendingPathComponent("config"), endpoints: { [weak self] in self?.endpoints() ?? [] }, appKey: config.appKey) { [weak self] r in
            self?.applyRemote(r)
        }
    }

    var remote: Remote {
        remoteLock.lock(); defer { remoteLock.unlock() }
        return remoteValue
    }

    /// Remote addresses first, the built one last; the same list for sending and for the config.
    func endpoints() -> [String] {
        var out: [String] = []
        for e in remote.endpoints + [endpoint] where !e.isEmpty && !out.contains(e) { out.append(e) }
        return out
    }

    private func applyRemote(_ r: Remote) {
        remoteLock.lock()
        remoteValue = r
        remoteLock.unlock()
        queue.enabled = consent && !r.disabled
        if r.disabled { queue.clear() }
        session.setRates(sample: r.sessionSampleRate.map { $0 * 100 } ?? config.sessionSampleRate,
                         replay: r.replaySampleRate.map { $0 * 100 } ?? config.replaySampleRate)
        queue.interval = TimeInterval(r.batchIntervalSeconds ?? 0)
        network?.setFirstPartyHosts(r.firstPartyHosts ?? Array(config.firstPartyHosts))
        // Masking can only get stricter than the app was built with.
        replay?.setTextPrivacy(r.maskAllText ? .maskAll : config.textPrivacy)
    }

    func active() -> Bool { consent && !remote.disabled && session.current.sampled }

    func start() {
        queue.enabled = consent
        remoteConfig?.start()
        session.onNew = { [weak self] s in self?.newSession(s) }
        // Crashes from the last run go out first, under the session that crashed.
        crash?.install()
        session.touch()
        crash?.remember(session: session.current.id, screen: "")
        screens.onChange = { [weak self] in
            guard let self = self else { return }
            self.crash?.remember(session: self.session.current.id, screen: self.screens.currentName())
            self.replay?.viewChanged()
        }
        screens.start()
        actions.start()
        let net = NetworkTracker(telemetry: telemetry, screens: screens, actions: actions, config: config) { [weak self] in self?.active() ?? false }
        net.start()
        network = net
        if let hosts = remote.firstPartyHosts { net.setFirstPartyHosts(hosts) }
        if config.replayEnabled {
            let r = ReplayRecorder(
                privacy: ReplayPrivacy(text: config.textPrivacy, image: config.imagePrivacy),
                touchPrivacy: config.touchPrivacy,
                sessionID: { [weak self] in self?.session.current.id ?? "" },
                enabled: { [weak self] in guard let self = self else { return false }; return self.consent && !self.remote.disabled && self.session.current.replay },
                viewInfo: { [weak self] in (self?.screens.currentID() ?? "", self?.screens.currentName() ?? "") },
                sink: { [weak self] in self?.queue.put(.replay, $0) }
            )
            actions.onTouch = { [weak r] phase, point in r?.touch(phase, point) }
            if remote.maskAllText { r.setTextPrivacy(.maskAll) }
            r.start()
            replay = r
        }
        surroundings.start()
        vitals.start()
        NotificationCenter.default.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { [weak self] _ in
            self?.actions.flush()
            self?.telemetry.flush()
            self?.queue.kick()
        }
        if session.current.sampled { newSession(session) }
        queue.kick()
    }

    private func newSession(_ s: Session) {
        let cur = s.current
        crash?.remember(session: cur.id, screen: screens.currentName())
        guard cur.sampled else { return }
        surroundings.refresh()
        telemetry.event("session.start", ["session.replay": cur.replay], time: s.startedAt, sessionID: cur.id)
    }

    func setConsent(_ granted: Bool) {
        consent = granted
        queue.enabled = granted && !remote.disabled
        if !granted { queue.clear() }
    }

    static func resource(_ c: ArtemisConfig) -> [String: String] {
        var r: [String: String] = [
            "service.name": c.serviceName,
            "service.version": c.version,
            "app.build": Names.build(c.build, plist: Bundle.main.object(forInfoDictionaryKey: "ArtemisBuild") as? String ?? ""),
            "deployment.environment.name": c.environment,
            "os.name": "iOS",
            "os.version": UIDevice.current.systemVersion,
            "device.model.identifier": DeviceInfo.model(),
            "device.manufacturer": "Apple",
            "telemetry.sdk.name": "artemis-mobile",
            "telemetry.sdk.language": "swift",
            "telemetry.sdk.version": Telemetry.sdkVersion,
        ]
        for (k, v) in DeviceInfo.resource() { r[k] = v }
        return r
    }
}
#endif
